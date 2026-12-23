//! Parser, diagnostics, validation, syntax-aware search and context tests.

mod common;

use ck3_jomini_mcp::inspector::GetSourceRangeArgs;
use ck3_jomini_mcp::mcp::tools::{
    find_effect_usage, find_entry_references, find_trigger_usage, get_entry_context,
    get_source_range, parse_file, search_script, validate_mod_files, validate_syntax,
};
use ck3_jomini_mcp::search::{
    FindEntryReferencesArgs, GetEntryContextArgs, SearchScriptArgs, UsageSearchArgs,
};
use ck3_jomini_mcp::validator::{ParseFileArgs, ValidateModFilesArgs, ValidateSyntaxArgs};
use common::*;
use serde_json::Value;

fn open_entry(manager: &ck3_jomini_mcp::DocumentManager, rel: &str) -> (String, Value) {
    let response = call_open(manager, &fixture(rel));
    let data = ok(&response).clone();
    let id = data["document_id"].as_str().unwrap().to_string();
    (id, data)
}

fn search_args() -> SearchScriptArgs {
    SearchScriptArgs {
        query: String::new(),
        document_id: None,
        path: None,
        directory: None,
        recursive: None,
        extensions: None,
        case_sensitive: None,
        whole_word: None,
        include_comments: None,
        include_strings: None,
        context_lines: None,
        max_results: None,
    }
}

fn usage_args() -> UsageSearchArgs {
    UsageSearchArgs {
        name: String::new(),
        document_id: None,
        path: None,
        directory: None,
        recursive: None,
        extensions: None,
        include_definitions: None,
        include_non_call_values: None,
        max_results: None,
        context_lines: None,
    }
}

fn reference_args() -> FindEntryReferencesArgs {
    FindEntryReferencesArgs {
        name: String::new(),
        document_id: None,
        path: None,
        directory: None,
        recursive: None,
        extensions: None,
        include_keys: None,
        include_strings: None,
        case_sensitive: None,
        substring: None,
        exclude_definitions: None,
        max_results: None,
    }
}

// ----------------------------------------------------------------------
// Lossless parsing and core structure
// ----------------------------------------------------------------------

#[test]
fn open_is_lossless_and_returns_root_source() {
    let manager = fixtures_manager();
    let expected = std::fs::read(fixture("events/example_event.txt")).unwrap();
    let (doc, open_data) = open_entry(&manager, "events/example_event.txt");
    assert_eq!(open_data["document_id"], doc);
    assert_eq!(open_data["version"], 1);
    assert_eq!(open_data["valid"], true);
    assert_eq!(open_data["already_open"], false);
    assert_eq!(open_data["size_bytes"], expected.len());
    assert_eq!(open_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(open_data["diagnostics_summary"]["warnings"], 0);
    assert_eq!(open_data["read_only"], false);
    assert_eq!(open_data["writable"], true);

    // The cached source is byte-for-byte identical to disk.
    let source = manager.document_source(&doc).unwrap();
    assert_eq!(source.source.as_ref(), expected.as_slice());

    // get_source_range over the root returns the entire file verbatim.
    let response = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let data = ok(&response);
    assert_eq!(data["entry_id"], "root");
    assert_eq!(data["block_path"], serde_json::json!([]));
    assert_eq!(data["range"]["start"], 0);
    assert_eq!(data["range"]["end"], expected.len());
    assert_eq!(data["source_length"], expected.len());
    assert_eq!(
        data["text"].as_str().unwrap().as_bytes(),
        expected.as_slice()
    );
    assert_eq!(data["text_truncated"], false);
}

#[test]
fn parses_event_fields_blocks_operators_and_ranges() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "events/example_event.txt");

    // Top-level fields in order.
    let root_fields = call_list_fields(&manager, &doc, &[]);
    let root_data = ok(&root_fields);
    assert_eq!(root_data["entry_id"], "root");
    assert_eq!(root_data["field_count"], 2);
    assert_eq!(root_data["item_count"], 2);
    let fields = root_data["fields"].as_array().unwrap();
    assert_eq!(fields[0]["entry_id"], "root/namespace");
    assert_eq!(fields[0]["key"], "namespace");
    assert_eq!(fields[0]["operator"], "=");
    assert_eq!(fields[0]["value_kind"], "scalar");
    assert_eq!(fields[1]["entry_id"], "root/example.0001");
    assert_eq!(fields[1]["key"], "example.0001");
    assert_eq!(fields[1]["value_kind"], "block");
    assert_eq!(fields[1]["child_count"], 4);
    assert_eq!(fields[1]["has_children"], true);
    assert_eq!(fields[1]["occurrence"], 0);

    // Event block fields keep source order.
    let event_fields = call_list_fields(&manager, &doc, &["example.0001"]);
    let event_data = ok(&event_fields);
    assert_eq!(event_data["entry_id"], "root/example.0001");
    let keys: Vec<&str> = event_data["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["desc", "trigger", "immediate", "option"]);

    // Scalar field decoding, raw token and source text.
    let desc = call_inspect_entry(&manager, &doc, "root/example.0001/desc");
    let desc_data = ok(&desc);
    let desc_item = &desc_data["item"];
    assert_eq!(desc_data["parent_entry_id"], "root/example.0001");
    assert_eq!(
        desc_data["path"],
        serde_json::json!(["example.0001", "desc"])
    );
    assert_eq!(desc_item["key"], "desc");
    assert_eq!(desc_item["operator"], "=");
    assert_eq!(desc_item["value_kind"], "scalar");
    assert_eq!(desc_item["value"], "A quiet morning in the keep.");
    assert_eq!(desc_item["value_raw"], "\"A quiet morning in the keep.\"");
    assert_eq!(
        desc_item["source"],
        "desc = \"A quiet morning in the keep.\""
    );
    assert_eq!(desc_item["range"]["start_line"], 5);
    assert_eq!(desc_item["range"]["end_line"], 5);
    assert_eq!(desc_item["key_quoted"], false);

    // Comparison operator `>=` is preserved and decoded.
    let age = call_inspect_entry(&manager, &doc, "root/example.0001/trigger/age");
    let age_data = ok(&age);
    assert_eq!(age_data["item"]["operator"], ">=");
    assert_eq!(age_data["item"]["value"], "16");
    assert_eq!(age_data["item"]["value_kind"], "scalar");

    // Nested block resolution by decoded block path.
    let not_block = call_inspect_block(&manager, &doc, &["example.0001", "trigger", "NOT"]);
    let not_data = ok(&not_block);
    assert_eq!(not_data["entry_id"], "root/example.0001/trigger/NOT");
    assert_eq!(not_data["item_count"], 1);
    assert_eq!(not_data["closed"], true);
    assert_eq!(not_data["is_empty"], false);
    assert_eq!(not_data["items"][0]["key"], "has_trait");
    assert_eq!(not_data["items"][0]["value"], "craven");

    // Deeply nested entry inspection with default depth expands children.
    let deep = call_inspect_entry(&manager, &doc, "root/example.0001/immediate/if");
    let deep_data = ok(&deep);
    assert_eq!(deep_data["item"]["value_kind"], "block");
    assert_eq!(deep_data["item"]["closed"], true);
    assert_eq!(deep_data["item"]["child_count"], 2);
    let children = deep_data["item"]["children"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["key"], "limit");
    assert_eq!(children[1]["key"], "add_prestige");
    assert_eq!(children[0]["children"][0]["key"], "has_trait");

    // Source range for one field.
    let range = call_source_range_entry(&manager, &doc, "root/example.0001/trigger/age");
    let range_data = ok(&range);
    assert_eq!(range_data["entry_id"], "root/example.0001/trigger/age");
    assert_eq!(range_data["text"], "age >= 16");
    assert_eq!(range_data["text_truncated"], false);
    let range_obj = &range_data["range"];
    assert_eq!(
        range_obj["end"].as_u64().unwrap() - range_obj["start"].as_u64().unwrap(),
        "age >= 16".len() as u64
    );

    // get_file_outline exposes top-level entries and nested children.
    let outline = ck3_jomini_mcp::mcp::tools::get_file_outline(
        &manager,
        &ck3_jomini_mcp::inspector::GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: None,
            max_entries: None,
        },
    );
    let outline_data = ok(&outline);
    let entries = outline_data["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["key"], "namespace");
    assert_eq!(entries[0]["children"].as_array().unwrap().len(), 0);
    assert_eq!(entries[1]["key"], "example.0001");
    assert_eq!(entries[1]["children"].as_array().unwrap().len(), 4);
    // Default max_depth=2 expands two levels below the top-level entries:
    // top-level -> event fields -> trigger's children.
    let trigger = &entries[1]["children"][1];
    assert_eq!(trigger["key"], "trigger");
    let trigger_children = trigger["children"].as_array().unwrap();
    assert_eq!(trigger_children.len(), 3);
    assert_eq!(trigger_children[0]["key"], "is_ruler");
    assert_eq!(trigger_children[2]["key"], "NOT");
    assert_eq!(trigger["children_truncated"], false);
    assert_eq!(outline_data["max_depth"], 2);

    // max_depth=1 stops before expanding trigger's contents.
    let shallow = ck3_jomini_mcp::mcp::tools::get_file_outline(
        &manager,
        &ck3_jomini_mcp::inspector::GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: Some(1),
            max_entries: None,
        },
    );
    let shallow_data = ok(&shallow);
    let shallow_entries = shallow_data["entries"].as_array().unwrap();
    let shallow_trigger = &shallow_entries[1]["children"][1];
    assert_eq!(shallow_trigger["key"], "trigger");
    assert!(shallow_trigger["children"].as_array().unwrap().is_empty());
    assert_eq!(shallow_trigger["children_truncated"], true);
}

#[test]
fn duplicate_keys_occurrences_and_operators_are_lossless() {
    let manager = fixtures_manager();
    let expected = std::fs::read(fixture("duplicate_keys.txt")).unwrap();
    let (doc, open_data) = open_entry(&manager, "duplicate_keys.txt");
    assert_eq!(open_data["valid"], true);
    assert_eq!(open_data["diagnostics_summary"]["errors"], 0);
    // Only the second top-level `block = { ... }` triggers the heuristic warning.
    assert_eq!(open_data["diagnostics_summary"]["warnings"], 1);
    let warnings = open_data["diagnostics"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["severity"], "warning");
    assert_eq!(warnings[0]["code"], "DUPLICATE_TOP_LEVEL_KEY");
    assert_eq!(warnings[0]["kind"], "DuplicateTopLevelKey");
    assert_eq!(warnings[0]["recoverable"], true);
    assert_eq!(warnings[0]["fatal"], false);
    assert_eq!(warnings[0]["range"]["start_line"], 12);

    // Source is preserved exactly despite duplicate keys and comments.
    let source = manager.document_source(&doc).unwrap();
    assert_eq!(source.source.as_ref(), expected.as_slice());

    // Occurrence-indexed entry IDs.
    let first_color = call_inspect_entry(&manager, &doc, "root/color");
    assert_eq!(ok(&first_color)["item"]["value"], "1");
    let second_color = call_inspect_entry(&manager, &doc, "root/color[1]");
    assert_eq!(ok(&second_color)["item"]["value"], "2");
    assert_eq!(ok(&second_color)["item"]["occurrence"], 1);

    // Duplicate block keys with occurrences.
    let first_block = call_list_fields(&manager, &doc, &["block"]);
    assert_eq!(ok(&first_block)["entry_id"], "root/block");
    let second_block = call_list_fields(&manager, &doc, &["block[1]"]);
    let second_data = ok(&second_block);
    assert_eq!(second_data["entry_id"], "root/block[1]");
    assert_eq!(second_data["field_count"], 1);
    assert_eq!(second_data["fields"][0]["key"], "item");
    assert_eq!(second_data["fields"][0]["value_preview"], "third");

    // Repeated fields inside one block resolve by occurrence.
    let item0 = call_inspect_entry(&manager, &doc, "root/block/item");
    assert_eq!(ok(&item0)["item"]["value"], "first");
    let item1 = call_inspect_entry(&manager, &doc, "root/block/item[1]");
    assert_eq!(ok(&item1)["item"]["value"], "second");
    let nested_item = call_inspect_entry(&manager, &doc, "root/block/nested/item");
    assert_eq!(ok(&nested_item)["item"]["value"], "inner");
    let third_item = call_inspect_entry(&manager, &doc, "root/block[1]/item");
    assert_eq!(ok(&third_item)["item"]["value"], "third");

    // `?=` operator survives parsing.
    let other = call_inspect_entry(&manager, &doc, "root/block/other");
    let other_data = ok(&other);
    assert_eq!(other_data["item"]["operator"], "?=");
    assert_eq!(other_data["item"]["value"], "maybe");
    assert_eq!(other_data["item"]["source"], "other ?= maybe");

    // Positional index access selects by container item order (0-based).
    // Root items: color(0), color(1), block(2), block(3), code(4).
    let positional = call_inspect_block(&manager, &doc, &["#3"]);
    let positional_data = ok(&positional);
    assert_eq!(positional_data["entry_id"], "root/#3");
    assert_eq!(positional_data["items"][0]["value"], "third");
    let positional_entry = call_inspect_entry(&manager, &doc, "root/#2");
    // Entry IDs are canonicalized to key-based form when resolved.
    assert_eq!(ok(&positional_entry)["entry_id"], "root/block");
    assert_eq!(ok(&positional_entry)["item"]["value_kind"], "block");
}

#[test]
fn empty_blocks_crlf_and_windows1252_are_preserved() {
    let manager = fixtures_manager();

    // Empty block shapes.
    let (doc, _) = open_entry(&manager, "empty_blocks.txt");
    let empty = call_inspect_block(&manager, &doc, &["empty"]);
    let empty_data = ok(&empty);
    assert_eq!(empty_data["is_empty"], true);
    assert_eq!(empty_data["item_count"], 0);
    assert_eq!(empty_data["closed"], true);
    let inner = call_inspect_block(&manager, &doc, &["nested", "inner"]);
    assert_eq!(ok(&inner)["is_empty"], true);
    let placeholder = call_inspect_block(&manager, &doc, &["placeholder"]);
    assert_eq!(ok(&placeholder)["is_empty"], true);
    assert_eq!(ok(&placeholder)["closed"], true);
    let with_content = call_inspect_block(&manager, &doc, &["with_content"]);
    assert_eq!(ok(&with_content)["item_count"], 1);
    assert_eq!(ok(&with_content)["is_empty"], false);

    // CRLF line endings and tabs are preserved.
    let expected_crlf = std::fs::read(fixture("crlf.txt")).unwrap();
    let (crlf_doc, _) = open_entry(&manager, "crlf.txt");
    let crlf_source = manager.document_source(&crlf_doc).unwrap();
    assert_eq!(crlf_source.source.as_ref(), expected_crlf.as_slice());
    assert!(crlf_source.source.windows(2).any(|w| w == b"\r\n"));
    let deep = call_inspect_entry(&manager, &crlf_doc, "root/nested/second/deep");
    let deep_data = ok(&deep);
    assert_eq!(deep_data["item"]["value"], "yes");
    assert_eq!(deep_data["item"]["range"]["start_line"], 5);

    // Windows-1252 bytes decode as Windows-1252 and survive round-trip.
    let expected_cp = std::fs::read(fixture("cp1252.txt")).unwrap();
    assert!(expected_cp.contains(&0xE9));
    let (cp_doc, cp_open) = open_entry(&manager, "cp1252.txt");
    assert_eq!(cp_open["valid"], true);
    let name = call_inspect_entry(&manager, &cp_doc, "root/name");
    let name_data = ok(&name);
    assert_eq!(name_data["item"]["value"], "café");
    assert_eq!(name_data["item"]["value_raw"], "\"café\"");
    let cp_source = manager.document_source(&cp_doc).unwrap();
    assert_eq!(cp_source.source.as_ref(), expected_cp.as_slice());
}

// ----------------------------------------------------------------------
// Syntax errors, closing edits and validation tools
// ----------------------------------------------------------------------

#[test]
fn unclosed_block_reports_recoverable_error_and_closing_edit() {
    let manager = fixtures_manager();
    let (doc, open_data) = open_entry(&manager, "unclosed_block.txt");
    assert_eq!(open_data["valid"], false);
    let errors: Vec<&Value> = open_data["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert!(!errors.is_empty(), "expected at least one syntax error");
    assert_eq!(open_data["diagnostics_summary"]["errors"], errors.len());
    for error in &errors {
        assert_eq!(error["recoverable"], true);
        assert_eq!(error["fatal"], false);
        assert!(!error["code"].as_str().unwrap().is_empty());
        assert!(!error["kind"].as_str().unwrap().is_empty());
        assert!(
            error["range"]["start"].as_u64().unwrap() <= error["range"]["end"].as_u64().unwrap()
        );
    }

    // validate_syntax on the open document reports errors and a closing edit.
    let response = validate_syntax(
        &manager,
        &ValidateSyntaxArgs {
            document_id: Some(doc.clone()),
            path: None,
            max_diagnostics: None,
        },
    );
    let data = ok(&response);
    assert_eq!(data["source"]["kind"], "document");
    assert_eq!(data["source"]["document_id"], doc);
    assert_eq!(data["source"]["version"], 1);
    assert_eq!(data["valid"], false);
    assert!(data["diagnostic_count"].as_u64().unwrap() >= 1);
    assert!(data["parser"].as_str().unwrap().contains("jomini"));
    let closing = &data["closing_edit"];
    assert!(closing.is_object(), "expected a closing_edit: {data}");
    assert!(
        closing["new_text"]
            .as_str()
            .unwrap_or_default()
            .contains('}'),
        "closing edit should insert a brace: {closing}"
    );
    assert!(closing["range"]["start"].as_u64().is_some());

    // Even with syntax errors, the recovered tree remains inspectable.
    let partial = call_inspect_entry(&manager, &doc, "root/example.9999/option/name");
    assert_eq!(ok(&partial)["item"]["value"], "example.9999.a");
}

#[test]
fn parse_file_and_validate_syntax_cover_paths_and_documents() {
    let manager = fixtures_manager();

    // parse_file on a valid file includes hash, diagnostics and outline.
    let valid = parse_file(
        &manager,
        &ParseFileArgs {
            path: fixture("events/example_event.txt"),
            include_outline: None,
            max_depth: None,
            max_entries: None,
        },
    );
    let valid_data = ok(&valid);
    assert_eq!(valid_data["valid"], true);
    assert_eq!(valid_data["summary"]["errors"], 0);
    assert_eq!(valid_data["diagnostic_count"], 0);
    assert_eq!(valid_data["diagnostics"].as_array().unwrap().len(), 0);
    assert_eq!(valid_data["diagnostics_truncated"], false);
    assert_eq!(valid_data["content_hash"].as_str().unwrap().len(), 64);
    assert!(
        valid_data["path"]
            .as_str()
            .unwrap()
            .ends_with("example_event.txt")
    );
    let outline = &valid_data["outline"];
    assert_eq!(outline["max_depth"], 1);
    assert_eq!(outline["entries"].as_array().unwrap().len(), 2);
    assert!(valid_data.get("closing_edit").is_none());

    // parse_file on the malformed file reports errors and a closing edit.
    let invalid = parse_file(
        &manager,
        &ParseFileArgs {
            path: fixture("unclosed_block.txt"),
            include_outline: Some(false),
            max_depth: None,
            max_entries: None,
        },
    );
    let invalid_data = ok(&invalid);
    assert_eq!(invalid_data["valid"], false);
    assert!(invalid_data["summary"]["errors"].as_u64().unwrap() >= 1);
    assert!(invalid_data.get("outline").is_none());
    assert!(invalid_data["closing_edit"].is_object());

    // parse_file never caches or modifies: opening the file still creates doc-1.
    assert!(manager.open_document_ids().is_empty());
    let (doc, _) = open_entry(&manager, "events/example_event.txt");
    assert_eq!(doc, "doc-1");

    // validate_syntax with a path reads disk, without caching.
    let by_path = validate_syntax(
        &manager,
        &ValidateSyntaxArgs {
            document_id: None,
            path: Some(fixture("events/example_event.txt")),
            max_diagnostics: Some(1),
        },
    );
    let by_path_data = ok(&by_path);
    assert_eq!(by_path_data["source"]["kind"], "file");
    assert_eq!(by_path_data["valid"], true);
    assert_eq!(by_path_data["source"]["version"], Value::Null);
    assert_eq!(manager.open_document_ids().len(), 1);

    // Validation errors for bad argument combinations.
    let both = validate_syntax(
        &manager,
        &ValidateSyntaxArgs {
            document_id: Some(doc.clone()),
            path: Some(fixture("events/example_event.txt")),
            max_diagnostics: None,
        },
    );
    fail(&both, "INVALID_PARAMS");
    let neither = validate_syntax(
        &manager,
        &ValidateSyntaxArgs {
            document_id: None,
            path: None,
            max_diagnostics: None,
        },
    );
    fail(&neither, "INVALID_PARAMS");
    let outside = validate_syntax(
        &manager,
        &ValidateSyntaxArgs {
            document_id: None,
            path: Some(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("Cargo.toml")
                    .to_string_lossy()
                    .into_owned(),
            ),
            max_diagnostics: None,
        },
    );
    fail(&outside, "PATH_NOT_ALLOWED");
}

#[test]
fn validate_mod_files_scans_directory_and_reports_errors() {
    let manager = fixtures_manager();
    let response = validate_mod_files(
        &manager,
        &ValidateModFilesArgs {
            directory: fixture("mod"),
            recursive: None,
            extensions: None,
            max_files: None,
            max_diagnostics_per_file: None,
            include_clean_files: Some(true),
        },
    );
    let data = ok(&response);
    assert_eq!(data["recursive"], true);
    assert_eq!(data["extensions"], serde_json::json!(["txt"]));
    // good_event.txt, scripted_effects.txt, bad_event.txt; notes.md ignored.
    assert_eq!(data["files_scanned"], 3);
    assert_eq!(data["truncated"], false);
    assert_eq!(data["valid"], false);
    assert_eq!(data["files_with_errors"], 1);
    assert!(data["totals"]["errors"].as_u64().unwrap() >= 1);
    assert_eq!(data["file_errors"].as_array().unwrap().len(), 0);
    let files = data["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert!(
        files
            .iter()
            .all(|file| !file["path"].as_str().unwrap().ends_with("notes.md"))
    );
    let bad = files
        .iter()
        .find(|file| file["path"].as_str().unwrap().ends_with("bad_event.txt"))
        .expect("bad_event.txt should be reported");
    assert_eq!(bad["valid"], false);
    assert!(bad["summary"]["errors"].as_u64().unwrap() >= 1);
    assert!(!bad["diagnostics"].as_array().unwrap().is_empty());
    assert!(bad["closing_edit"].is_object());
    let good = files
        .iter()
        .find(|file| file["path"].as_str().unwrap().ends_with("good_event.txt"))
        .expect("good_event.txt should be listed when include_clean_files=true");
    assert_eq!(good["valid"], true);
    assert_eq!(good["diagnostic_count"], 0);

    // Default omits clean files.
    let errors_only = validate_mod_files(
        &manager,
        &ValidateModFilesArgs {
            directory: fixture("mod"),
            recursive: Some(true),
            extensions: None,
            max_files: None,
            max_diagnostics_per_file: None,
            include_clean_files: None,
        },
    );
    let errors_data = ok(&errors_only);
    assert_eq!(errors_data["files_scanned"], 3);
    let listed = errors_data["files"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("bad_event.txt")
    );

    // A clean directory is valid and has no error diagnostics.
    let clean = validate_mod_files(
        &manager,
        &ValidateModFilesArgs {
            directory: fixture("events"),
            recursive: None,
            extensions: None,
            max_files: None,
            max_diagnostics_per_file: None,
            include_clean_files: Some(true),
        },
    );
    let clean_data = ok(&clean);
    assert_eq!(clean_data["valid"], true);
    assert_eq!(clean_data["files_scanned"], 1);
    assert_eq!(clean_data["files_with_errors"], 0);
    assert_eq!(clean_data["totals"]["errors"], 0);

    // Argument validation and path policy.
    let empty = validate_mod_files(
        &manager,
        &ValidateModFilesArgs {
            directory: "  ".to_string(),
            recursive: None,
            extensions: None,
            max_files: None,
            max_diagnostics_per_file: None,
            include_clean_files: None,
        },
    );
    fail(&empty, "INVALID_PARAMS");
    let outside = validate_mod_files(
        &manager,
        &ValidateModFilesArgs {
            directory: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .to_string_lossy()
                .into_owned(),
            recursive: None,
            extensions: None,
            max_files: None,
            max_diagnostics_per_file: None,
            include_clean_files: None,
        },
    );
    fail(&outside, "PATH_NOT_ALLOWED");
}

// ----------------------------------------------------------------------
// search_script
// ----------------------------------------------------------------------

#[test]
fn search_script_respects_comments_strings_and_scope() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "search_sample.txt");

    // Default: comments excluded, strings included.
    let mut args = search_args();
    args.query = "secret_token".to_string();
    args.document_id = Some(doc.clone());
    let response = search_script(&manager, &args);
    let data = ok(&response);
    assert_eq!(data["kind"], "document");
    assert_eq!(data["document_id"], doc);
    assert_eq!(data["files_scanned"], 1);
    assert_eq!(data["match_count"], 2);
    assert_eq!(data["returned"], 2);
    assert_eq!(data["truncated"], false);
    let matches = data["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["line"], 2);
    assert_eq!(matches[0]["match_text"], "secret_token");
    assert_eq!(matches[0]["document_id"], doc);
    assert_eq!(matches[0]["version"], 1);
    assert!(
        matches[0]["line_text"]
            .as_str()
            .unwrap()
            .contains("description")
    );
    assert!(
        matches[0]["context_before"]
            .as_str()
            .unwrap()
            .contains("comment")
    );
    assert_eq!(matches[1]["line"], 3);
    assert_eq!(
        matches[1]["byte_start"].as_u64().unwrap() + 12,
        matches[1]["byte_end"].as_u64().unwrap()
    );
    assert!(matches[0]["range"]["start_line"].as_u64().is_some());

    // Comments included adds the comment occurrence first.
    args.include_comments = Some(true);
    let with_comments = search_script(&manager, &args);
    let comments_data = ok(&with_comments);
    assert_eq!(comments_data["match_count"], 3);
    assert_eq!(comments_data["matches"][0]["line"], 1);

    // Strings excluded leaves only the bare value.
    args.include_comments = Some(false);
    args.include_strings = Some(false);
    let bare = search_script(&manager, &args);
    let bare_data = ok(&bare);
    assert_eq!(bare_data["match_count"], 1);
    assert_eq!(bare_data["matches"][0]["line"], 3);

    // Case sensitivity.
    args.include_strings = None;
    args.query = "SECRET_TOKEN".to_string();
    let insensitive = search_script(&manager, &args);
    assert_eq!(ok(&insensitive)["match_count"], 2);
    args.case_sensitive = Some(true);
    let sensitive = search_script(&manager, &args);
    assert_eq!(ok(&sensitive)["match_count"], 0);
    assert_eq!(ok(&sensitive)["returned"], 0);
    assert!(ok(&sensitive)["matches"].as_array().unwrap().is_empty());
    args.case_sensitive = None;

    // Whole-word matching rejects substrings inside identifiers.
    args.query = "secret".to_string();
    let substring = search_script(&manager, &args);
    assert_eq!(ok(&substring)["match_count"], 2);
    args.whole_word = Some(true);
    let whole = search_script(&manager, &args);
    assert_eq!(ok(&whole)["match_count"], 0);
    args.whole_word = None;
    args.query = "secret_token".to_string();
    args.whole_word = Some(true);
    let whole_token = search_script(&manager, &args);
    assert_eq!(ok(&whole_token)["match_count"], 2);
    args.whole_word = None;

    // Context lines around a match near EOF.
    args.query = "beta".to_string();
    args.context_lines = Some(1);
    let context = search_script(&manager, &args);
    let context_data = ok(&context);
    assert_eq!(context_data["context_lines"], 1);
    assert_eq!(context_data["match_count"], 1);
    let beta = &context_data["matches"][0];
    assert_eq!(beta["line"], 8);
    assert!(
        beta["context_before"]
            .as_str()
            .unwrap()
            .contains("zanzibar")
    );
    assert!(beta["context_after"].is_null());

    // Truncation via max_results.
    args.query = "a".to_string();
    args.context_lines = Some(0);
    args.max_results = Some(1);
    let truncated = search_script(&manager, &args);
    let truncated_data = ok(&truncated);
    assert_eq!(truncated_data["returned"], 1);
    assert!(truncated_data["match_count"].as_u64().unwrap() > 1);
    assert_eq!(truncated_data["truncated"], true);
    assert_eq!(truncated_data["matches"].as_array().unwrap().len(), 1);

    // Path scope reads an uncached file without an open document.
    let fresh_manager = fixtures_manager();
    let mut path_args = search_args();
    path_args.query = "secret_token".to_string();
    path_args.path = Some(fixture("search_sample.txt"));
    let by_path = search_script(&fresh_manager, &path_args);
    let path_data = ok(&by_path);
    assert_eq!(path_data["kind"], "path");
    assert_eq!(path_data["files_scanned"], 1);
    assert_eq!(path_data["match_count"], 2);
    assert!(path_data["matches"][0]["document_id"].is_null());
    assert!(path_data["matches"][0]["version"].is_null());
    assert!(
        path_data["matches"][0]["file_path"]
            .as_str()
            .unwrap()
            .ends_with("search_sample.txt")
    );

    // Directory scope scans all .txt files under the fixture mod directory.
    let mut dir_args = search_args();
    dir_args.query = "is_ruler".to_string();
    dir_args.directory = Some(fixture("mod"));
    let by_dir = search_script(&manager, &dir_args);
    let dir_data = ok(&by_dir);
    assert_eq!(dir_data["kind"], "directory");
    assert_eq!(dir_data["recursive"], true);
    assert_eq!(dir_data["extensions"], serde_json::json!(["txt"]));
    assert_eq!(dir_data["files_scanned"], 3);
    assert_eq!(dir_data["match_count"], 2);
    assert_eq!(dir_data["errors"].as_array().unwrap().len(), 0);
    let file_paths: Vec<&str> = dir_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["file_path"].as_str().unwrap())
        .collect();
    assert!(file_paths.iter().all(|p| p.ends_with(".txt")));
    assert!(!file_paths.iter().any(|p| p.ends_with("notes.md")));

    // Non-recursive directory scan only sees the top-level directory.
    let mut shallow = search_args();
    shallow.query = "add_gold".to_string();
    shallow.directory = Some(fixture("mod"));
    shallow.recursive = Some(false);
    let shallow_resp = search_script(&manager, &shallow);
    assert_eq!(ok(&shallow_resp)["match_count"], 0);
    assert_eq!(ok(&shallow_resp)["files_scanned"], 0);

    // Argument validation: query and scope are required, scopes exclusive.
    let mut missing = search_args();
    missing.query = String::new();
    missing.document_id = Some(doc.clone());
    fail(&search_script(&manager, &missing), "INVALID_PARAMS");
    let mut no_scope = search_args();
    no_scope.query = "x".to_string();
    fail(&search_script(&manager, &no_scope), "INVALID_PARAMS");
    let mut ambiguous = search_args();
    ambiguous.query = "x".to_string();
    ambiguous.document_id = Some(doc.clone());
    ambiguous.path = Some(fixture("search_sample.txt"));
    fail(&search_script(&manager, &ambiguous), "INVALID_PARAMS");
}

#[test]
fn search_script_uses_unsaved_in_memory_edits_of_open_documents() {
    let temp = TempDir::new("search-dirty");
    let path = copy_fixture(&temp, "search_sample.txt", "sample.txt");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // Insert a field with a unique token in memory and apply (no save).
    let prep = call_prepare(
        &manager,
        &doc,
        vec![
            ck3_jomini_mcp::editor::operations::EditOperation::InsertField {
                block_path: vec![],
                key: "fresh_token".to_string(),
                value: "brand_new".to_string(),
                operator: None,
                before_key: None,
                after_key: None,
            },
        ],
    );
    let tx = ok(&prep)["transaction_id"].as_str().unwrap().to_string();
    ok(&call_apply(&manager, &doc, &tx));

    let mut args = search_args();
    args.query = "fresh_token".to_string();
    args.document_id = Some(doc.clone());
    let data = ok(&search_script(&manager, &args)).clone();
    assert_eq!(data["match_count"], 1);
    assert_eq!(data["matches"][0]["document_id"], doc);
    assert_eq!(data["matches"][0]["version"], 2);
    // Disk still has the original content.
    assert!(!temp.read("sample.txt").contains("fresh_token"));
}

// ----------------------------------------------------------------------
// Effect / trigger usage and entry references
// ----------------------------------------------------------------------

#[test]
fn find_effect_usage_classifies_call_forms() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "scripted_effects.txt");

    let mut args = usage_args();
    args.name = "my_custom_effect".to_string();
    args.document_id = Some(doc.clone());
    let response = find_effect_usage(&manager, &args);
    let data = ok(&response);
    assert_eq!(data["kind"], "document");
    assert_eq!(data["usage_kind"], "effect");
    assert_eq!(data["include_definitions"], false);
    assert_eq!(data["include_non_call_values"], false);
    assert_eq!(data["match_count"], 4);
    assert_eq!(data["returned"], 4);
    assert_eq!(data["truncated"], false);
    let matches = data["matches"].as_array().unwrap();
    let yes_count = matches
        .iter()
        .filter(|m| m["call_form"] == "yes_value")
        .count();
    let block_count = matches.iter().filter(|m| m["call_form"] == "block").count();
    assert_eq!(yes_count, 2);
    assert_eq!(block_count, 2);
    assert!(matches.iter().all(|m| m["is_definition"] == false));
    assert!(matches.iter().all(|m| m["usage_kind"] == "effect"));
    let immediate_match = matches
        .iter()
        .find(|m| m["entry_id"] == "root/example.0002/immediate/my_custom_effect")
        .expect("yes usage in example.0002/immediate should be found");
    assert_eq!(immediate_match["call_form"], "yes_value");
    assert_eq!(
        immediate_match["path"],
        serde_json::json!(["example.0002", "immediate", "my_custom_effect"])
    );
    assert_eq!(immediate_match["value_preview"], "yes");
    assert_eq!(immediate_match["value_kind"], "scalar");
    assert_eq!(immediate_match["document_id"], doc);
    assert_eq!(immediate_match["version"], 1);
    assert!(immediate_match["line"].as_u64().unwrap() >= 1);
    assert!(immediate_match["column"].as_u64().unwrap() >= 1);
    assert!(
        immediate_match["context"]
            .as_str()
            .unwrap()
            .contains("my_custom_effect = yes")
    );

    // include_definitions and include_non_call_values do not change this file
    // (there are no root-level definitions or non-yes scalar values).
    args.include_definitions = Some(true);
    let with_defs = find_effect_usage(&manager, &args);
    assert_eq!(ok(&with_defs)["match_count"], 4);
    args.include_definitions = None;
    args.include_non_call_values = Some(true);
    let with_values = find_effect_usage(&manager, &args);
    assert_eq!(ok(&with_values)["match_count"], 4);

    // Root-level block definition and scalar non-call value.
    let (root_doc, _) = open_entry(&manager, "root_definition.txt");
    args.name = "root_effect".to_string();
    args.document_id = Some(root_doc.clone());
    args.include_definitions = None;
    args.include_non_call_values = None;
    let default = find_effect_usage(&manager, &args);
    let default_data = ok(&default);
    assert_eq!(default_data["match_count"], 1);
    assert_eq!(default_data["matches"][0]["call_form"], "yes_value");
    assert_eq!(
        default_data["matches"][0]["entry_id"],
        "root/usage/root_effect"
    );

    args.include_definitions = Some(true);
    let with_definition = find_effect_usage(&manager, &args);
    let def_data = ok(&with_definition);
    assert_eq!(def_data["match_count"], 2);
    let definition = def_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["is_definition"] == true)
        .expect("definition match expected");
    assert_eq!(definition["call_form"], "definition");
    assert_eq!(definition["entry_id"], "root/root_effect");
    assert_eq!(definition["parent_entry_id"], "root");
    assert_eq!(definition["value_kind"], "block");

    args.include_definitions = None;
    args.include_non_call_values = Some(true);
    let with_value = find_effect_usage(&manager, &args);
    let value_data = ok(&with_value);
    assert_eq!(value_data["match_count"], 2);
    let non_call = value_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["call_form"] == "non_call_value")
        .expect("non_call_value match expected");
    assert_eq!(non_call["entry_id"], "root/weird/root_effect");
    assert_eq!(non_call["value_preview"], "42");

    // include_definitions and include_non_call_values together see all three.
    args.include_definitions = Some(true);
    let all = find_effect_usage(&manager, &args);
    assert_eq!(ok(&all)["match_count"], 3);

    // Truncation and errors.
    args.document_id = Some(doc.clone());
    args.name = "my_custom_effect".to_string();
    args.include_non_call_values = None;
    args.max_results = Some(1);
    let limited = find_effect_usage(&manager, &args);
    let limited_data = ok(&limited);
    assert_eq!(limited_data["returned"], 1);
    assert_eq!(limited_data["match_count"], 4);
    assert_eq!(limited_data["truncated"], true);

    let mut bad = usage_args();
    bad.name = "   ".to_string();
    bad.document_id = Some(doc.clone());
    fail(&find_effect_usage(&manager, &bad), "INVALID_PARAMS");
    let mut no_scope = usage_args();
    no_scope.name = "x".to_string();
    fail(&find_effect_usage(&manager, &no_scope), "INVALID_PARAMS");
}

#[test]
fn find_trigger_usage_reports_trigger_matches() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "scripted_triggers.txt");

    let mut args = usage_args();
    args.name = "is_adult_ruler_trigger".to_string();
    args.document_id = Some(doc.clone());
    let response = find_trigger_usage(&manager, &args);
    let data = ok(&response);
    assert_eq!(data["usage_kind"], "trigger");
    assert_eq!(data["match_count"], 2);
    let matches = data["matches"].as_array().unwrap();
    assert_eq!(
        matches.iter().filter(|m| m["call_form"] == "block").count(),
        1
    );
    assert_eq!(
        matches
            .iter()
            .filter(|m| m["call_form"] == "yes_value")
            .count(),
        1
    );
    assert!(matches.iter().all(|m| m["usage_kind"] == "trigger"));

    args.name = "has_brave_or_diligent_trigger".to_string();
    let second = find_trigger_usage(&manager, &args);
    let second_data = ok(&second);
    assert_eq!(second_data["match_count"], 3);
    let entries: Vec<&str> = second_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["entry_id"].as_str().unwrap())
        .collect();
    assert!(entries.contains(&"root/scripted_triggers/has_brave_or_diligent_trigger"));
    assert!(entries.contains(&"root/example.0003/trigger/has_brave_or_diligent_trigger"));
    assert!(
        entries.contains(
            &"root/example.0003/trigger/custom_description/has_brave_or_diligent_trigger"
        )
    );

    // Name search is exact (case-sensitive) on the decoded key.
    args.name = "HAS_BRAVE_OR_DILIGENT_TRIGGER".to_string();
    assert_eq!(ok(&find_trigger_usage(&manager, &args))["match_count"], 0);

    // Path scope works without an open document.
    let fresh_manager = fixtures_manager();
    let mut by_path = usage_args();
    by_path.name = "has_brave_or_diligent_trigger".to_string();
    by_path.path = Some(fixture("scripted_triggers.txt"));
    let path_data = ok(&find_trigger_usage(&fresh_manager, &by_path)).clone();
    assert_eq!(path_data["kind"], "path");
    assert_eq!(path_data["match_count"], 3);
    assert!(path_data["matches"][0]["document_id"].is_null());
}

#[test]
fn find_entry_references_reports_roles_and_filters() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "search_sample.txt");

    let mut args = reference_args();
    args.name = "secret_token".to_string();
    args.document_id = Some(doc.clone());
    args.substring = Some(true);
    let response = find_entry_references(&manager, &args);
    let data = ok(&response);
    assert_eq!(data["kind"], "document");
    assert_eq!(data["case_sensitive"], true);
    assert_eq!(data["substring"], true);
    assert_eq!(data["match_count"], 2);
    assert_eq!(data["returned"], 2);
    let matches = data["matches"].as_array().unwrap();
    let string_match = matches.iter().find(|m| m["role"] == "string").unwrap();
    assert_eq!(string_match["token_kind"], "quoted");
    assert_eq!(string_match["key"], "description");
    assert_eq!(string_match["entry_id"], "root/description");
    assert_eq!(string_match["parent_entry_id"], "root");
    assert_eq!(string_match["path"], serde_json::json!(["description"]));
    assert_eq!(
        string_match["value"],
        "a string with secret_token and \"escaped quotes\""
    );
    assert!(string_match["raw_text"].as_str().unwrap().starts_with('"'));
    assert_eq!(string_match["is_definition"], false);
    assert_eq!(string_match["line"], 2);
    assert_eq!(string_match["document_id"], doc);
    assert_eq!(string_match["version"], 1);

    let value_match = matches.iter().find(|m| m["role"] == "value").unwrap();
    assert_eq!(value_match["token_kind"], "unquoted");
    assert_eq!(value_match["key"], "plain");
    assert_eq!(value_match["entry_id"], "root/plain");
    assert_eq!(value_match["raw_text"], "secret_token");
    assert_eq!(value_match["value"], "secret_token");
    assert_eq!(value_match["line"], 3);

    // Quoted string values can be excluded; quoted keys are also keys.
    args.include_strings = Some(false);
    let no_strings = find_entry_references(&manager, &args);
    let no_strings_data = ok(&no_strings);
    assert_eq!(no_strings_data["match_count"], 1);
    assert_eq!(no_strings_data["matches"][0]["role"], "value");
    args.include_strings = None;

    args.name = "quoted_key".to_string();
    let key_only = find_entry_references(&manager, &args);
    let key_data = ok(&key_only);
    assert_eq!(key_data["match_count"], 1);
    assert_eq!(key_data["matches"][0]["role"], "field_key");
    assert_eq!(key_data["matches"][0]["token_kind"], "unquoted");
    assert_eq!(key_data["matches"][0]["key"], "quoted_key");
    assert_eq!(key_data["matches"][0]["entry_id"], "root/quoted_key");

    args.include_keys = Some(false);
    let no_keys = find_entry_references(&manager, &args);
    assert_eq!(ok(&no_keys)["match_count"], 0);
    args.include_keys = None;

    // Quoted keys are matched by their decoded value.
    args.name = "quoted key".to_string();
    let quoted_key = find_entry_references(&manager, &args);
    let quoted_data = ok(&quoted_key);
    assert_eq!(quoted_data["match_count"], 1);
    assert_eq!(quoted_data["matches"][0]["role"], "field_key");
    assert_eq!(quoted_data["matches"][0]["token_kind"], "quoted");
    assert_eq!(quoted_data["matches"][0]["raw_text"], "\"quoted key\"");
    assert_eq!(quoted_data["matches"][0]["entry_id"], "root/quoted%20key");
    assert_eq!(
        quoted_data["matches"][0]["path"],
        serde_json::json!(["quoted key"])
    );

    // Case sensitivity defaults to true.
    args.name = "QUOTED_KEY".to_string();
    assert_eq!(
        ok(&find_entry_references(&manager, &args))["match_count"],
        0
    );
    args.case_sensitive = Some(false);
    assert_eq!(
        ok(&find_entry_references(&manager, &args))["match_count"],
        1
    );
    args.case_sensitive = None;

    // Substring matching.
    args.name = "quoted".to_string();
    args.substring = Some(true);
    let substring = find_entry_references(&manager, &args);
    let substring_data = ok(&substring);
    assert_eq!(substring_data["match_count"], 2);
    let kinds: Vec<&str> = substring_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["token_kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"quoted"));
    assert!(kinds.contains(&"unquoted"));
    args.substring = None;

    // Definition exclusion on root-level block keys.
    let (root_doc, _) = open_entry(&manager, "root_definition.txt");
    args.name = "root_effect".to_string();
    args.document_id = Some(root_doc.clone());
    let all = find_entry_references(&manager, &args);
    let all_data = ok(&all);
    assert_eq!(all_data["match_count"], 3);
    let definitions: Vec<&Value> = all_data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["is_definition"] == true)
        .collect();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0]["entry_id"], "root/root_effect");
    assert_eq!(definitions[0]["role"], "field_key");

    args.exclude_definitions = Some(true);
    let excluded = find_entry_references(&manager, &args);
    let excluded_data = ok(&excluded);
    assert_eq!(excluded_data["match_count"], 2);
    assert!(
        excluded_data["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["is_definition"] == false)
    );

    args.exclude_definitions = None;
    args.max_results = Some(1);
    let limited = find_entry_references(&manager, &args);
    let limited_data = ok(&limited);
    assert_eq!(limited_data["returned"], 1);
    assert_eq!(limited_data["match_count"], 3);
    assert_eq!(limited_data["truncated"], true);

    let mut bad = reference_args();
    bad.name = String::new();
    bad.document_id = Some(doc.clone());
    fail(&find_entry_references(&manager, &bad), "INVALID_PARAMS");

    // Directory scope aggregates references across files.
    let mut dir = reference_args();
    dir.name = "is_ruler".to_string();
    dir.directory = Some(fixture("mod"));
    let dir_response = find_entry_references(&manager, &dir);
    let dir_data = ok(&dir_response);
    assert_eq!(dir_data["files_scanned"], 3);
    assert_eq!(dir_data["match_count"], 2);
    assert!(
        dir_data["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["role"] == "field_key")
    );
}

// ----------------------------------------------------------------------
// get_entry_context
// ----------------------------------------------------------------------

#[test]
fn get_entry_context_reports_ancestors_siblings_and_source() {
    let manager = fixtures_manager();
    let (doc, _) = open_entry(&manager, "events/example_event.txt");

    let response = get_entry_context(
        &manager,
        &GetEntryContextArgs {
            document_id: doc.clone(),
            entry_id: "root/example.0001/immediate/if".to_string(),
            context_lines: None,
            sibling_limit: None,
            include_source: None,
        },
    );
    let data = ok(&response);
    assert_eq!(data["entry_id"], "root/example.0001/immediate/if");
    assert_eq!(data["parent_entry_id"], "root/example.0001/immediate");
    assert_eq!(
        data["path"],
        serde_json::json!(["example.0001", "immediate", "if"])
    );
    assert_eq!(data["entry"]["key"], "if");
    assert_eq!(data["entry"]["operator"], "=");
    assert_eq!(data["entry"]["value_kind"], "block");
    assert!(data["entry"]["children"].is_null());
    assert_eq!(data["index_in_parent"], 1);
    assert_eq!(data["sibling_count"], 2);

    // Ancestors from root down to the immediate parent block.
    let ancestors = data["ancestors"].as_array().unwrap();
    assert_eq!(ancestors.len(), 3);
    assert_eq!(ancestors[0]["entry_id"], "root");
    assert_eq!(ancestors[0]["item_kind"], "root");
    assert_eq!(ancestors[0]["child_count"], 2);
    assert_eq!(ancestors[1]["entry_id"], "root/example.0001");
    assert_eq!(ancestors[1]["item_kind"], "field");
    assert_eq!(ancestors[1]["key"], "example.0001");
    assert_eq!(ancestors[1]["operator"], "=");
    assert_eq!(ancestors[1]["child_count"], 4);
    assert_eq!(ancestors[2]["entry_id"], "root/example.0001/immediate");
    assert_eq!(ancestors[2]["key"], "immediate");
    assert_eq!(ancestors[2]["child_count"], 2);

    // Siblings before/after in order.
    let siblings = &data["siblings"];
    let before = siblings["before"].as_array().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["key"], "add_gold");
    assert_eq!(
        before[0]["entry_id"],
        "root/example.0001/immediate/add_gold"
    );
    assert!(siblings["after"].as_array().unwrap().is_empty());
    assert_eq!(siblings["before_truncated"], false);
    assert_eq!(siblings["after_truncated"], false);

    // Exact source plus surrounding context lines.
    let source = data["source"].as_str().unwrap();
    assert!(source.starts_with("if = {"));
    assert!(source.contains("limit = { has_trait = brave }"));
    assert!(source.contains("add_prestige = 50"));
    assert_eq!(data["source_truncated"], false);
    let context = &data["context"];
    let start_line = context["start_line"].as_u64().unwrap();
    let end_line = context["end_line"].as_u64().unwrap();
    let range_start_line = data["range"]["start_line"].as_u64().unwrap();
    let range_end_line = data["range"]["end_line"].as_u64().unwrap();
    assert!(start_line < range_start_line);
    assert!(end_line > range_end_line);
    assert!(context["text"].as_str().unwrap().contains("add_gold = 25"));
    assert!(
        context["text"]
            .as_str()
            .unwrap()
            .contains("add_prestige = 50")
    );
    assert_eq!(context["truncated"], false);

    // include_source=false omits the exact entry source.
    let no_source = get_entry_context(
        &manager,
        &GetEntryContextArgs {
            document_id: doc.clone(),
            entry_id: "root/example.0001/immediate/if".to_string(),
            context_lines: Some(0),
            sibling_limit: Some(0),
            include_source: Some(false),
        },
    );
    let no_source_data = ok(&no_source);
    assert!(no_source_data["source"].is_null());
    assert!(no_source_data["source_truncated"].is_null());
    let zero = &no_source_data["siblings"];
    assert!(zero["before"].as_array().unwrap().is_empty());
    assert!(zero["after"].as_array().unwrap().is_empty());
    assert_eq!(zero["before_truncated"], true);
    assert_eq!(zero["after_truncated"], false);

    // Scalar entry context has no ancestors beyond its parent and no siblings
    // when it is the only item.
    let scalar = get_entry_context(
        &manager,
        &GetEntryContextArgs {
            document_id: doc.clone(),
            entry_id: "root/example.0001/option/ai_chance/base".to_string(),
            context_lines: Some(1),
            sibling_limit: Some(5),
            include_source: None,
        },
    );
    let scalar_data = ok(&scalar);
    assert_eq!(scalar_data["entry"]["key"], "base");
    assert_eq!(scalar_data["sibling_count"], 1);
    assert_eq!(scalar_data["index_in_parent"], 0);
    assert!(
        scalar_data["siblings"]["before"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        scalar_data["siblings"]["after"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Errors: entry not found, root has no entry context, doc metadata lifted.
    let missing = get_entry_context(
        &manager,
        &GetEntryContextArgs {
            document_id: doc.clone(),
            entry_id: "root/example.0001/does_not_exist".to_string(),
            context_lines: None,
            sibling_limit: None,
            include_source: None,
        },
    );
    let details = fail(&missing, "ENTRY_NOT_FOUND");
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);
    assert_eq!(missing.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(missing.version, Some(1));
    assert!(
        missing
            .path
            .as_deref()
            .unwrap()
            .ends_with("example_event.txt")
    );

    let root = get_entry_context(
        &manager,
        &GetEntryContextArgs {
            document_id: doc.clone(),
            entry_id: "root".to_string(),
            context_lines: None,
            sibling_limit: None,
            include_source: None,
        },
    );
    fail(&root, "INVALID_PARAMS");
}
