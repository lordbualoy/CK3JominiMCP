//! Integration coverage for named roots, persistent document lifecycles,
//! stable selectors, exact source edits, entry copy/replace, batch search,
//! entry stitching and diffs.

mod common;

use ck3_jomini_mcp::config::Config;
use ck3_jomini_mcp::diff_ops::{DiffDocumentsArgs, DiffEntriesArgs};
use ck3_jomini_mcp::document::manager::DocumentManager;
use ck3_jomini_mcp::entry_ops::{CopyEntryArgs, EntrySelector, ReplaceEntryArgs};
use ck3_jomini_mcp::inspector::GetSourceRangeArgs;
use ck3_jomini_mcp::mcp::ToolResponse;
use ck3_jomini_mcp::mcp::tools::*;
use ck3_jomini_mcp::search::documents::{BatchUsageSearchArgs, SearchDocumentsArgs};
use ck3_jomini_mcp::source_edit::{
    DeleteSourceRangeArgs, InsertSourceTextArgs, ReplaceSourceRangeArgs,
};
use ck3_jomini_mcp::stitch::{GetStitchStatusArgs, StitchEntryArgs, StitchModDirectoryArgs};
use common::*;
use serde_json::Value;

fn named_roots_manager() -> (TempDir, DocumentManager) {
    let temp = TempDir::new("named-roots");
    temp.write("vanilla/common/base.txt", "base_entry = { value = 1 }\n");
    temp.write("mod/common/base.txt", "mod_entry = { value = 2 }\n");
    temp.write(
        "modded_vanilla/common/base.txt",
        "# baseline\nexisting = { keep = yes }\nbase_entry = { value = 0 }\n",
    );
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    (temp, manager_with(config))
}

fn open_root(manager: &DocumentManager, root: &str, path: &str) -> ToolResponse {
    open_document(
        manager,
        &OpenDocumentArgs {
            path: path.to_string(),
            root: Some(root.to_string()),
            read_only: None,
        },
    )
}

fn data(response: &ToolResponse) -> &Value {
    assert!(
        response.success,
        "expected success, got {:?}: {}",
        response.error_code, response.message
    );
    response.data.as_ref().expect("data")
}

fn err_code(response: &ToolResponse) -> &str {
    assert!(
        !response.success,
        "expected failure, got success: {}",
        response.message
    );
    response
        .error_code
        .as_ref()
        .map(|code| code.as_str())
        .expect("error_code")
}

#[test]
fn named_roots_config_and_read_only_policy() {
    let temp = TempDir::new("config-roots");
    temp.write("vanilla/a.txt", "a = 1\n");
    temp.write("mod/a.txt", "a = 2\n");
    temp.write("modded_vanilla/a.txt", "a = 3\n");
    let raw = serde_json::json!({
        "roots": {
            "vanilla": temp.display("vanilla"),
            "mod": { "path": temp.display("mod"), "read_only": false },
            "modded_vanilla": { "path": temp.display("modded_vanilla"), "writable": true }
        },
        "root_mappings": [
            { "from": "vanilla", "to": "mod" },
            { "from": "mod", "to": "modded_vanilla" }
        ]
    });
    let config: Config = serde_json::from_value(raw).expect("config parses");
    let manager = manager_with(config);

    let vanilla = open_root(&manager, "vanilla", "a.txt");
    let vdata = data(&vanilla);
    assert_eq!(vdata["root"], "vanilla");
    assert_eq!(vdata["root_name"], "vanilla");
    assert_eq!(vdata["relative_path"], "a.txt");
    assert_eq!(vdata["read_only"], true);
    assert_eq!(vdata["writable"], false);
    assert_eq!(vdata["parse_status"], "ok");

    let v_id = vdata["document_id"].as_str().unwrap().to_string();
    let edit = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: v_id,
            start: 0,
            end: 1,
            replacement: "b".to_string(),
            version: None,
        },
    );
    assert_eq!(err_code(&edit), "ROOT_READ_ONLY");

    let mod_id = open_root(&manager, "mod", "a.txt");
    let m = data(&mod_id);
    assert_eq!(m["root"], "mod");
    assert_eq!(m["read_only"], false);
    assert_eq!(m["writable"], true);

    // Root and path errors.
    assert_eq!(
        err_code(&open_root(&manager, "extra", "a.txt")),
        "ROOT_NOT_FOUND"
    );
    assert_eq!(
        err_code(&open_root(&manager, "mod", "missing.txt")),
        "PATH_NOT_FOUND"
    );
    assert_eq!(
        err_code(&open_root(&manager, "mod", "../vanilla/a.txt")),
        "PATH_OUTSIDE_ROOT"
    );
    assert_eq!(
        err_code(&open_root(&manager, "mod", "/etc/passwd")),
        "PATH_OUTSIDE_ROOT"
    );
    // Legacy absolute path outside every root keeps the legacy code.
    let outside = temp.write("outside.txt", "x = 1\n");
    assert_eq!(err_code(&call_open(&manager, &outside)), "PATH_NOT_ALLOWED");
}

#[test]
fn create_document_overwrite_and_dirty_protection() {
    let (temp, manager) = named_roots_manager();

    let read_only_create = create_document(
        &manager,
        &CreateDocumentArgs {
            root: "vanilla".to_string(),
            path: "new.txt".to_string(),
            overwrite: None,
            initial_content: None,
        },
    );
    assert_eq!(err_code(&read_only_create), "ROOT_READ_ONLY");

    let created = create_document(
        &manager,
        &CreateDocumentArgs {
            root: "mod".to_string(),
            path: "nested/new.txt".to_string(),
            overwrite: None,
            initial_content: Some("value = 1\n".to_string()),
        },
    );
    let created_data = data(&created);
    assert_eq!(created_data["root"], "mod");
    assert_eq!(created_data["relative_path"], "nested/new.txt");
    assert_eq!(temp.read("mod/nested/new.txt"), "value = 1\n");
    let doc_id = created_data["document_id"].as_str().unwrap().to_string();

    let duplicate = create_document(
        &manager,
        &CreateDocumentArgs {
            root: "mod".to_string(),
            path: "nested/new.txt".to_string(),
            overwrite: None,
            initial_content: Some("other = 2\n".to_string()),
        },
    );
    assert_eq!(err_code(&duplicate), "FILE_ALREADY_EXISTS");

    // Dirty open documents are never discarded by an overwrite.
    let edit = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 0,
            end: 1,
            replacement: "X".to_string(),
            version: None,
        },
    );
    data(&edit);
    let blocked = create_document(
        &manager,
        &CreateDocumentArgs {
            root: "mod".to_string(),
            path: "nested/new.txt".to_string(),
            overwrite: Some(true),
            initial_content: Some("overwritten = 3\n".to_string()),
        },
    );
    assert_eq!(err_code(&blocked), "DOCUMENT_DIRTY");
    assert_eq!(temp.read("mod/nested/new.txt"), "value = 1\n");

    // Clean/open files can be overwritten and the session refreshes.
    manager.close_document(&doc_id, true).unwrap();
    let overwritten = create_document(
        &manager,
        &CreateDocumentArgs {
            root: "mod".to_string(),
            path: "nested/new.txt".to_string(),
            overwrite: Some(true),
            initial_content: Some("overwritten = 3\n".to_string()),
        },
    );
    let ow = data(&overwritten);
    assert_eq!(temp.read("mod/nested/new.txt"), "overwritten = 3\n");
    assert_eq!(ow["version"], 1);
}

#[test]
fn persistent_document_status_staleness_and_dirty_guards() {
    let temp = TempDir::new("doc-status");
    temp.write("mod/file.txt", "alpha = 1\nbeta = 2\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    // Create the empty roots expected by the config.
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);

    let opened = open_root(&manager, "mod", "file.txt");
    let doc_id = data(&opened)["document_id"].as_str().unwrap().to_string();
    let status_before = call_status(&manager, &doc_id);
    let sb = data(&status_before);
    assert_eq!(sb["version"], 1);
    assert_eq!(sb["dirty"], false);
    assert_eq!(sb["stale"], false);
    assert_eq!(sb["parse_status"], "ok");
    assert_eq!(sb["root"], "mod");
    let original_hash = sb["original_content_hash"].as_str().unwrap().to_string();

    let edit = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 8,
            end: 9,
            replacement: "7".to_string(),
            version: Some(1),
        },
    );
    let ed = data(&edit);
    assert_eq!(ed["version"], 2);
    assert_eq!(ed["previous_version"], 1);
    assert_eq!(ed["changed"], true);
    assert_eq!(ed["dirty"], true);

    let status_after = call_status(&manager, &doc_id);
    let sa = data(&status_after);
    assert_eq!(sa["version"], 2);
    assert_eq!(sa["dirty"], true);
    assert_eq!(sa["original_content_hash"], original_hash);
    assert_ne!(sa["current_hash"], sa["original_content_hash"]);

    // External edit makes the disk state stale.
    std::fs::write(temp.join("mod/file.txt"), "external = yes\n").unwrap();
    let stale = data(&call_status(&manager, &doc_id)).clone();
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["disk_exists"], true);

    let save = save_document(
        &manager,
        &SaveDocumentArgs {
            document_id: doc_id.clone(),
        },
    );
    assert_eq!(err_code(&save), "EXTERNAL_MODIFICATION");

    let close_dirty = close_document(
        &manager,
        &CloseDocumentArgs {
            document_id: doc_id.clone(),
            discard_unsaved: None,
        },
    );
    assert_eq!(err_code(&close_dirty), "DOCUMENT_DIRTY");

    let reload_dirty = reload_document(
        &manager,
        &ReloadDocumentArgs {
            document_id: doc_id.clone(),
            discard_unsaved: None,
        },
    );
    assert_eq!(err_code(&reload_dirty), "DOCUMENT_DIRTY");

    let reload = reload_document(
        &manager,
        &ReloadDocumentArgs {
            document_id: doc_id.clone(),
            discard_unsaved: Some(true),
        },
    );
    let rd = data(&reload);
    assert_eq!(rd["version"], 3);
    assert_eq!(rd["discarded_unsaved_changes"], true);
    let refreshed = data(&call_status(&manager, &doc_id)).clone();
    assert_eq!(refreshed["stale"], false);
    assert_eq!(refreshed["dirty"], false);

    // New tools report DOCUMENT_NOT_OPEN for unknown ids.
    let missing = list_entries(
        &manager,
        &ListEntriesArgs {
            document_id: "doc-999".to_string(),
        },
    );
    assert_eq!(err_code(&missing), "DOCUMENT_NOT_OPEN");
}

#[test]
fn selectors_ambiguity_and_exact_source_range() {
    let temp = TempDir::new("selectors");
    temp.write(
        "mod/dup.txt",
        "# header\ncolor = 1\ncolor = 2\nblock = { a = 1 }\nblock = { a = 2 }\n",
    );
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);
    let doc_id = data(&open_root(&manager, "mod", "dup.txt"))["document_id"]
        .as_str()
        .unwrap()
        .to_string();

    let listed = list_entries(
        &manager,
        &ListEntriesArgs {
            document_id: doc_id.clone(),
        },
    );
    let ld = data(&listed).clone();
    assert_eq!(ld["entry_count"], 4);
    let entries = ld["entries"].as_array().unwrap();
    assert_eq!(entries[0]["key"], "color");
    assert_eq!(entries[0]["occurrence"], 0);
    assert_eq!(entries[0]["occurrence_count"], 2);
    assert_eq!(entries[1]["occurrence"], 1);

    // Ambiguous selector never silently chooses occurrence 0.
    let ambiguous = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: Some(EntrySelector {
                key: Some("color".to_string()),
                ..Default::default()
            }),
            version: None,
        },
    );
    assert_eq!(err_code(&ambiguous), "ENTRY_AMBIGUOUS");
    let candidates = ambiguous.error.as_ref().unwrap().details.as_ref().unwrap()["candidates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[1]["occurrence"], 1);

    let selected = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: Some(EntrySelector::key("color", 1)),
            version: Some(1),
        },
    );
    let sd = data(&selected);
    assert_eq!(sd["text"], "color = 2");
    assert_eq!(sd["entry_id"], "root/color[1]");

    let not_found = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: Some(EntrySelector::key("color", 9)),
            version: None,
        },
    );
    assert_eq!(err_code(&not_found), "ENTRY_NOT_FOUND");

    // Exact byte range.
    let exact = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: Some(9),
            end: Some(18),
            selector: None,
            version: None,
        },
    );
    assert_eq!(data(&exact)["text"], "color = 1");
    let bad_range = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: Some(20),
            end: Some(10),
            selector: None,
            version: None,
        },
    );
    assert_eq!(err_code(&bad_range), "INVALID_SOURCE_RANGE");

    let stale_version = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc_id.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: Some(9),
            end: Some(18),
            selector: None,
            version: Some(99),
        },
    );
    assert_eq!(err_code(&stale_version), "STALE_SOURCE_RANGE");

    // inspect_node via selector.
    let node = inspect_node(
        &manager,
        &InspectNodeArgs {
            document_id: doc_id.clone(),
            selector: Some(EntrySelector::key("block", 1)),
            entry_id: None,
            key_path: None,
            path: None,
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    let nd = data(&node);
    assert_eq!(nd["entry_id"], "root/block[1]");
    assert_eq!(nd["selector"]["key"], "block");
    assert_eq!(nd["selector"]["occurrence"], 1);
}

#[test]
fn exact_source_edits_preserve_bytes_and_validate() {
    let temp = TempDir::new("source-edit");
    let original = "# keep comment\r\nalpha = 1\r\nbeta = 2\r\n";
    temp.write_bytes("mod/file.txt", original.as_bytes());
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);
    let doc_id = data(&open_root(&manager, "mod", "file.txt"))["document_id"]
        .as_str()
        .unwrap()
        .to_string();

    let no_op = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 24,
            end: 25,
            replacement: "1".to_string(),
            version: None,
        },
    );
    let nd = data(&no_op);
    assert_eq!(nd["changed"], false);
    assert_eq!(nd["version"], 1);

    let replace = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 24,
            end: 25,
            replacement: "42".to_string(),
            version: Some(1),
        },
    );
    let rd = data(&replace).clone();
    assert_eq!(rd["changed"], true);
    assert_eq!(rd["version"], 2);
    assert_eq!(rd["dirty"], true);
    let status = data(&call_status(&manager, &doc_id)).clone();
    assert_eq!(status["size_bytes"], original.len() + 1);

    // Invalidating edit rejected without changing document or version.
    let invalid = replace_source_range(
        &manager,
        &ReplaceSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 0,
            end: 15,
            replacement: "broken = {".to_string(),
            version: None,
        },
    );
    assert_eq!(err_code(&invalid), "VALIDATION_FAILED");
    assert_eq!(data(&call_status(&manager, &doc_id))["version"], 2);

    // Stale version rejected.
    let stale = insert_source_text(
        &manager,
        &InsertSourceTextArgs {
            document_id: doc_id.clone(),
            offset: 0,
            text: "# new\n".to_string(),
            version: Some(1),
        },
    );
    assert_eq!(err_code(&stale), "STALE_SOURCE_RANGE");

    let insert = insert_source_text(
        &manager,
        &InsertSourceTextArgs {
            document_id: doc_id.clone(),
            offset: 0,
            text: "# preface\r\n".to_string(),
            version: Some(2),
        },
    );
    assert_eq!(data(&insert)["version"], 3);
    let delete = delete_source_range(
        &manager,
        &DeleteSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 0,
            end: 11,
            version: Some(3),
        },
    );
    assert_eq!(data(&delete)["version"], 4);
    assert_eq!(data(&delete)["changed"], true);

    // Out-of-bounds range.
    let oob = delete_source_range(
        &manager,
        &DeleteSourceRangeArgs {
            document_id: doc_id.clone(),
            start: 0,
            end: 100_000,
            version: None,
        },
    );
    assert_eq!(err_code(&oob), "INVALID_SOURCE_RANGE");

    // Before save disk still holds the original bytes.
    assert_eq!(temp.read_bytes("mod/file.txt"), original.as_bytes());
    manager.save_document(&doc_id).unwrap();
    let saved = String::from_utf8(temp.read_bytes("mod/file.txt")).unwrap();
    assert_eq!(saved, "# keep comment\r\nalpha = 42\r\nbeta = 2\r\n");
}

#[test]
fn copy_and_replace_entries_preserve_exact_source() {
    let temp = TempDir::new("entry-ops");
    let source_text = "vanilla = {\n\t# comment inside entry\n\tvalue = 1\n}\nother = yes\n";
    temp.write("vanilla/source.txt", source_text);
    temp.write("mod/dest.txt", "# baseline\nexisting = yes\n");
    temp.write("mod/dups.txt", "thing = { a = 1 }\nthing = { a = 2 }\n");
    temp.write("mod/readonly.txt", "x = 1\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);

    let copied = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("dest.txt".to_string()),
            ..Default::default()
        },
    );
    let cd = data(&copied).clone();
    assert_eq!(cd["changed"], true);
    assert_eq!(
        cd["entry_source"],
        "vanilla = {\n\t# comment inside entry\n\tvalue = 1\n}"
    );
    let dest_doc = cd["document_id"].as_str().unwrap().to_string();
    let after_copy = manager.document_source(&dest_doc).unwrap();
    let after_copy_text = String::from_utf8(after_copy.source.to_vec()).unwrap();
    assert!(after_copy_text.contains("vanilla = {\n\t# comment inside entry\n\tvalue = 1\n}\n"));
    assert!(after_copy_text.starts_with("# baseline\nexisting = yes\n"));

    // Replacing with identical bytes is a no-op.
    let replacement = replace_entry(
        &manager,
        &ReplaceEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_document_id: None,
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("dest.txt".to_string()),
            destination_document_id: None,
            destination_selector: EntrySelector::key("vanilla", 0),
            create_destination: None,
            destination_version: None,
        },
    );
    let rp = data(&replacement);
    assert_eq!(rp["changed"], false);

    // Ambiguous destination selector.
    let ambiguous = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("dups.txt".to_string()),
            destination_selector: Some(EntrySelector {
                key: Some("thing".to_string()),
                ..Default::default()
            }),
            destination_behavior: Some("replace".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(err_code(&ambiguous), "ENTRY_AMBIGUOUS");

    // fail_if_exists reports DUPLICATE_ENTRY.
    let duplicate = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("dest.txt".to_string()),
            destination_behavior: Some("fail_if_exists".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(err_code(&duplicate), "DUPLICATE_ENTRY");

    // Missing destination without create_destination.
    let missing = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("new_file.txt".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(err_code(&missing), "PATH_NOT_FOUND");

    let created = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("new_file.txt".to_string()),
            create_destination: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(data(&created)["created_destination_file"], true);

    // Missing destination entry.
    let missing_target = replace_entry(
        &manager,
        &ReplaceEntryArgs {
            source_root: Some("vanilla".to_string()),
            source_path: Some("source.txt".to_string()),
            source_document_id: None,
            source_selector: EntrySelector::key("vanilla", 0),
            destination_root: Some("mod".to_string()),
            destination_path: Some("dest.txt".to_string()),
            destination_document_id: None,
            destination_selector: EntrySelector::key("nope", 0),
            create_destination: None,
            destination_version: None,
        },
    );
    assert_eq!(err_code(&missing_target), "DESTINATION_ENTRY_NOT_FOUND");

    // Read-only destination root.
    let read_only_dest = copy_entry(
        &manager,
        &CopyEntryArgs {
            source_root: Some("mod".to_string()),
            source_path: Some("dest.txt".to_string()),
            source_selector: EntrySelector::key("existing", 0),
            destination_root: Some("vanilla".to_string()),
            destination_path: Some("source.txt".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(err_code(&read_only_dest), "ROOT_READ_ONLY");
}

#[test]
fn batch_search_and_document_search_report_groups_and_open_state() {
    let temp = TempDir::new("search");
    temp.write(
        "mod/a.txt",
        "first_effect = {\n\tadd_prestige = 10\n}\nevent_a = {\n\timmediate = {\n\t\tfirst_effect = yes\n\t}\n}\n",
    );
    temp.write(
        "mod/b.txt",
        "second = {\n\tfirst_effect = {\n\t\tamount = 3\n\t}\n}\n",
    );
    temp.write("mod/notes.md", "first_effect ignored\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);

    // Open a.txt and dirty it in memory; batch search should see the edit.
    let doc_id = data(&open_root(&manager, "mod", "a.txt"))["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    manager
        .apply_source_edit(&doc_id, 0, 0, b"# edited\n", None)
        .unwrap();

    let found = find_effect_usages(
        &manager,
        &BatchUsageSearchArgs {
            root: Some("mod".to_string()),
            names: Some(vec!["first_effect".to_string(), "missing".to_string()]),
            include_definitions: Some(true),
            ..Default::default()
        },
    );
    let fd = data(&found).clone();
    assert_eq!(fd["files_scanned"], 2);
    assert_eq!(fd["files_parsed"], 2);
    let groups = fd["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let first = &groups[0];
    assert_eq!(first["name"], "first_effect");
    assert_eq!(first["match_count"], 3);
    let files = first["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["root"], "mod");
    assert!(files[0]["dirty"] == true);
    assert_eq!(files[0]["document_id"], doc_id);
    let match0 = &first["matches"][0];
    assert_eq!(match0["top_level_entry"]["key"], "first_effect");
    assert_eq!(match0["is_definition"], true);
    assert!(match0["line"].as_u64().unwrap() >= 2);
    assert!(match0["excerpt"].as_str().unwrap().contains("first_effect"));
    assert!(match0["range"]["start"].is_number());
    assert_eq!(groups[1]["match_count"], 0);

    // Document-level search.
    let results = search_documents(
        &manager,
        &SearchDocumentsArgs {
            roots: Some(vec!["mod".to_string()]),
            query: Some("first_effect".to_string()),
            include_comments: Some(true),
            ..Default::default()
        },
    );
    let sd = data(&results).clone();
    assert_eq!(sd["files_scanned"], 2);
    assert!(sd["match_count"].as_u64().unwrap() >= 3);
    let file_groups = sd["files"].as_array().unwrap();
    assert_eq!(file_groups.len(), 2);
    assert_eq!(file_groups[0]["relative_path"], "a.txt");
    let text_match = &file_groups[0]["matches"][0];
    assert_eq!(text_match["match_kind"], "text");
    assert_eq!(text_match["root"], "mod");
    assert_eq!(text_match["top_level_entry"]["key"], "first_effect");
    assert!(text_match["byte_end"].as_u64() > text_match["byte_start"].as_u64());
    assert!(text_match["line"].as_u64().unwrap() >= 1);
}

#[test]
fn stitch_entry_dry_run_idempotency_and_status() {
    let temp = TempDir::new("stitch-entry");
    let mod_source = "existing = {\n\t# mod version\n\tvalue = 9\n}\nadded = { fresh = yes }\n";
    temp.write("mod/common/base.txt", mod_source);
    temp.write(
        "modded_vanilla/common/base.txt",
        "# keep\nbase_entry = { value = 0 }\nexisting = { value = 1 }\n",
    );
    temp.write("mod/events/only_mod.txt", "only_mod = { x = 1 }\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    let manager = manager_with(config);

    let expected_dest =
        "# keep\nbase_entry = { value = 0 }\nexisting = {\n\t# mod version\n\tvalue = 9\n}\n";

    let dry = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "common/base.txt".to_string(),
            mod_selector: EntrySelector::key("existing", 0),
            dry_run: Some(true),
        },
    );
    let dd = data(&dry).clone();
    assert_eq!(dd["dry_run"], true);
    assert_eq!(dd["files"][0]["status"], "would_update");
    assert_eq!(dd["files"][0]["written"], false);
    assert_eq!(
        temp.read("modded_vanilla/common/base.txt"),
        "# keep\nbase_entry = { value = 0 }\nexisting = { value = 1 }\n"
    );

    let real = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "common/base.txt".to_string(),
            mod_selector: EntrySelector::key("existing", 0),
            dry_run: None,
        },
    );
    let rd = data(&real).clone();
    assert_eq!(rd["files"][0]["status"], "updated");
    assert_eq!(rd["files"][0]["written"], true);
    assert_eq!(temp.read("modded_vanilla/common/base.txt"), expected_dest);

    let run_id = rd["run_id"].as_str().unwrap().to_string();
    let again = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "common/base.txt".to_string(),
            mod_selector: EntrySelector::key("existing", 0),
            dry_run: None,
        },
    );
    let ad = data(&again).clone();
    assert_eq!(ad["files"][0]["status"], "unchanged");
    assert_eq!(ad["files"][0]["changed"], false);

    let status = get_stitch_status(
        &manager,
        &GetStitchStatusArgs {
            run_id: Some(run_id.clone()),
        },
    );
    let st = data(&status).clone();
    assert_eq!(st["run_id"], run_id);
    assert_eq!(st["status"], "completed");
    assert!(st["timestamp"].as_str().is_some());
    let latest = data(&get_stitch_status(
        &manager,
        &GetStitchStatusArgs { run_id: None },
    ))
    .clone();
    assert_eq!(latest["run_id"], ad["run_id"]);

    // Mod-only file that does not exist in the destination is created.
    let created = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "events/only_mod.txt".to_string(),
            mod_selector: EntrySelector::key("only_mod", 0),
            dry_run: None,
        },
    );
    let cd = data(&created);
    assert_eq!(cd["files"][0]["status"], "created");
    assert_eq!(
        temp.read("modded_vanilla/events/only_mod.txt"),
        "only_mod = { x = 1 }"
    );

    // Unsupported extension and ambiguous/missing selector.
    let unsupported = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "notes.md".to_string(),
            mod_selector: EntrySelector::key("x", 0),
            dry_run: None,
        },
    );
    assert_eq!(err_code(&unsupported), "UNSUPPORTED_FILE_TYPE");
    let missing = stitch_entry(
        &manager,
        &StitchEntryArgs {
            mod_path: "common/base.txt".to_string(),
            mod_selector: EntrySelector::key("nope", 0),
            dry_run: None,
        },
    );
    assert_eq!(err_code(&missing), "ENTRY_NOT_FOUND");
}

#[test]
fn stitch_mod_directory_copies_mod_only_and_skips_unsupported_and_respects_dirty() {
    let temp = TempDir::new("stitch-dir");
    let only_mod = "only_mod = {\n\tvalue = 1\n}\n";
    temp.write("mod/events/only_mod.txt", only_mod);
    let dup_mod = "thing = { a = 1 }\nthing = { a = 2 }\nnew_entry = { n = 3 }\n";
    temp.write("mod/common/dup.txt", dup_mod);
    temp.write(
        "modded_vanilla/common/dup.txt",
        "# baseline\nthing = { old = 0 }\nthing = { old = 1 }\n",
    );
    temp.write("mod/notes.md", "not jomini\n");
    temp.write("mod/events/bad.txt", "broken = {\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    let manager = manager_with(config);

    let dry = stitch_mod_directory(
        &manager,
        &StitchModDirectoryArgs {
            dry_run: Some(true),
            ..Default::default()
        },
    );
    let dd = data(&dry).clone();
    assert_eq!(dd["dry_run"], true);
    assert!(!temp.join("modded_vanilla/events/only_mod.txt").exists());
    assert_eq!(dd["summary"]["ambiguous_entries"], 0);
    // notes.md is skipped as unsupported; bad.txt is an error.
    let files = dd["files"].as_array().unwrap();
    let notes = files
        .iter()
        .find(|f| f["source_path"] == "notes.md")
        .unwrap();
    assert_eq!(notes["status"], "skipped");
    let bad = files
        .iter()
        .find(|f| f["source_path"] == "events/bad.txt")
        .unwrap();
    assert_eq!(bad["status"], "error");
    let dup = files
        .iter()
        .find(|f| f["source_path"] == "common/dup.txt")
        .unwrap();
    assert_eq!(dup["status"], "would_update");
    let only = files
        .iter()
        .find(|f| f["source_path"] == "events/only_mod.txt")
        .unwrap();
    assert_eq!(only["status"], "would_create");

    let real = stitch_mod_directory(
        &manager,
        &StitchModDirectoryArgs {
            dry_run: None,
            ..Default::default()
        },
    );
    let rd = data(&real).clone();
    assert_eq!(rd["dry_run"], false);
    assert_eq!(temp.read("modded_vanilla/events/only_mod.txt"), only_mod);
    let merged = temp.read("modded_vanilla/common/dup.txt");
    assert_eq!(
        merged,
        "# baseline\nthing = { a = 1 }\nthing = { a = 2 }\nnew_entry = { n = 3 }\n"
    );
    assert!(!temp.join("modded_vanilla/notes.md").exists());

    // Idempotent second pass.
    let repeat = stitch_mod_directory(
        &manager,
        &StitchModDirectoryArgs {
            dry_run: None,
            ..Default::default()
        },
    );
    let rp = data(&repeat).clone();
    let files = rp["files"].as_array().unwrap();
    let dup = files
        .iter()
        .find(|f| f["source_path"] == "common/dup.txt")
        .unwrap();
    assert_eq!(dup["status"], "unchanged");
    let only = files
        .iter()
        .find(|f| f["source_path"] == "events/only_mod.txt")
        .unwrap();
    assert_eq!(only["status"], "unchanged");

    // Opening an unchanged destination and dirtying it blocks stitching.
    let dest_id = data(&open_root(&manager, "modded_vanilla", "common/dup.txt"))["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    manager
        .apply_source_edit(&dest_id, 0, 0, b"# dirty\n", None)
        .unwrap();
    temp.write("mod/common/dup.txt", "thing = { a = 99 }\n");
    let blocked = stitch_mod_directory(
        &manager,
        &StitchModDirectoryArgs {
            dry_run: None,
            ..Default::default()
        },
    );
    let bd = data(&blocked).clone();
    let files = bd["files"].as_array().unwrap();
    let dup = files
        .iter()
        .find(|f| f["source_path"] == "common/dup.txt")
        .unwrap();
    assert_eq!(dup["status"], "error");
    assert!(dup["errors"][0]["error_code"] == "DOCUMENT_DIRTY");
}

#[test]
fn diffs_report_source_and_structural_changes() {
    let temp = TempDir::new("diffs");
    temp.write(
        "mod/a.txt",
        "event = {\n\timmediate = {\n\t\tadd_gold = 10\n\t}\n}\n",
    );
    temp.write(
        "mod/b.txt",
        "event = {\n\timmediate = {\n\t\tadd_gold = 20\n\t}\n}\n",
    );
    temp.write("mod/c.txt", "event = { immediate = { add_gold = 10 } }\n");
    let config = Config::for_named_roots(
        temp.path().join("vanilla"),
        temp.path().join("mod"),
        temp.path().join("modded_vanilla"),
    );
    std::fs::create_dir_all(temp.path().join("vanilla")).unwrap();
    std::fs::create_dir_all(temp.path().join("modded_vanilla")).unwrap();
    let manager = manager_with(config);

    let same = diff_documents(
        &manager,
        &DiffDocumentsArgs {
            left_root: Some("mod".to_string()),
            left_path: Some("a.txt".to_string()),
            right_root: Some("mod".to_string()),
            right_path: Some("a.txt".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(data(&same)["identical"], true);
    assert_eq!(data(&same)["changed_regions"].as_array().unwrap().len(), 0);

    let different = diff_documents(
        &manager,
        &DiffDocumentsArgs {
            left_root: Some("mod".to_string()),
            left_path: Some("a.txt".to_string()),
            right_root: Some("mod".to_string()),
            right_path: Some("b.txt".to_string()),
            ..Default::default()
        },
    );
    let dd = data(&different).clone();
    assert_eq!(dd["identical"], false);
    assert_eq!(dd["additions"], 1);
    assert_eq!(dd["deletions"], 1);
    let regions = dd["changed_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1);
    assert_eq!(
        regions[0]["left_top_level_keys"],
        serde_json::json!(["event"])
    );
    assert_eq!(
        regions[0]["right_top_level_keys"],
        serde_json::json!(["event"])
    );
    assert!(dd["unified_diff"].as_str().unwrap().contains("add_gold"));

    let entry_equal = diff_entries(
        &manager,
        &DiffEntriesArgs {
            left_root: Some("mod".to_string()),
            left_path: Some("a.txt".to_string()),
            left_selector: EntrySelector::key("event", 0),
            right_root: Some("mod".to_string()),
            right_path: Some("c.txt".to_string()),
            right_selector: EntrySelector::key("event", 0),
            ..Default::default()
        },
    );
    let ed = data(&entry_equal).clone();
    assert_eq!(ed["identical_source"], false);
    assert_eq!(ed["identical_structure"], true);

    let entry_diff = diff_entries(
        &manager,
        &DiffEntriesArgs {
            left_root: Some("mod".to_string()),
            left_path: Some("a.txt".to_string()),
            left_selector: EntrySelector::key("event", 0),
            right_root: Some("mod".to_string()),
            right_path: Some("b.txt".to_string()),
            right_selector: EntrySelector::key("event", 0),
            ..Default::default()
        },
    );
    let diffd = data(&entry_diff).clone();
    assert_eq!(diffd["identical_structure"], false);
    assert!(
        !diffd["structural_differences"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Diffs use open in-memory dirty state.
    let doc_id = data(&open_root(&manager, "mod", "b.txt"))["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    manager
        .apply_source_edit(&doc_id, 0, 0, b"# dirty\n", None)
        .unwrap();
    let dirty = diff_documents(
        &manager,
        &DiffDocumentsArgs {
            left_root: Some("mod".to_string()),
            left_path: Some("a.txt".to_string()),
            right_document_id: Some(doc_id),
            ..Default::default()
        },
    );
    assert_eq!(data(&dirty)["right"]["version"], 2);
    assert_eq!(data(&dirty)["identical"], false);
}
