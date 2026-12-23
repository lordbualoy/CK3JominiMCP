//! Editing workflow tests: prepare/preview/apply/save, lossless formatting,
//! operation validation, stale transactions and read-only refusal.

mod common;

use ck3_jomini_mcp::editor::operations::EditOperation;
use ck3_jomini_mcp::inspector::GetSourceRangeArgs;
use ck3_jomini_mcp::mcp::ToolResponse;
use ck3_jomini_mcp::mcp::tools::get_source_range;
use common::*;

fn root_text(manager: &ck3_jomini_mcp::DocumentManager, doc: &str) -> String {
    let response = get_source_range(
        manager,
        &GetSourceRangeArgs {
            document_id: doc.to_string(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    ok(&response)["text"].as_str().unwrap().to_string()
}

fn transaction_id(response: &ToolResponse) -> String {
    ok(response)["transaction_id"]
        .as_str()
        .expect("transaction_id present")
        .to_string()
}

fn insert_field(
    block_path: &[&str],
    key: &str,
    value: &str,
    operator: Option<&str>,
    before_key: Option<&str>,
    after_key: Option<&str>,
) -> EditOperation {
    EditOperation::InsertField {
        block_path: block_path.iter().map(|s| s.to_string()).collect(),
        key: key.to_string(),
        value: value.to_string(),
        operator: operator.map(str::to_string),
        before_key: before_key.map(str::to_string),
        after_key: after_key.map(str::to_string),
    }
}

fn replace_value(
    block_path: &[&str],
    key: &str,
    occurrence: Option<usize>,
    value: &str,
) -> EditOperation {
    EditOperation::ReplaceValue {
        block_path: block_path.iter().map(|s| s.to_string()).collect(),
        key: key.to_string(),
        occurrence,
        value: value.to_string(),
    }
}

fn remove_field(block_path: &[&str], key: &str, occurrence: Option<usize>) -> EditOperation {
    EditOperation::RemoveField {
        block_path: block_path.iter().map(|s| s.to_string()).collect(),
        key: key.to_string(),
        occurrence,
    }
}

// ----------------------------------------------------------------------
// Full workflow and disk synchronization boundary
// ----------------------------------------------------------------------

#[test]
fn prepare_preview_apply_and_save_keep_changes_in_memory_until_save() {
    let temp = TempDir::new("editor-workflow");
    let path = copy_fixture(
        &temp,
        "events/example_event.txt",
        "events/example_event.txt",
    );
    let original = temp.read_bytes("events/example_event.txt");
    let manager = manager_for(temp.path(), true);

    let open = call_open(&manager, &path);
    let open_data = ok(&open);
    let doc = open_data["document_id"].as_str().unwrap().to_string();
    assert_eq!(open_data["version"], 1);
    assert_eq!(open_data["already_open"], false);
    assert_eq!(open_data["valid"], true);
    assert_eq!(open_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(open.version, Some(1));
    assert_eq!(open.document_id.as_deref(), Some(doc.as_str()));

    // Prepare: memory only.
    let prepared = call_prepare(
        &manager,
        &doc,
        vec![insert_field(
            &["example.0001", "immediate"],
            "add_prestige",
            "50",
            None,
            Some("add_gold"),
            None,
        )],
    );
    let prepared_data = ok(&prepared);
    let tx = prepared_data["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(tx, "tx-1");
    assert_eq!(prepared_data["document_id"], doc);
    assert_eq!(prepared_data["base_version"], 1);
    assert_eq!(prepared_data["operation_count"], 1);
    assert_eq!(prepared_data["changed"], true);
    assert_eq!(prepared_data["is_noop"], false);
    assert_eq!(prepared_data["introduces_errors"], false);
    assert_eq!(prepared_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(prepared_data["diagnostics"], serde_json::json!([]));
    assert!(prepared_data["proposed_hash"].as_str().unwrap().len() == 64);
    assert!(prepared_data["created_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(prepared.version, Some(1));

    let status_after_prepare = call_status(&manager, &doc);
    let status_data = ok(&status_after_prepare);
    assert_eq!(status_data["version"], 1);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["applied_edits"], 0);
    let pending = status_data["pending_transactions"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["transaction_id"], tx);
    assert_eq!(pending[0]["base_version"], 1);
    assert_eq!(pending[0]["current_version"], 1);
    assert_eq!(pending[0]["applied"], false);
    assert_eq!(pending[0]["stale"], false);
    assert_eq!(pending[0]["is_noop"], false);
    assert_eq!(pending[0]["introduces_errors"], false);

    // Preview: diff + diagnostics, no mutation.
    let preview = call_preview(&manager, &doc, &tx);
    let preview_data = ok(&preview);
    assert_eq!(preview_data["transaction_id"], tx);
    assert_eq!(preview_data["base_version"], 1);
    assert_eq!(preview_data["current_version"], 1);
    assert_eq!(preview_data["changed"], true);
    assert_eq!(preview_data["is_noop"], false);
    assert_eq!(preview_data["applied_to_disk"], false);
    assert_eq!(preview_data["applied_to_memory"], false);
    assert_eq!(preview_data["introduces_errors"], false);
    assert_eq!(preview_data["diagnostics"], serde_json::json!([]));
    assert_eq!(preview_data["diff"]["additions"], 1);
    assert_eq!(preview_data["diff"]["deletions"], 0);
    assert_eq!(preview_data["diff"]["changed"], 1);
    assert_eq!(preview_data["diff"]["truncated"], false);
    assert!(
        preview_data["diff"]["unified"]
            .as_str()
            .unwrap()
            .contains("+\t\tadd_prestige = 50")
    );
    assert_eq!(preview.version, Some(1));
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 1);
    assert_eq!(temp.read_bytes("events/example_event.txt"), original);
    let before_apply = call_list_fields(&manager, &doc, &["example.0001", "immediate"]);
    assert_eq!(ok(&before_apply)["field_count"], 2);

    // Apply: memory mutation only, full reparse, version increments.
    let applied = call_apply(&manager, &doc, &tx);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["transaction_id"], tx);
    assert_eq!(applied_data["previous_version"], 1);
    assert_eq!(applied_data["base_version"], 1);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["changed"], true);
    assert_eq!(applied_data["dirty"], true);
    assert_eq!(applied_data["applied_to_disk"], false);
    assert_eq!(applied_data["introduces_errors"], false);
    assert_eq!(applied.version, Some(2));
    assert_eq!(applied_data["diagnostics_summary"]["errors"], 0);

    let after_apply = call_list_fields(&manager, &doc, &["example.0001", "immediate"]);
    let after_apply_data = ok(&after_apply);
    assert_eq!(after_apply_data["field_count"], 3);
    assert_eq!(after_apply_data["fields"][0]["key"], "add_prestige");
    assert_eq!(after_apply_data["fields"][0]["value_preview"], "50");
    assert_eq!(after_apply_data["fields"][0]["operator"], "=");
    assert_eq!(after_apply_data["fields"][1]["key"], "add_gold");
    let in_memory = root_text(&manager, &doc);
    assert!(in_memory.contains("\t\tadd_prestige = 50\n"));
    let restored = in_memory.replacen(
        "\t\tadd_prestige = 50\n\t\tadd_gold = 25\n",
        "\t\tadd_gold = 25\n",
        1,
    );
    assert_eq!(restored, String::from_utf8_lossy(&original));
    assert_eq!(
        temp.read_bytes("events/example_event.txt"),
        original,
        "apply_edit must never write to disk"
    );

    let status_dirty = call_status(&manager, &doc);
    let dirty_data = ok(&status_dirty);
    assert_eq!(dirty_data["version"], 2);
    assert_eq!(dirty_data["dirty"], true);
    assert_eq!(dirty_data["applied_edits"], 1);
    assert_ne!(dirty_data["current_hash"], dirty_data["last_synced_hash"]);
    assert!(dirty_data.get("last_saved_at").is_none());
    assert!(dirty_data["last_modified_at"].is_string());
    let pending = dirty_data["pending_transactions"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["applied"], true);
    assert_eq!(pending[0]["applied_version"], 2);
    assert_eq!(pending[0]["stale"], true);
    assert_eq!(pending[0]["stale_reason"], "already_applied");

    // Save: backup original, write in-memory source atomically, no version bump.
    let saved = call_save(&manager, &doc);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert!(saved_data.get("reason").is_none());
    assert_eq!(saved_data["dirty"], false);
    assert_eq!(saved_data["version"], 2);
    let bytes_written = saved_data["bytes_written"].as_u64().unwrap();
    assert_eq!(bytes_written as usize, in_memory.len());
    let backup_path = saved_data["backup_path"].as_str().expect("backup path");
    assert!(std::path::Path::new(backup_path).is_file());
    let backup_name = std::path::Path::new(backup_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(backup_name.starts_with("example_event.txt.bak-"));
    assert_eq!(std::fs::read(backup_path).unwrap(), original);
    assert_eq!(saved_data["content_hash"].as_str().unwrap().len(), 64);
    assert_eq!(
        temp.read_bytes("events/example_event.txt"),
        in_memory.as_bytes()
    );
    let backups = backup_files(&temp.join("events"), "example_event.txt");
    assert_eq!(backups.len(), 1);

    let status_saved = call_status(&manager, &doc);
    let saved_status = ok(&status_saved);
    assert_eq!(saved_status["version"], 2);
    assert_eq!(saved_status["dirty"], false);
    assert_eq!(
        saved_status["current_hash"],
        saved_status["last_synced_hash"]
    );
    assert_eq!(saved_status["current_hash"], saved_data["content_hash"]);
    assert!(saved_status["last_saved_at"].is_string());
    assert_eq!(saved_status["applied_edits"], 1);

    // Saving a clean document is a successful no-op.
    let no_changes = call_save(&manager, &doc);
    let no_changes_data = ok(&no_changes);
    assert_eq!(no_changes_data["saved"], false);
    assert_eq!(no_changes_data["reason"], "no_changes");
    assert_eq!(no_changes_data["bytes_written"], 0);
    assert_eq!(no_changes_data["version"], 2);
    assert_eq!(no_changes_data["dirty"], false);
    assert!(no_changes_data.get("backup_path").is_none());
    assert_eq!(
        backup_files(&temp.join("events"), "example_event.txt").len(),
        1
    );
    assert_eq!(
        temp.read_bytes("events/example_event.txt"),
        in_memory.as_bytes()
    );
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 2);
}

// ----------------------------------------------------------------------
// All six operations, formatting, indentation and operators
// ----------------------------------------------------------------------

#[test]
fn all_six_operations_chain_and_preserve_layout_operators_and_comments() {
    let temp = TempDir::new("editor-ops");
    let initial = "namespace = test\n\nentry = {\n\talpha = 1\n\tbeta = yes\n\tblock = {\n\t\tinner = 5\n\t\tdrop_me = no\n\t}\n\told = {\n\t\tlegacy = 1\n\t}\n\tlist = {\n\t\tfirst = 1\n\t\tsecond = 2\n\t}\n}\n";
    let path = temp.write("sample.txt", initial);
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    let operations = vec![
        // 1. Insert field with a non-default operator and placement before a key.
        insert_field(&["entry"], "zeta", "10", Some(">="), Some("alpha"), None),
        // 2. Quoted key, quoted value, placement after a key.
        insert_field(
            &["entry"],
            "quoted key",
            "\"value with spaces\"",
            None,
            None,
            Some("beta"),
        ),
        // 3. Replace an existing scalar value.
        replace_value(&["entry"], "alpha", None, "42"),
        // 4. Insert a non-empty block at the end of a block.
        EditOperation::InsertBlock {
            block_path: vec!["entry".into()],
            key: "new_block".into(),
            body: "x = 1\nnested = { z = 3 }".into(),
            operator: None,
            before_key: None,
            after_key: None,
        },
        // 5. Replace the body of a block, keeping key/operator/braces.
        EditOperation::ReplaceBlock {
            block_path: vec!["entry".into()],
            key: "old".into(),
            occurrence: None,
            body: "fresh = 99".into(),
        },
        // 6. Move a field across blocks before an anchor key.
        EditOperation::MoveField {
            from_block_path: vec!["entry".into(), "block".into()],
            key: "inner".into(),
            occurrence: None,
            to_block_path: vec!["entry".into(), "list".into()],
            before_key: Some("second".into()),
            after_key: None,
        },
        // 7. Remove a field including its whole line.
        remove_field(&["entry"], "beta", None),
    ];
    let prepared = call_prepare(&manager, &doc, operations.clone());
    let prepared_data = ok(&prepared);
    assert_eq!(prepared_data["operation_count"], 7);
    assert_eq!(prepared_data["base_version"], 1);
    assert_eq!(prepared_data["changed"], true);
    assert_eq!(prepared_data["introduces_errors"], false);
    assert_eq!(prepared_data["diagnostics_summary"]["errors"], 0);
    let tx = transaction_id(&prepared);

    let preview = call_preview(&manager, &doc, &tx);
    let preview_data = ok(&preview);
    assert_eq!(preview_data["current_version"], 1);
    assert_eq!(preview_data["operation_count"], 7);
    let unified = preview_data["diff"]["unified"].as_str().unwrap();
    assert!(unified.contains("+\tzeta >= 10"));
    assert!(unified.contains("+\t\"quoted key\" = \"value with spaces\""));
    assert!(unified.contains("-\talpha = 1"));
    assert!(unified.contains("+\talpha = 42"));
    assert!(unified.contains("+\tnew_block = {"));
    assert!(unified.contains("+\t\tfresh = 99"));
    assert!(unified.contains("-\t\tinner = 5"));
    assert!(unified.contains("+\t\tinner = 5"));
    assert!(unified.contains("-\tbeta = yes"));
    // Preview did not mutate the document.
    assert_eq!(root_text(&manager, &doc), initial);

    let applied = call_apply(&manager, &doc, &tx);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["previous_version"], 1);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["changed"], true);
    assert_eq!(applied_data["dirty"], true);
    assert_eq!(applied_data["diagnostics_summary"]["errors"], 0);

    let expected = "namespace = test\n\nentry = {\n\tzeta >= 10\n\talpha = 42\n\t\"quoted key\" = \"value with spaces\"\n\tblock = {\n\t\tdrop_me = no\n\t}\n\told = {\n\t\tfresh = 99\n\t}\n\tlist = {\n\t\tfirst = 1\n\t\tinner = 5\n\t\tsecond = 2\n\t}\n\tnew_block = {\n\t\tx = 1\n\t\tnested = { z = 3 }\n\t}\n}\n";
    assert_eq!(root_text(&manager, &doc), expected);
    assert_eq!(temp.read("sample.txt"), initial, "in-memory edits only");
    assert_eq!(
        ok(&call_list_fields(&manager, &doc, &["entry", "list"]))["field_count"],
        3
    );

    // Save writes exactly the expected bytes, including preserved tabs.
    let saved = call_save(&manager, &doc);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert_eq!(
        saved_data["bytes_written"].as_u64().unwrap() as usize,
        expected.len()
    );
    assert_eq!(temp.read("sample.txt"), expected);
    assert_eq!(
        std::fs::read(saved_data["backup_path"].as_str().unwrap()).unwrap(),
        initial.as_bytes()
    );
}

// ----------------------------------------------------------------------
// CRLF fidelity and no-op transactions
// ----------------------------------------------------------------------

#[test]
fn crlf_documents_keep_crlf_for_insertions_and_replacements() {
    let temp = TempDir::new("editor-crlf");
    let initial = "entry = {\r\n\talpha = 1\r\n}\r\n";
    let path = temp.write("crlf.txt", initial);
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    let tx1 = call_prepare(
        &manager,
        &doc,
        vec![replace_value(&["entry"], "alpha", None, "2")],
    );
    let tx1_id = transaction_id(&tx1);
    assert_eq!(
        ok(&call_apply(&manager, &doc, &tx1_id))["applied_version"],
        2
    );

    let tx2 = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&["entry"], "beta", "yes", None, None, None)],
    );
    let tx2_id = transaction_id(&tx2);
    assert_eq!(
        ok(&call_apply(&manager, &doc, &tx2_id))["applied_version"],
        3
    );

    let tx3 = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::InsertBlock {
            block_path: vec!["entry".into()],
            key: "new".into(),
            body: "x = 1\ny = 2".into(),
            operator: None,
            before_key: None,
            after_key: None,
        }],
    );
    let tx3_id = transaction_id(&tx3);
    assert_eq!(
        ok(&call_apply(&manager, &doc, &tx3_id))["applied_version"],
        4
    );

    let expected = "entry = {\r\n\talpha = 2\r\n\tbeta = yes\r\n\tnew = {\r\n\t\tx = 1\r\n\t\ty = 2\r\n\t}\r\n}\r\n";
    let actual = root_text(&manager, &doc);
    assert_eq!(actual, expected);
    assert!(!actual.replace("\r\n", "").contains('\n'));
    assert!(!actual.replace("\r\n", "").contains('\r'));
    assert_eq!(ok(&call_status(&manager, &doc))["line_count"], 8);
}

#[test]
fn noop_transaction_reports_no_change_but_apply_still_increments_version() {
    let temp = TempDir::new("editor-noop");
    let path = temp.write("noop.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    let prepared = call_prepare(&manager, &doc, vec![replace_value(&[], "a", None, "1")]);
    let prepared_data = ok(&prepared);
    let tx = transaction_id(&prepared);
    assert_eq!(prepared_data["changed"], false);
    assert_eq!(prepared_data["is_noop"], true);
    assert_eq!(prepared_data["introduces_errors"], false);
    assert_eq!(prepared_data["operation_count"], 1);

    let preview = call_preview(&manager, &doc, &tx);
    let preview_data = ok(&preview);
    assert_eq!(preview_data["changed"], false);
    assert_eq!(preview_data["is_noop"], true);
    assert_eq!(preview_data["diff"]["additions"], 0);
    assert_eq!(preview_data["diff"]["deletions"], 0);
    assert_eq!(preview_data["diff"]["changed"], 0);
    assert_eq!(preview_data["diff"]["unified"], "");
    assert_eq!(preview_data["applied_to_memory"], false);
    assert_eq!(preview_data["applied_to_disk"], false);

    let applied = call_apply(&manager, &doc, &tx);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["previous_version"], 1);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["changed"], false);
    assert_eq!(applied_data["dirty"], false);
    assert_eq!(applied_data["applied_to_disk"], false);
    assert_eq!(root_text(&manager, &doc), "a = 1\n");

    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["applied_edits"], 1);
    assert_eq!(status_data["pending_transactions"][0]["applied"], true);
    assert_eq!(status_data["pending_transactions"][0]["is_noop"], true);
}

// ----------------------------------------------------------------------
// Syntax-error detection at prepare/preview/apply
// ----------------------------------------------------------------------

#[test]
fn transaction_that_introduces_syntax_errors_is_flagged_and_rejected_on_apply() {
    let temp = TempDir::new("editor-syntax");
    let path = copy_fixture(&temp, "duplicate_keys.txt", "duplicate_keys.txt");
    let original = temp.read("duplicate_keys.txt");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // Inserting a value containing an inline comment before `second` comments
    // out the closing brace of the inline `code` block on that line.
    let operations = vec![insert_field(
        &["code"],
        "third",
        "1 # trailing",
        None,
        Some("second"),
        None,
    )];
    let prepared = call_prepare(&manager, &doc, operations.clone());
    let prepared_data = ok(&prepared);
    let tx = transaction_id(&prepared);
    assert_eq!(prepared_data["base_version"], 1);
    assert_eq!(prepared_data["changed"], true);
    assert_eq!(prepared_data["is_noop"], false);
    assert_eq!(prepared_data["introduces_errors"], true);
    assert!(
        prepared_data["diagnostics_summary"]["errors"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let diagnostics = prepared_data["diagnostics"].as_array().unwrap();
    assert!(diagnostics.iter().any(|d| d["severity"] == "error"));
    assert!(prepared.message.contains("WARNING"));

    // Preview still works, shows the diff and the error diagnostics, but warns.
    let preview = call_preview(&manager, &doc, &tx);
    let preview_data = ok(&preview);
    assert_eq!(preview_data["introduces_errors"], true);
    assert_eq!(preview_data["applied_to_memory"], false);
    assert_eq!(preview_data["applied_to_disk"], false);
    assert!(
        preview_data["diagnostics_summary"]["errors"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let unified = preview_data["diff"]["unified"].as_str().unwrap();
    assert!(unified.contains("third = 1 # trailing"));
    assert!(preview.message.contains("WARNING"));
    assert!(
        preview
            .message
            .contains("preview only, nothing was modified")
    );

    // Apply rejects with SYNTAX_ERROR and leaves the live document untouched.
    let applied = call_apply(&manager, &doc, &tx);
    let details = fail(&applied, "SYNTAX_ERROR");
    assert_eq!(details["transaction_id"], tx);
    assert!(details["diagnostics_summary"]["errors"].as_u64().unwrap() >= 1);
    let errors = details["errors"].as_array().unwrap();
    assert!(!errors.is_empty());
    assert!(errors.iter().all(|d| d["severity"] == "error"));
    assert!(
        details["hint"]
            .as_str()
            .unwrap()
            .contains("prepare a new transaction")
    );
    assert_eq!(applied.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(applied.version, Some(1));
    assert!(
        applied
            .path
            .as_deref()
            .unwrap()
            .ends_with("duplicate_keys.txt")
    );

    assert_eq!(root_text(&manager, &doc), original);
    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 1);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["applied_edits"], 0);
    let pending = &status_data["pending_transactions"][0];
    assert_eq!(pending["applied"], false);
    assert_eq!(pending["stale"], false);
    assert_eq!(pending["introduces_errors"], true);
    assert_eq!(temp.read("duplicate_keys.txt"), original);

    // The rejected transaction stays pending but a fresh valid transaction
    // (sharing the same base version) can still be prepared and applied.
    let valid = call_prepare(
        &manager,
        &doc,
        vec![replace_value(&["block"], "item", Some(1), "second_changed")],
    );
    let valid_data = ok(&valid);
    let valid_tx = transaction_id(&valid);
    assert_eq!(valid_data["transaction_id"], "tx-2");
    assert_eq!(valid_data["introduces_errors"], false);
    let valid_applied = call_apply(&manager, &doc, &valid_tx);
    let valid_applied_data = ok(&valid_applied);
    assert_eq!(valid_applied_data["applied_version"], 2);
    assert_eq!(valid_applied_data["changed"], true);
    assert_eq!(valid_applied_data["dirty"], true);
    let updated = root_text(&manager, &doc);
    assert!(updated.contains("\titem = second_changed\n"));
    assert!(updated.contains("\titem = first\n"));

    // The invalid transaction is still pending, but after tx-2 advances the
    // document it is stale because its base version is no longer current.
    let stale = call_apply(&manager, &doc, &tx);
    let stale_details = fail(&stale, "TRANSACTION_STALE");
    assert_eq!(stale_details["transaction_id"], tx);
    assert_eq!(stale_details["reason"], "version_changed");
    assert_eq!(stale_details["base_version"], 1);
    assert_eq!(stale_details["current_version"], 2);
    let stale_preview = call_preview(&manager, &doc, &tx);
    let stale_preview_details = fail(&stale_preview, "TRANSACTION_STALE");
    assert_eq!(stale_preview_details["reason"], "version_changed");
}

// ----------------------------------------------------------------------
// Staleness and unknown transactions
// ----------------------------------------------------------------------

#[test]
fn stale_transactions_report_reasons_and_are_pruned_by_new_prepare() {
    let temp = TempDir::new("editor-stale");
    let path = copy_fixture(&temp, "events/example_event.txt", "example_event.txt");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    let tx1 = transaction_id(&call_prepare(
        &manager,
        &doc,
        vec![replace_value(
            &["example.0001", "trigger"],
            "age",
            None,
            "18",
        )],
    ));
    let tx2 = transaction_id(&call_prepare(
        &manager,
        &doc,
        vec![replace_value(
            &["example.0001", "trigger"],
            "age",
            None,
            "20",
        )],
    ));
    assert_eq!(tx1, "tx-1");
    assert_eq!(tx2, "tx-2");
    assert_eq!(
        ok(&call_status(&manager, &doc))["pending_transactions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Applying tx1 advances the document; tx1 is now already applied.
    let applied = call_apply(&manager, &doc, &tx1);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["previous_version"], 1);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["dirty"], true);
    assert!(root_text(&manager, &doc).contains("age >= 18"));

    let repeated = call_apply(&manager, &doc, &tx1);
    let details = fail(&repeated, "TRANSACTION_STALE");
    assert_eq!(details["transaction_id"], tx1);
    assert_eq!(details["base_version"], 1);
    assert_eq!(details["current_version"], 2);
    assert_eq!(details["reason"], "already_applied");
    assert_eq!(repeated.version, Some(2));
    assert_eq!(repeated.document_id.as_deref(), Some(doc.as_str()));

    let preview_applied = call_preview(&manager, &doc, &tx1);
    let preview_details = fail(&preview_applied, "TRANSACTION_STALE");
    assert_eq!(preview_details["reason"], "already_applied");
    assert_eq!(preview_details["current_version"], 2);
    assert_eq!(preview_applied.version, Some(2));

    // tx2 was prepared at version 1 and never applied; its content is unchanged
    // but the base version is stale.
    let preview_other = call_preview(&manager, &doc, &tx2);
    let other_details = fail(&preview_other, "TRANSACTION_STALE");
    assert_eq!(other_details["transaction_id"], tx2);
    assert_eq!(other_details["base_version"], 1);
    assert_eq!(other_details["current_version"], 2);
    assert_eq!(other_details["reason"], "version_changed");
    let apply_other = call_apply(&manager, &doc, &tx2);
    let apply_details = fail(&apply_other, "TRANSACTION_STALE");
    assert_eq!(apply_details["reason"], "version_changed");
    assert_eq!(apply_details["base_version"], 1);
    assert_eq!(apply_details["current_version"], 2);

    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(
        status_data["pending_transactions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        status_data["pending_transactions"][0]["transaction_id"],
        tx1
    );
    assert_eq!(status_data["pending_transactions"][0]["applied"], true);
    assert_eq!(status_data["pending_transactions"][0]["stale"], true);
    assert_eq!(
        status_data["pending_transactions"][0]["stale_reason"],
        "already_applied"
    );
    assert_eq!(
        status_data["pending_transactions"][1]["transaction_id"],
        tx2
    );
    assert_eq!(status_data["pending_transactions"][1]["applied"], false);
    assert_eq!(status_data["pending_transactions"][1]["stale"], true);
    assert_eq!(
        status_data["pending_transactions"][1]["stale_reason"],
        "version_changed"
    );

    // Preparing a new transaction prunes stale ones and continues the id sequence.
    let tx3_response = call_prepare(
        &manager,
        &doc,
        vec![replace_value(
            &["example.0001", "trigger"],
            "age",
            None,
            "21",
        )],
    );
    let tx3 = transaction_id(&tx3_response);
    assert_eq!(tx3, "tx-3");
    assert_eq!(ok(&tx3_response)["base_version"], 2);
    let pruned_status = call_status(&manager, &doc);
    let pending = ok(&pruned_status)["pending_transactions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["transaction_id"], tx3);
    assert_eq!(pending[0]["base_version"], 2);
    assert_eq!(pending[0]["stale"], false);
    assert_eq!(pending[0]["applied"], false);

    // Pruned transactions behave as missing.
    for response in [
        call_preview(&manager, &doc, &tx2),
        call_apply(&manager, &doc, &tx1),
    ] {
        let details = fail(&response, "TRANSACTION_NOT_FOUND");
        assert!(details["transaction_id"] == tx1 || details["transaction_id"] == tx2);
        assert_eq!(details["document_id"], doc);
        assert_eq!(details["version"], 2);
        assert!(
            details["path"]
                .as_str()
                .unwrap()
                .ends_with("example_event.txt")
        );
    }
    fail(
        &call_preview(&manager, &doc, "tx-999"),
        "TRANSACTION_NOT_FOUND",
    );
    fail(
        &call_apply(&manager, &doc, "tx-999"),
        "TRANSACTION_NOT_FOUND",
    );

    let tx3_applied = call_apply(&manager, &doc, &tx3);
    assert_eq!(ok(&tx3_applied)["applied_version"], 3);
    assert!(root_text(&manager, &doc).contains("age >= 21"));

    // Unknown documents fail with DOCUMENT_NOT_FOUND for every edit tool.
    fail(
        &call_prepare(
            &manager,
            "doc-404",
            vec![insert_field(&[], "x", "1", None, None, None)],
        ),
        "DOCUMENT_NOT_FOUND",
    );
    fail(
        &call_preview(&manager, "doc-404", "tx-1"),
        "DOCUMENT_NOT_FOUND",
    );
    fail(
        &call_apply(&manager, "doc-404", "tx-1"),
        "DOCUMENT_NOT_FOUND",
    );
}

// ----------------------------------------------------------------------
// Operation validation and duplicate occurrence edits
// ----------------------------------------------------------------------

#[test]
fn invalid_operations_report_operation_index_and_details() {
    let temp = TempDir::new("editor-validation");
    let path = copy_fixture(&temp, "duplicate_keys.txt", "duplicate_keys.txt");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // Empty operation list is rejected before touching a document.
    let empty = call_prepare(&manager, &doc, vec![]);
    fail(&empty, "INVALID_PARAMS");

    // Error in the second operation carries its index and name.
    let second_fails = call_prepare(
        &manager,
        &doc,
        vec![
            replace_value(&["block"], "item", None, "first_changed"),
            remove_field(&["block"], "ghost", None),
        ],
    );
    let details = fail(&second_fails, "FIELD_NOT_FOUND");
    assert_eq!(details["operation_index"], 1);
    assert_eq!(details["operation"], "remove_field");
    assert_eq!(details["key"], "ghost");
    assert_eq!(details["entry_id"], "root/block");
    assert_eq!(details["block_path"], serde_json::json!(["block"]));
    assert_eq!(details["occurrence"], 0);
    assert_eq!(details["available_occurrences"], 0);
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);

    // Unsupported operator.
    let bad_operator = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&[], "x", "1", Some("==="), None, None)],
    );
    let details = fail(&bad_operator, "INVALID_PARAMS");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "insert_field");

    // before_key and after_key are mutually exclusive.
    let both_anchors = call_prepare(
        &manager,
        &doc,
        vec![insert_field(
            &[],
            "x",
            "1",
            None,
            Some("color"),
            Some("block"),
        )],
    );
    let details = fail(&both_anchors, "INVALID_PARAMS");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "insert_field");

    // Missing anchor.
    let missing_anchor = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&[], "x", "1", None, Some("not_here"), None)],
    );
    let details = fail(&missing_anchor, "FIELD_NOT_FOUND");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["key"], "not_here");
    assert!(details["entry_id"] == "root");

    // Empty key, empty value, multiple values and invalid value syntax.
    let empty_key = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&[], "", "1", None, None, None)],
    );
    fail(&empty_key, "INVALID_PARAMS");
    let empty_value = call_prepare(
        &manager,
        &doc,
        vec![replace_value(&["block"], "item", None, "  ")],
    );
    fail(&empty_value, "INVALID_PARAMS");
    let multi_value = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&[], "x", "1 2", None, None, None)],
    );
    let details = fail(&multi_value, "INVALID_PARAMS");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "insert_field");
    let invalid_value = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&[], "x", "{ a = ", None, None, None)],
    );
    fail(&invalid_value, "INVALID_PARAMS");

    // Invalid block body.
    let invalid_body = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::InsertBlock {
            block_path: vec![],
            key: "broken".into(),
            body: "a = {".into(),
            operator: None,
            before_key: None,
            after_key: None,
        }],
    );
    let details = fail(&invalid_body, "INVALID_PARAMS");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "insert_block");

    // Anchor positions on inline items use spacing instead of newline layout.
    let both_anchors_block = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::InsertBlock {
            block_path: vec![],
            key: "x".into(),
            body: "a = 1".into(),
            operator: None,
            before_key: Some("color".into()),
            after_key: Some("block".into()),
        }],
    );
    fail(&both_anchors_block, "INVALID_PARAMS");

    // Block-only operations on scalar fields.
    let replace_scalar_block = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::ReplaceBlock {
            block_path: vec!["block".into()],
            key: "item".into(),
            occurrence: None,
            body: "x = 1".into(),
        }],
    );
    let details = fail(&replace_scalar_block, "INVALID_OPERATION");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "replace_block");
    assert_eq!(details["entry_id"], "root/block/item");
    assert_eq!(details["key"], "item");
    assert_eq!(details["value_kind"], "scalar");

    // Occurrence out of range.
    let bad_occurrence = call_prepare(
        &manager,
        &doc,
        vec![remove_field(&["block"], "item", Some(5))],
    );
    let details = fail(&bad_occurrence, "FIELD_NOT_FOUND");
    assert_eq!(details["key"], "item");
    assert_eq!(details["occurrence"], 5);
    assert_eq!(details["available_occurrences"], 2);

    // Unknown or scalar block paths.
    let missing_block = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&["ghost"], "x", "1", None, None, None)],
    );
    let details = fail(&missing_block, "PATH_NOT_FOUND");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "insert_field");
    assert_eq!(details["block_path"], serde_json::json!(["ghost"]));

    let scalar_block = call_prepare(
        &manager,
        &doc,
        vec![insert_field(&["color"], "x", "1", None, None, None)],
    );
    let details = fail(&scalar_block, "BLOCK_NOT_FOUND");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["block_path"], serde_json::json!(["color"]));

    // Move a field into itself or its descendant.
    let into_itself = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::MoveField {
            from_block_path: vec!["block".into()],
            key: "nested".into(),
            occurrence: None,
            to_block_path: vec!["block".into(), "nested".into()],
            before_key: None,
            after_key: None,
        }],
    );
    let details = fail(&into_itself, "INVALID_OPERATION");
    assert_eq!(details["operation_index"], 0);
    assert_eq!(details["operation"], "move_field");
    assert_eq!(details["entry_id"], "root/block/nested");

    // Moving relative to the field being moved is rejected.
    let self_anchor = call_prepare(
        &manager,
        &doc,
        vec![EditOperation::MoveField {
            from_block_path: vec![],
            key: "color".into(),
            occurrence: None,
            to_block_path: vec![],
            before_key: Some("color".into()),
            after_key: None,
        }],
    );
    let details = fail(&self_anchor, "INVALID_OPERATION");
    assert_eq!(details["entry_id"], "root/color");
    assert_eq!(details["anchor_key"], "color");
}

#[test]
fn duplicate_occurrences_and_edit_operation_json_round_trip() {
    let temp = TempDir::new("editor-occurrences");
    let path = copy_fixture(&temp, "duplicate_keys.txt", "duplicate_keys.txt");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // JSON schema uses `op` tags with snake_case names and defaults for block_path.
    let json = r#"{"op":"insert_field","key":"x","value":"1"}"#;
    let decoded: EditOperation = serde_json::from_str(json).unwrap();
    assert_eq!(decoded, insert_field(&[], "x", "1", None, None, None));
    let serialized = serde_json::to_value(&decoded).unwrap();
    assert_eq!(serialized["op"], "insert_field");
    assert_eq!(serialized["block_path"], serde_json::json!([]));
    assert!(serialized.get("operator").is_none() || serialized["operator"].is_null());
    let missing_key: Result<EditOperation, _> =
        serde_json::from_str(r#"{"op":"insert_field","value":"1"}"#);
    assert!(missing_key.is_err());
    let bad_tag: Result<EditOperation, _> =
        serde_json::from_str(r#"{"op":"no_such_operation","key":"x"}"#);
    assert!(bad_tag.is_err());

    // Edit second occurrences only, and keep the `?=` operator untouched.
    let operations = vec![
        replace_value(&[], "color", Some(1), "20"),
        replace_value(&["block"], "item", Some(1), "second_changed"),
        remove_field(&["block"], "item", Some(0)),
        EditOperation::ReplaceValue {
            block_path: vec!["block".into()],
            key: "other".into(),
            occurrence: None,
            value: "maybe".into(),
        },
    ];
    let prepared = call_prepare(&manager, &doc, operations);
    let prepared_data = ok(&prepared);
    assert_eq!(prepared_data["introduces_errors"], false);
    let tx = transaction_id(&prepared);
    let applied = call_apply(&manager, &doc, &tx);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["diagnostics_summary"]["errors"], 0);

    let source = root_text(&manager, &doc);
    assert!(source.contains("color = 1\ncolor = 20\n"));
    assert!(source.contains("\tother ?= maybe\n"));
    assert!(source.contains("\titem = second_changed\n"));
    assert!(!source.contains("item = first"));
    assert!(source.contains("\titem = inner\n"));
    // Block paths and operators survive untouched.
    assert!(source.contains(
        "block = {\n\titem = second_changed\n\tother ?= maybe\n\tnested = {\n\t\titem = inner\n\t}\n}\n"
    ));
    assert!(source.contains("code = { first = 1 second = 2 }\n"));
}

// ----------------------------------------------------------------------
// Read-only policy
// ----------------------------------------------------------------------

#[test]
fn read_only_roots_and_requested_read_only_documents_refuse_edits_and_saves() {
    let temp = TempDir::new("editor-readonly");
    let path = copy_fixture(&temp, "events/example_event.txt", "example_event.txt");
    let original = temp.read_bytes("example_event.txt");

    // Read-only allowed root.
    let ro_manager = manager_for(temp.path(), false);
    let open = call_open(&ro_manager, &path);
    let open_data = ok(&open);
    let ro_doc = open_data["document_id"].as_str().unwrap().to_string();
    assert_eq!(open_data["read_only"], true);
    assert_eq!(open_data["writable"], false);
    let status = call_status(&ro_manager, &ro_doc);
    assert_eq!(ok(&status)["read_only"], true);
    assert_eq!(ok(&status)["writable"], false);

    let prepare = call_prepare(
        &ro_manager,
        &ro_doc,
        vec![insert_field(&[], "x", "1", None, None, None)],
    );
    let details = fail(&prepare, "READ_ONLY_PATH");
    assert_eq!(details["read_only"], true);
    assert_eq!(details["writable"], false);
    assert_eq!(details["document_id"], ro_doc);
    assert_eq!(details["version"], 1);
    assert!(
        details["path"]
            .as_str()
            .unwrap()
            .ends_with("example_event.txt")
    );
    assert!(prepare.message.contains("read-only"));

    let save = call_save(&ro_manager, &ro_doc);
    let save_details = fail(&save, "READ_ONLY_PATH");
    assert_eq!(save_details["read_only"], true);
    assert_eq!(save_details["writable"], false);
    assert_eq!(save_details["document_id"], ro_doc);
    assert_eq!(save_details["version"], 1);

    // Apply and save both check read-only before transaction lookup.
    let apply = call_apply(&ro_manager, &ro_doc, "tx-missing");
    let apply_details = fail(&apply, "READ_ONLY_PATH");
    assert_eq!(apply_details["read_only"], true);
    assert_eq!(apply_details["writable"], false);

    // Preview is a read-only operation, so on a read-only document it can run
    // and reports the missing transaction instead of READ_ONLY_PATH.
    let preview = call_preview(&ro_manager, &ro_doc, "tx-missing");
    fail(&preview, "TRANSACTION_NOT_FOUND");
    assert_eq!(ok(&call_status(&ro_manager, &ro_doc))["version"], 1);
    assert_eq!(temp.read_bytes("example_event.txt"), original);

    // Writable root, but the caller requested read_only=true for this document.
    let rw_manager = manager_for(temp.path(), true);
    let open_requested_ro = call_open_ro(&rw_manager, &path, true);
    let requested_data = ok(&open_requested_ro);
    let requested_doc = requested_data["document_id"].as_str().unwrap().to_string();
    assert_eq!(requested_data["read_only"], true);
    assert_eq!(requested_data["writable"], true);
    assert_eq!(requested_data["already_open"], false);
    assert_eq!(requested_data["version"], 1);

    let prepare_requested = call_prepare(
        &rw_manager,
        &requested_doc,
        vec![insert_field(&[], "x", "1", None, None, None)],
    );
    let details = fail(&prepare_requested, "READ_ONLY_PATH");
    assert_eq!(details["read_only"], true);
    assert_eq!(details["writable"], true);
    assert_eq!(details["document_id"], requested_doc);
    assert!(prepare_requested.message.contains("opened read-only"));
    let save_requested = call_save(&rw_manager, &requested_doc);
    let details = fail(&save_requested, "READ_ONLY_PATH");
    assert_eq!(details["read_only"], true);
    assert_eq!(details["writable"], true);
    assert_eq!(
        ok(&call_status(&rw_manager, &requested_doc))["dirty"],
        false
    );
    assert_eq!(temp.read_bytes("example_event.txt"), original);
}

#[test]
fn read_only_requested_document_keeps_working_for_reads() {
    let temp = TempDir::new("editor-readonly-read");
    let path = copy_fixture(&temp, "events/example_event.txt", "example_event.txt");
    let manager = manager_for(temp.path(), true);
    let response = call_open_ro(&manager, &path, true);
    let data = ok(&response);
    let doc = data["document_id"].as_str().unwrap().to_string();
    assert_eq!(data["read_only"], true);
    assert_eq!(data["writable"], true);
    assert_eq!(data["already_open"], false);

    // Inspection and validation still work on read-only documents.
    let fields = call_list_fields(&manager, &doc, &["example.0001", "trigger"]);
    assert_eq!(ok(&fields)["field_count"], 3);
    let root_source = root_text(&manager, &doc);
    assert!(root_source.contains("age >= 16"));
    let value = call_inspect_entry(&manager, &doc, "root/example.0001/trigger/age");
    assert_eq!(ok(&value)["item"]["value"], "16");
    assert_eq!(ok(&value)["item"]["operator"], ">=");
}
