//! Cache, lifecycle, path-policy and capacity tests for the document manager.

mod common;

use ck3_jomini_mcp::config::{AllowedDirConfig, Config};
use ck3_jomini_mcp::document::manager::DocumentManager;
use ck3_jomini_mcp::editor::operations::EditOperation;
use ck3_jomini_mcp::inspector::GetSourceRangeArgs;
use ck3_jomini_mcp::mcp::tools::get_source_range;
use common::*;
use std::thread::sleep;
use std::time::Duration;

fn root_text(manager: &DocumentManager, document_id: &str) -> String {
    let response = get_source_range(
        manager,
        &GetSourceRangeArgs {
            document_id: document_id.to_string(),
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

fn replace_value(block_path: &[&str], key: &str, value: &str) -> EditOperation {
    EditOperation::ReplaceValue {
        block_path: block_path.iter().map(|s| s.to_string()).collect(),
        key: key.to_string(),
        occurrence: None,
        value: value.to_string(),
    }
}

fn apply_replace(
    manager: &DocumentManager,
    document_id: &str,
    block_path: &[&str],
    key: &str,
    value: &str,
) -> u64 {
    let prepared = call_prepare(
        manager,
        document_id,
        vec![replace_value(block_path, key, value)],
    );
    let tx = ok(&prepared)["transaction_id"]
        .as_str()
        .expect("transaction_id")
        .to_string();
    let applied = call_apply(manager, document_id, &tx);
    ok(&applied)["applied_version"]
        .as_u64()
        .expect("applied_version")
}

fn limits_manager(
    temp: &TempDir,
    max_open_documents: usize,
    max_total_cache_bytes: u64,
    idle_expiration_secs: u64,
    max_file_size_bytes: u64,
) -> DocumentManager {
    manager_with(Config {
        allowed_dirs: vec![AllowedDirConfig {
            path: temp.path().to_path_buf(),
            writable: true,
            read_only: None,
            label: Some("test".to_string()),
        }],
        max_open_documents,
        max_total_cache_bytes,
        idle_expiration_secs,
        max_file_size_bytes,
        ..Config::default()
    })
}

fn sleep_ms(ms: u64) {
    sleep(Duration::from_millis(ms));
}

/// Open one file in a throwaway manager and return the single-document
/// cache memory estimate (optionally after applying a root-level replace).
fn estimate_bytes(temp: &TempDir, rel: &str, edit: Option<(&str, &str)>) -> u64 {
    let path = temp.join(rel).to_string_lossy().into_owned();
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);
    if let Some((key, value)) = edit {
        apply_replace(&manager, &doc, &[], key, value);
    }
    let status = call_status(&manager, &doc);
    ok(&status)["cache"]["estimated_memory_bytes"]
        .as_u64()
        .expect("estimated_memory_bytes")
}

// ----------------------------------------------------------------------
// Open reuse and close semantics
// ----------------------------------------------------------------------

#[test]
fn open_reuses_existing_session_and_sequence_continues_after_close() {
    let temp = TempDir::new("cache-open-reuse");
    let path = copy_fixture(
        &temp,
        "events/example_event.txt",
        "events/example_event.txt",
    );
    let original = temp.read_bytes("events/example_event.txt");
    let manager = manager_for(temp.path(), true);

    let first = call_open(&manager, &path);
    let first_data = ok(&first);
    assert_eq!(first_data["document_id"], "doc-1");
    assert_eq!(first_data["version"], 1);
    assert_eq!(first_data["already_open"], false);
    assert_eq!(first_data["valid"], true);
    assert_eq!(first_data["read_only"], false);
    assert_eq!(first_data["writable"], true);
    assert_eq!(first_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(first_data["diagnostics"], serde_json::json!([]));
    assert_eq!(first.version, Some(1));
    assert_eq!(first.document_id.as_deref(), Some("doc-1"));
    let root = std::path::PathBuf::from(first_data["root"].as_str().unwrap());
    assert!(root.is_absolute());
    assert!(std::path::PathBuf::from(first_data["path"].as_str().unwrap()).starts_with(&root));
    assert_eq!(
        ok(&call_status(&manager, "doc-1"))["cache"]["open_documents"],
        1
    );

    // Apply an in-memory edit.
    let version = apply_replace(&manager, "doc-1", &["example.0001", "trigger"], "age", "18");
    assert_eq!(version, 2);
    let status = call_status(&manager, "doc-1");
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], true);
    assert_eq!(status_data["applied_edits"], 1);
    assert_eq!(
        status_data["pending_transactions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(status_data["pending_transactions"][0]["applied"], true);

    // Opening the same file through a non-normalized alias returns the same
    // session without resetting version, edits, or dirty state.
    let alias = temp
        .path()
        .join("events")
        .join("..")
        .join("events")
        .join("example_event.txt")
        .to_string_lossy()
        .into_owned();
    let reopened = call_open(&manager, &alias);
    let reopened_data = ok(&reopened);
    assert_eq!(reopened_data["document_id"], "doc-1");
    assert_eq!(reopened_data["version"], 2);
    assert_eq!(reopened_data["already_open"], true);
    assert_eq!(reopened_data["valid"], true);
    assert_eq!(reopened.version, Some(2));
    assert_eq!(reopened_data["path"], first_data["path"]);
    let after_reopen = call_status(&manager, "doc-1");
    let after_reopen_data = ok(&after_reopen);
    assert_eq!(after_reopen_data["version"], 2);
    assert_eq!(after_reopen_data["dirty"], true);
    assert_eq!(after_reopen_data["applied_edits"], 1);
    assert_eq!(
        after_reopen_data["pending_transactions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(root_text(&manager, "doc-1").contains("age >= 18"));
    assert_eq!(manager.open_document_ids(), vec!["doc-1".to_string()]);

    // Closing a dirty document without explicit authorization is refused.
    let refused = call_close(&manager, "doc-1", false);
    let details = fail(&refused, "DOCUMENT_DIRTY");
    assert_eq!(details["dirty"], true);
    assert!(
        details["hint"]
            .as_str()
            .unwrap()
            .contains("discard_unsaved=true")
    );
    assert_eq!(refused.document_id.as_deref(), Some("doc-1"));
    assert_eq!(refused.version, Some(2));
    assert!(manager.is_open("doc-1"));
    assert_eq!(ok(&call_status(&manager, "doc-1"))["dirty"], true);

    // Explicit discard closes the document and drops the dirty state.
    let closed = call_close(&manager, "doc-1", true);
    let closed_data = ok(&closed);
    assert_eq!(closed_data["document_id"], "doc-1");
    assert_eq!(closed_data["version"], 2);
    assert_eq!(closed_data["was_dirty"], true);
    assert_eq!(closed_data["discarded_unsaved_changes"], true);
    assert_eq!(closed.version, Some(2));
    assert!(!manager.is_open("doc-1"));
    assert!(manager.open_document_ids().is_empty());
    assert_eq!(manager.cache_stats().open_documents, 0);
    assert_eq!(temp.read_bytes("events/example_event.txt"), original);

    let gone = call_status(&manager, "doc-1");
    let gone_details = fail(&gone, "DOCUMENT_NOT_FOUND");
    assert_eq!(gone_details["document_id"], "doc-1");
    assert_eq!(gone.document_id.as_deref(), Some("doc-1"));
    assert_eq!(gone.version, None);

    // Reopening a closed path creates a new clean session at version 1.
    let fresh = call_open(&manager, &path);
    let fresh_data = ok(&fresh);
    assert_eq!(fresh_data["document_id"], "doc-2");
    assert_eq!(fresh_data["version"], 1);
    assert_eq!(fresh_data["already_open"], false);
    assert_eq!(fresh_data["valid"], true);
    assert_eq!(fresh.version, Some(1));
    assert_eq!(fresh.document_id.as_deref(), Some("doc-2"));
    let fresh_status = call_status(&manager, "doc-2");
    let fresh_status_data = ok(&fresh_status);
    assert_eq!(fresh_status_data["version"], 1);
    assert_eq!(fresh_status_data["dirty"], false);
    assert_eq!(fresh_status_data["applied_edits"], 0);
    assert_eq!(
        fresh_status_data["pending_transactions"],
        serde_json::json!([])
    );
    assert_eq!(
        root_text(&manager, "doc-2"),
        temp.read("events/example_event.txt")
    );

    let clean_close = call_close(&manager, "doc-2", false);
    let clean_data = ok(&clean_close);
    assert_eq!(clean_data["was_dirty"], false);
    assert_eq!(clean_data["discarded_unsaved_changes"], false);
    assert!(!manager.is_open("doc-2"));

    fail(
        &call_close(&manager, "doc-404", false),
        "DOCUMENT_NOT_FOUND",
    );
    fail(&call_close(&manager, "doc-404", true), "DOCUMENT_NOT_FOUND");
}

// ----------------------------------------------------------------------
// Reload and discard changes
// ----------------------------------------------------------------------

#[test]
fn reload_and_discard_require_confirmation_and_increment_version() {
    let temp = TempDir::new("cache-reload-discard");
    let path = temp.write("reload.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);
    assert_eq!(doc, "doc-1");

    // Discard always requires explicit confirmation, even on a clean document.
    let unconfirmed_clean = call_discard(&manager, &doc, false);
    let details = fail(&unconfirmed_clean, "CONFIRMATION_REQUIRED");
    assert_eq!(details["requires_confirmation"], true);
    assert_eq!(details["dirty"], false);
    assert!(details["hint"].as_str().unwrap().contains("confirm=true"));
    assert_eq!(unconfirmed_clean.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(unconfirmed_clean.version, Some(1));
    assert!(
        unconfirmed_clean
            .path
            .as_deref()
            .unwrap()
            .ends_with("reload.txt")
    );

    let clean_discard = call_discard(&manager, &doc, true);
    let details = fail(&clean_discard, "DOCUMENT_NOT_DIRTY");
    assert_eq!(details["dirty"], false);
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);
    assert_eq!(clean_discard.version, Some(1));
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 1);

    // Make an edit and prepare a pending transaction against version 2.
    assert_eq!(apply_replace(&manager, &doc, &[], "a", "2"), 2);
    let prepared = call_prepare(&manager, &doc, vec![replace_value(&[], "a", "3")]);
    let prepared_data = ok(&prepared);
    let tx2 = prepared_data["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(prepared_data["base_version"], 2);
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    assert_eq!(temp.read("reload.txt"), "a = 1\n");

    // Reload of a dirty document needs discard_unsaved=true.
    let reload_refused = call_reload(&manager, &doc, false);
    let details = fail(&reload_refused, "DOCUMENT_DIRTY");
    assert_eq!(details["dirty"], true);
    assert!(
        details["hint"]
            .as_str()
            .unwrap()
            .contains("discard_unsaved=true")
    );
    assert_eq!(reload_refused.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(reload_refused.version, Some(2));
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 2);
    assert_eq!(ok(&call_status(&manager, &doc))["dirty"], true);

    // Discard needs confirmation when dirty too.
    let discard_refused = call_discard(&manager, &doc, false);
    let details = fail(&discard_refused, "CONFIRMATION_REQUIRED");
    assert_eq!(details["requires_confirmation"], true);
    assert_eq!(details["dirty"], true);
    assert_eq!(discard_refused.version, Some(2));
    assert_eq!(root_text(&manager, &doc), "a = 2\n");

    // Confirmed discard reverts to the last synced source and bumps version.
    let discarded = call_discard(&manager, &doc, true);
    let discarded_data = ok(&discarded);
    assert_eq!(discarded_data["document_id"], doc);
    assert_eq!(discarded_data["previous_version"], 2);
    assert_eq!(discarded_data["version"], 3);
    assert_eq!(discarded_data["discarded_unsaved_changes"], true);
    assert_eq!(discarded_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(discarded.version, Some(3));
    assert_eq!(root_text(&manager, &doc), "a = 1\n");
    assert_eq!(temp.read("reload.txt"), "a = 1\n");
    let status_after_discard = call_status(&manager, &doc);
    let status_data = ok(&status_after_discard);
    assert_eq!(status_data["version"], 3);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["current_hash"], status_data["last_synced_hash"]);
    assert!(status_data.get("last_modified_at").is_none());
    // The pending transaction was prepared at version 2 and is now stale.
    let pending = status_data["pending_transactions"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["transaction_id"], tx2);
    assert_eq!(pending[0]["base_version"], 2);
    assert_eq!(pending[0]["current_version"], 3);
    assert_eq!(pending[0]["stale"], true);
    assert_eq!(pending[0]["stale_reason"], "version_changed");
    fail(&call_apply(&manager, &doc, &tx2), "TRANSACTION_STALE");

    // Discarding a clean document is rejected with DOCUMENT_NOT_DIRTY.
    let clean_again = call_discard(&manager, &doc, true);
    let details = fail(&clean_again, "DOCUMENT_NOT_DIRTY");
    assert_eq!(details["dirty"], false);
    assert_eq!(details["version"], 3);
    assert_eq!(clean_again.version, Some(3));

    // External disk edit followed by reload of a clean document.
    let old_hash = status_data["current_hash"].as_str().unwrap().to_string();
    temp.write("reload.txt", "a = 7\nextra = yes\n");
    let reloaded = call_reload(&manager, &doc, false);
    let reloaded_data = ok(&reloaded);
    assert_eq!(reloaded_data["document_id"], doc);
    assert_eq!(reloaded_data["previous_version"], 3);
    assert_eq!(reloaded_data["version"], 4);
    assert_eq!(reloaded_data["discarded_unsaved_changes"], false);
    assert_eq!(reloaded_data["size_bytes"], 18);
    assert_eq!(reloaded_data["line_count"], 2);
    assert_eq!(reloaded_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(reloaded_data["diagnostics"], serde_json::json!([]));
    assert_eq!(reloaded_data["content_hash"].as_str().unwrap().len(), 64);
    assert_ne!(reloaded_data["content_hash"], old_hash);
    assert_eq!(reloaded.version, Some(4));
    assert_eq!(root_text(&manager, &doc), "a = 7\nextra = yes\n");
    assert_eq!(temp.read("reload.txt"), "a = 7\nextra = yes\n");
    let final_status = call_status(&manager, &doc);
    let final_data = ok(&final_status);
    assert_eq!(final_data["version"], 4);
    assert_eq!(final_data["dirty"], false);
    assert_eq!(final_data["current_hash"], reloaded_data["content_hash"]);
    assert_eq!(final_data["current_hash"], final_data["last_synced_hash"]);

    // Unknown document.
    fail(
        &call_reload(&manager, "doc-404", false),
        "DOCUMENT_NOT_FOUND",
    );
    fail(
        &call_discard(&manager, "doc-404", true),
        "DOCUMENT_NOT_FOUND",
    );
}

// ----------------------------------------------------------------------
// Path policy and configuration validation
// ----------------------------------------------------------------------

#[test]
fn path_policy_allows_only_existing_files_under_configured_roots() {
    let temp = TempDir::new("cache-paths");
    std::fs::create_dir_all(temp.join("allowed")).unwrap();
    let inside = temp.write("allowed/inside.txt", "a = 1\n");
    let outside = temp.write("outside.txt", "b = 2\n");
    let manager = manager_with(Config::for_root(temp.join("allowed"), true));

    // Canonicalization allows `..` segments that resolve back inside a root.
    let aliased_inside = temp
        .path()
        .join("allowed")
        .join("..")
        .join("allowed")
        .join("inside.txt");
    let opened = call_open(&manager, &aliased_inside.to_string_lossy());
    let open_data = ok(&opened);
    assert_eq!(open_data["document_id"], "doc-1");
    assert_eq!(open_data["already_open"], false);
    assert_eq!(open_data["read_only"], false);
    assert_eq!(open_data["writable"], true);
    assert!(open_data["path"].as_str().unwrap().ends_with("inside.txt"));
    assert!(open_data["root"].as_str().unwrap().ends_with("allowed"));

    // A traversal that escapes the root is rejected after canonicalization.
    let escape = temp.path().join("allowed").join("..").join("outside.txt");
    let escaped = call_open(&manager, &escape.to_string_lossy());
    let details = fail(&escaped, "PATH_NOT_ALLOWED");
    assert!(details["path"].as_str().unwrap().ends_with("outside.txt"));
    let roots = details["allowed_roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert!(roots[0].as_str().unwrap().ends_with("allowed"));
    assert_eq!(escaped.document_id, None);
    assert_eq!(escaped.version, None);
    assert_eq!(escaped.data, None);

    // A direct absolute path outside all roots is rejected too.
    let direct_outside = call_open(&manager, &outside);
    let details = fail(&direct_outside, "PATH_NOT_ALLOWED");
    assert!(details["path"].as_str().unwrap().ends_with("outside.txt"));

    // Missing files use FILE_NOT_FOUND, not PATH_NOT_ALLOWED.
    let missing_path = temp.path().join("allowed").join("missing.txt");
    let missing = call_open(&manager, &missing_path.to_string_lossy());
    let details = fail(&missing, "FILE_NOT_FOUND");
    assert!(details["path"].as_str().unwrap().ends_with("missing.txt"));
    assert!(missing.path.as_deref().unwrap().ends_with("missing.txt"));

    // Directories and empty paths are invalid parameters.
    let directory_path = temp.path().join("allowed");
    let directory = call_open(&manager, &directory_path.to_string_lossy());
    let details = fail(&directory, "INVALID_PARAMS");
    assert!(details.is_null());
    assert!(directory.message.contains("not a regular file"));
    for empty in ["", "   "] {
        let response = call_open(&manager, empty);
        let details = fail(&response, "INVALID_PARAMS");
        assert!(details.is_null());
        assert!(response.message.contains("path must not be empty"));
    }
    assert_eq!(manager.open_document_ids(), vec!["doc-1".to_string()]);

    // Same file via alias reuses the open session.
    let reopened = call_open(&manager, &inside);
    let reopened_data = ok(&reopened);
    assert_eq!(reopened_data["document_id"], "doc-1");
    assert_eq!(reopened_data["already_open"], true);
    assert_eq!(reopened_data["version"], 1);
    assert!(call_close(&manager, "doc-1", false).success);
}

#[test]
fn manager_configuration_requires_existing_directories_and_parses_defaults() {
    assert!(DocumentManager::new(Config::default()).is_err());

    let temp = TempDir::new("cache-config");
    let missing = temp.path().join("missing-root");
    let missing_config = Config {
        allowed_dirs: vec![AllowedDirConfig {
            path: missing,
            writable: true,
            read_only: None,
            label: None,
        }],
        ..Config::default()
    };
    let message = match DocumentManager::new(missing_config) {
        Err(message) => message,
        Ok(_) => panic!("missing allowed root must fail"),
    };
    assert!(message.contains("cannot be resolved"), "{message}");

    let file_path = temp.write("not-a-dir.txt", "a = 1\n");
    let file_config = Config {
        allowed_dirs: vec![AllowedDirConfig {
            path: file_path.into(),
            writable: true,
            read_only: None,
            label: None,
        }],
        ..Config::default()
    };
    let message = match DocumentManager::new(file_config) {
        Err(message) => message,
        Ok(_) => panic!("non-directory allowed root must fail"),
    };
    assert!(message.contains("not a directory"), "{message}");

    // Allowed-dir JSON defaults: writable defaults to true, label optional.
    let minimal: Config = serde_json::from_str(r#"{"allowed_dirs":[{"path":"mods"}]}"#).unwrap();
    assert_eq!(minimal.allowed_dirs.len(), 1);
    assert_eq!(minimal.allowed_dirs[0].path.to_string_lossy(), "mods");
    assert!(minimal.allowed_dirs[0].writable);
    assert_eq!(minimal.allowed_dirs[0].label, None);
    assert_eq!(minimal.max_open_documents, 32);
    assert_eq!(minimal.max_total_cache_bytes, 128 * 1024 * 1024);
    assert_eq!(minimal.idle_expiration_secs, 30 * 60);
    assert_eq!(minimal.max_file_size_bytes, 32 * 1024 * 1024);
    assert_eq!(minimal.max_result_limit, 5000);
    assert_eq!(minimal.default_extensions, vec!["txt".to_string()]);

    let explicit: Config = serde_json::from_str(
        r#"{
            "allowed_dirs": [
                {"path": "vanilla", "writable": false, "label": "vanilla"},
                {"path": "mod", "writable": true}
            ],
            "max_open_documents": 4,
            "max_total_cache_bytes": 4096,
            "idle_expiration_secs": 7,
            "max_file_size_bytes": 2048,
            "max_result_limit": 25,
            "default_extensions": ["txt", "gui"]
        }"#,
    )
    .unwrap();
    assert_eq!(explicit.allowed_dirs.len(), 2);
    assert!(!explicit.allowed_dirs[0].writable);
    assert_eq!(explicit.allowed_dirs[0].label.as_deref(), Some("vanilla"));
    assert!(explicit.allowed_dirs[1].writable);
    assert_eq!(explicit.max_open_documents, 4);
    assert_eq!(explicit.max_total_cache_bytes, 4096);
    assert_eq!(explicit.idle_expiration_secs, 7);
    assert_eq!(explicit.max_file_size_bytes, 2048);
    assert_eq!(explicit.max_result_limit, 25);
    assert_eq!(explicit.default_extensions, vec!["txt", "gui"]);
}

#[test]
fn file_size_limit_is_enforced_before_parsing_and_on_reload() {
    let temp = TempDir::new("cache-file-size");
    let big_path = temp.write("big.txt", &"x".repeat(100));
    let small_path = temp.write("small.txt", "a = 1\n");
    let manager = limits_manager(&temp, 8, 32 * 1024 * 1024, 1800, 32);

    let too_large = call_open(&manager, &big_path);
    let details = fail(&too_large, "FILE_TOO_LARGE");
    assert_eq!(details["size"], 100);
    assert_eq!(details["limit"], 32);
    assert!(details["path"].as_str().unwrap().ends_with("big.txt"));
    assert_eq!(too_large.data, None);
    assert_eq!(too_large.version, None);
    assert_eq!(manager.cache_stats().open_documents, 0);

    // A file at or below the limit opens normally.
    let doc = open_ok(&manager, &small_path);
    assert_eq!(doc, "doc-1");
    assert_eq!(ok(&call_status(&manager, &doc))["size_bytes"], 6);
    assert_eq!(
        ok(&call_status(&manager, &doc))["cache"]["max_file_size_bytes"],
        32
    );

    // Reloading after the file grows beyond the limit fails without mutation.
    temp.write("small.txt", &"y".repeat(100));
    let reload = call_reload(&manager, &doc, false);
    let details = fail(&reload, "FILE_TOO_LARGE");
    assert_eq!(details["size"], 100);
    assert_eq!(details["limit"], 32);
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);
    assert!(reload.path.as_deref().unwrap().ends_with("small.txt"));
    assert_eq!(reload.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(reload.version, Some(1));
    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 1);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["size_bytes"], 6);
    assert_eq!(root_text(&manager, &doc), "a = 1\n");
    assert_eq!(temp.read("small.txt").len(), 100);
}

#[test]
fn read_only_root_and_requested_read_only_are_reported() {
    let temp = TempDir::new("cache-readonly");
    let path = copy_fixture(
        &temp,
        "events/example_event.txt",
        "events/example_event.txt",
    );

    let ro_manager = manager_for(temp.path(), false);
    let ro_open = call_open(&ro_manager, &path);
    let ro_data = ok(&ro_open);
    assert_eq!(ro_data["document_id"], "doc-1");
    assert_eq!(ro_data["version"], 1);
    assert_eq!(ro_data["read_only"], true);
    assert_eq!(ro_data["writable"], false);
    assert_eq!(ro_data["already_open"], false);
    let ro_status = call_status(&ro_manager, "doc-1");
    assert_eq!(ok(&ro_status)["read_only"], true);
    assert_eq!(ok(&ro_status)["writable"], false);
    assert!(call_close(&ro_manager, "doc-1", false).success);

    let rw_manager = manager_for(temp.path(), true);
    let requested = call_open_ro(&rw_manager, &path, true);
    let requested_data = ok(&requested);
    assert_eq!(requested_data["document_id"], "doc-1");
    assert_eq!(requested_data["read_only"], true);
    assert_eq!(requested_data["writable"], true);
    let requested_status_response = call_status(&rw_manager, "doc-1");
    let requested_status = ok(&requested_status_response);
    assert_eq!(requested_status["read_only"], true);
    assert_eq!(requested_status["writable"], true);
    assert!(call_close(&rw_manager, "doc-1", false).success);

    // Without the request flag the same writable root opens read/write.
    let normal = call_open(&rw_manager, &path);
    let normal_data = ok(&normal);
    assert_eq!(normal_data["document_id"], "doc-2");
    assert_eq!(normal_data["read_only"], false);
    assert_eq!(normal_data["writable"], true);
    assert_eq!(normal_data["already_open"], false);
    assert!(call_close(&rw_manager, "doc-2", false).success);
}

// ----------------------------------------------------------------------
// LRU eviction and cache statistics
// ----------------------------------------------------------------------

#[test]
fn lru_evicts_clean_documents_and_cache_stats_match_configuration() {
    let temp = TempDir::new("cache-lru");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 2\n");
    let path_c = temp.write("c.txt", "c = 3\n");
    let manager = manager_with(Config {
        allowed_dirs: vec![AllowedDirConfig {
            path: temp.path().to_path_buf(),
            writable: true,
            read_only: None,
            label: None,
        }],
        max_open_documents: 2,
        ..Config::default()
    });

    let doc_a = open_ok(&manager, &path_a);
    assert_eq!(doc_a, "doc-1");
    sleep_ms(5);
    let doc_b = open_ok(&manager, &path_b);
    assert_eq!(doc_b, "doc-2");

    // Reading a touches it, so b becomes least-recently-used.
    sleep_ms(5);
    let status_a = call_status(&manager, &doc_a);
    let data_a = ok(&status_a);
    assert_eq!(data_a["cache"]["open_documents"], 2);
    assert_eq!(data_a["cache"]["max_open_documents"], 2);
    assert_eq!(
        data_a["cache"]["max_total_cache_bytes"],
        128u64 * 1024 * 1024
    );
    assert_eq!(data_a["cache"]["idle_expiration_secs"], 1800);
    assert_eq!(data_a["cache"]["max_file_size_bytes"], 32u64 * 1024 * 1024);
    assert_eq!(data_a["cache"]["max_result_limit"], 5000);
    let total_two = data_a["cache"]["estimated_memory_bytes"]
        .as_u64()
        .expect("estimated bytes");
    assert!(total_two > 0);
    assert!(manager.is_open(&doc_a));
    assert!(manager.is_open(&doc_b));

    // Opening c at capacity evicts b, the least recently used clean document.
    sleep_ms(5);
    let doc_c = open_ok(&manager, &path_c);
    assert_eq!(doc_c, "doc-3");
    assert!(manager.is_open(&doc_a));
    assert!(!manager.is_open(&doc_b));
    assert!(manager.is_open(&doc_c));
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-1".to_string(), "doc-3".to_string()]
    );
    let evicted = call_status(&manager, &doc_b);
    let details = fail(&evicted, "DOCUMENT_NOT_FOUND");
    assert_eq!(details["document_id"], doc_b);
    assert_eq!(evicted.document_id.as_deref(), Some(doc_b.as_str()));
    let status_c = call_status(&manager, &doc_c);
    let data_c = ok(&status_c);
    assert_eq!(data_c["cache"]["open_documents"], 2);
    assert_eq!(
        data_c["cache"]["estimated_memory_bytes"],
        manager.cache_stats().estimated_memory_bytes
    );
    let stats = manager.cache_stats();
    assert_eq!(stats.open_documents, 2);
    assert_eq!(stats.max_open_documents, 2);
    assert_eq!(stats.max_total_cache_bytes, 128 * 1024 * 1024);
    assert_eq!(stats.idle_expiration_secs, 1800);
    assert_eq!(stats.max_file_size_bytes, 32 * 1024 * 1024);
    assert_eq!(stats.max_result_limit, 5000);
    assert_eq!(
        stats.estimated_memory_bytes,
        data_c["cache"]["estimated_memory_bytes"]
    );

    // Reopening the evicted file assigns a new id and evicts a (oldest).
    sleep_ms(5);
    let reopened = call_open(&manager, &path_b);
    let reopened_data = ok(&reopened);
    assert_eq!(reopened_data["document_id"], "doc-4");
    assert_eq!(reopened_data["already_open"], false);
    assert_eq!(reopened_data["version"], 1);
    // Opening c (already open) reuses it; the eviction happened before that.
    assert!(!manager.is_open(&doc_a));
    assert!(manager.is_open(&doc_c));
    assert!(manager.is_open("doc-4"));
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-3".to_string(), "doc-4".to_string()]
    );
    let again_c = call_open(&manager, &path_c);
    let again_c_data = ok(&again_c);
    assert_eq!(again_c_data["document_id"], "doc-3");
    assert_eq!(again_c_data["already_open"], true);
    assert_eq!(again_c_data["version"], 1);
    assert_eq!(manager.cache_stats().open_documents, 2);
}

// ----------------------------------------------------------------------
// Dirty documents never evicted silently
// ----------------------------------------------------------------------

#[test]
fn dirty_document_blocks_capacity_and_is_never_evicted() {
    let temp = TempDir::new("cache-dirty-block");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 2\n");
    let manager = limits_manager(&temp, 1, 128 * 1024 * 1024, 1800, 32 * 1024 * 1024);

    let doc_a = open_ok(&manager, &path_a);
    assert_eq!(doc_a, "doc-1");
    assert_eq!(apply_replace(&manager, &doc_a, &[], "a", "2"), 2);
    let dirty_status = call_status(&manager, &doc_a);
    let dirty_data = ok(&dirty_status);
    assert_eq!(dirty_data["dirty"], true);
    let estimated_dirty = dirty_data["cache"]["estimated_memory_bytes"]
        .as_u64()
        .unwrap();
    assert_eq!(temp.read("a.txt"), "a = 1\n");

    // A clean eviction candidate is required; the only candidate is dirty.
    let blocked = call_open(&manager, &path_b);
    let details = fail(&blocked, "CACHE_CAPACITY_EXCEEDED");
    assert_eq!(details["reason"], "max_open_documents");
    assert!(
        details["requested_path"]
            .as_str()
            .unwrap()
            .ends_with("b.txt")
    );
    assert!(details["requested_bytes"].as_u64().unwrap() > 0);
    assert_eq!(details["current_estimated_bytes"], estimated_dirty);
    assert_eq!(details["max_total_cache_bytes"], 128u64 * 1024 * 1024);
    assert_eq!(details["max_open_documents"], 1);
    assert_eq!(details["open_documents"], 1);
    assert!(
        details["hint"]
            .as_str()
            .unwrap()
            .contains("save and close dirty")
    );
    let blocking = details["blocking_documents"].as_array().unwrap();
    assert_eq!(blocking.len(), 1);
    assert_eq!(blocking[0]["document_id"], doc_a);
    assert!(blocking[0]["path"].as_str().unwrap().ends_with("a.txt"));
    assert_eq!(blocking[0]["version"], 2);
    assert_eq!(blocking[0]["dirty"], true);
    assert_eq!(blocking[0]["reason"], "dirty");
    assert_eq!(blocking[0]["estimated_bytes"], estimated_dirty);
    assert_eq!(blocked.data, None);

    // Everything is intact after the rejected open.
    assert!(manager.is_open(&doc_a));
    assert!(!manager.is_open("doc-2"));
    assert_eq!(ok(&call_status(&manager, &doc_a))["dirty"], true);
    assert_eq!(ok(&call_status(&manager, &doc_a))["version"], 2);
    assert_eq!(root_text(&manager, &doc_a), "a = 2\n");
    assert_eq!(temp.read("a.txt"), "a = 1\n");

    // After an explicit save the document becomes clean and evictable.
    let saved = call_save(&manager, &doc_a);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert_eq!(saved_data["version"], 2);
    assert_eq!(saved_data["dirty"], false);
    assert_eq!(temp.read("a.txt"), "a = 2\n");
    let backed_up = std::fs::read(saved_data["backup_path"].as_str().unwrap()).unwrap();
    assert_eq!(backed_up, b"a = 1\n");

    let opened_b = call_open(&manager, &path_b);
    let opened_data = ok(&opened_b);
    assert_eq!(opened_data["document_id"], "doc-2");
    assert_eq!(opened_data["already_open"], false);
    assert_eq!(opened_data["version"], 1);
    assert!(!manager.is_open(&doc_a));
    assert!(manager.is_open("doc-2"));
    assert_eq!(manager.open_document_ids(), vec!["doc-2".to_string()]);
    assert_eq!(temp.read("a.txt"), "a = 2\n");
}

#[test]
fn dirty_lru_candidate_is_skipped_while_newer_clean_document_is_evicted() {
    let temp = TempDir::new("cache-dirty-skip");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 1\n");
    let path_c = temp.write("c.txt", "c = 1\n");
    let manager = limits_manager(&temp, 2, 128 * 1024 * 1024, 1800, 32 * 1024 * 1024);

    let doc_a = open_ok(&manager, &path_a);
    assert_eq!(doc_a, "doc-1");
    assert_eq!(apply_replace(&manager, &doc_a, &[], "a", "2"), 2);
    sleep_ms(5);
    let doc_b = open_ok(&manager, &path_b);
    assert_eq!(doc_b, "doc-2");

    // a is older than b, but dirty: b is evicted instead of a.
    sleep_ms(5);
    let doc_c = open_ok(&manager, &path_c);
    assert_eq!(doc_c, "doc-3");
    assert!(manager.is_open(&doc_a));
    assert!(!manager.is_open(&doc_b));
    assert!(manager.is_open(&doc_c));
    let status_a = call_status(&manager, &doc_a);
    let data_a = ok(&status_a);
    assert_eq!(data_a["dirty"], true);
    assert_eq!(data_a["version"], 2);
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-1".to_string(), "doc-3".to_string()]
    );

    // Reopening b evicts c (newer clean) and keeps dirty a.
    sleep_ms(5);
    let reopened_b = call_open(&manager, &path_b);
    let reopened_data = ok(&reopened_b);
    assert_eq!(reopened_data["document_id"], "doc-4");
    assert_eq!(reopened_data["already_open"], false);
    assert!(manager.is_open(&doc_a));
    assert!(!manager.is_open(&doc_c));
    assert!(manager.is_open("doc-4"));
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-1".to_string(), "doc-4".to_string()]
    );
    assert_eq!(ok(&call_status(&manager, &doc_a))["dirty"], true);
    assert_eq!(temp.read("a.txt"), "a = 1\n");
}

// ----------------------------------------------------------------------
// Memory budget eviction and capacity errors
// ----------------------------------------------------------------------

#[test]
fn memory_budget_applies_lru_eviction_for_clean_documents() {
    let temp = TempDir::new("cache-memory-lru");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 1\nextra = yes\n");
    let path_c = temp.write("c.txt", "c = 1\nother = 2\n");
    let est_a = estimate_bytes(&temp, "a.txt", None);
    let est_b = estimate_bytes(&temp, "b.txt", None);
    let est_c = estimate_bytes(&temp, "c.txt", None);
    let budget = est_a + est_b + est_c - 1;

    let manager = limits_manager(&temp, 8, budget, 1800, 32 * 1024 * 1024);
    let doc_a = open_ok(&manager, &path_a);
    assert_eq!(doc_a, "doc-1");
    sleep_ms(5);
    let doc_b = open_ok(&manager, &path_b);
    assert_eq!(doc_b, "doc-2");
    sleep_ms(5);
    // Touch a so b is the LRU candidate.
    let status_a = call_status(&manager, &doc_a);
    let data_a = ok(&status_a);
    assert_eq!(data_a["dirty"], false);
    assert_eq!(data_a["cache"]["open_documents"], 2);
    assert_eq!(data_a["cache"]["max_total_cache_bytes"], budget);
    sleep_ms(5);

    let doc_c = open_ok(&manager, &path_c);
    assert_eq!(doc_c, "doc-3");
    assert!(manager.is_open(&doc_a));
    assert!(!manager.is_open(&doc_b));
    assert!(manager.is_open(&doc_c));
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-1".to_string(), "doc-3".to_string()]
    );
    fail(&call_status(&manager, &doc_b), "DOCUMENT_NOT_FOUND");
    let stats = manager.cache_stats();
    assert_eq!(stats.open_documents, 2);
    assert_eq!(stats.max_total_cache_bytes, budget);
    assert_eq!(stats.estimated_memory_bytes, est_a + est_c);
    assert!(stats.estimated_memory_bytes <= budget);
}

#[test]
fn memory_budget_blocks_when_only_dirty_documents_exist() {
    let temp = TempDir::new("cache-memory-dirty");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 1\nextra = yes\n");
    let est_a_dirty = estimate_bytes(&temp, "a.txt", Some(("a", "2")));
    let est_b = estimate_bytes(&temp, "b.txt", None);
    let budget = est_a_dirty + est_b - 1;

    let manager = limits_manager(&temp, 8, budget, 1800, 32 * 1024 * 1024);
    let doc_a = open_ok(&manager, &path_a);
    assert_eq!(doc_a, "doc-1");
    assert_eq!(apply_replace(&manager, &doc_a, &[], "a", "2"), 2);
    let status_a = call_status(&manager, &doc_a);
    let data_a = ok(&status_a);
    assert_eq!(data_a["dirty"], true);
    assert_eq!(data_a["cache"]["estimated_memory_bytes"], est_a_dirty);
    assert_eq!(data_a["cache"]["max_total_cache_bytes"], budget);

    // Opening b fits alone but cannot coexist with dirty a, and a cannot be
    // evicted, so the memory budget is exceeded rather than losing changes.
    let blocked = call_open(&manager, &path_b);
    let details = fail(&blocked, "CACHE_CAPACITY_EXCEEDED");
    assert_eq!(details["reason"], "max_total_cache_bytes");
    assert!(
        details["requested_path"]
            .as_str()
            .unwrap()
            .ends_with("b.txt")
    );
    assert_eq!(details["requested_bytes"], est_b);
    assert_eq!(details["current_estimated_bytes"], est_a_dirty);
    assert_eq!(details["max_total_cache_bytes"], budget);
    assert_eq!(details["max_open_documents"], 8);
    assert_eq!(details["open_documents"], 1);
    assert!(
        details["hint"]
            .as_str()
            .unwrap()
            .contains("save and close dirty")
    );
    let blocking = details["blocking_documents"].as_array().unwrap();
    assert_eq!(blocking.len(), 1);
    assert_eq!(blocking[0]["document_id"], doc_a);
    assert_eq!(blocking[0]["version"], 2);
    assert_eq!(blocking[0]["dirty"], true);
    assert_eq!(blocking[0]["reason"], "dirty");
    assert_eq!(blocking[0]["estimated_bytes"], est_a_dirty);
    assert!(blocking[0]["path"].as_str().unwrap().ends_with("a.txt"));

    assert_eq!(manager.cache_stats().open_documents, 1);
    assert_eq!(manager.cache_stats().estimated_memory_bytes, est_a_dirty);
    assert_eq!(ok(&call_status(&manager, &doc_a))["dirty"], true);
    assert_eq!(temp.read("a.txt"), "a = 1\n");

    // Saving makes a clean and therefore evictable for the new document.
    let saved = call_save(&manager, &doc_a);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert_eq!(saved_data["dirty"], false);
    assert_eq!(temp.read("a.txt"), "a = 2\n");
    let opened_b = call_open(&manager, &path_b);
    let opened_data = ok(&opened_b);
    assert_eq!(opened_data["document_id"], "doc-2");
    assert_eq!(opened_data["version"], 1);
    assert!(!manager.is_open(&doc_a));
    assert!(manager.is_open("doc-2"));
    let stats = manager.cache_stats();
    assert_eq!(stats.open_documents, 1);
    assert_eq!(stats.estimated_memory_bytes, est_b);

    // A single document larger than the total cache budget is rejected up
    // front with the more specific reason.
    let temp_small = TempDir::new("cache-memory-single");
    let large_path = temp_small.write("large.txt", "a = 1\nmore = yes\ncontent = 123\n");
    let tiny_budget = 16;
    let tiny = limits_manager(&temp_small, 8, tiny_budget, 1800, 32 * 1024 * 1024);
    let too_big = call_open(&tiny, &large_path);
    let details = fail(&too_big, "CACHE_CAPACITY_EXCEEDED");
    assert_eq!(details["reason"], "file_exceeds_cache_budget");
    assert!(details["requested_bytes"].as_u64().unwrap() > tiny_budget);
    assert_eq!(details["max_total_cache_bytes"], tiny_budget);
    assert!(
        details["requested_path"]
            .as_str()
            .unwrap()
            .ends_with("large.txt")
    );
    assert_eq!(tiny.cache_stats().open_documents, 0);
}

// ----------------------------------------------------------------------
// Idle expiration
// ----------------------------------------------------------------------

#[test]
fn idle_purge_expires_idle_clean_documents_and_respects_recent_access() {
    let temp = TempDir::new("cache-idle-clean");
    let path_a = temp.write("a.txt", "a = 1\n");
    let path_b = temp.write("b.txt", "b = 1\n");
    let path_c = temp.write("c.txt", "c = 1\n");
    let manager = limits_manager(&temp, 8, 128 * 1024 * 1024, 1, 32 * 1024 * 1024);

    let doc_a = open_ok(&manager, &path_a);
    let doc_b = open_ok(&manager, &path_b);
    let doc_c = open_ok(&manager, &path_c);
    assert_eq!(
        (doc_a.as_str(), doc_b.as_str(), doc_c.as_str()),
        ("doc-1", "doc-2", "doc-3")
    );
    assert_eq!(manager.cache_stats().open_documents, 3);

    sleep_ms(600);
    // Touch c so it is not yet idle when the purge runs.
    let touched = call_status(&manager, &doc_c);
    assert_eq!(ok(&touched)["version"], 1);
    sleep_ms(600);

    let removed = manager.purge_idle();
    assert_eq!(removed, 2);
    assert!(!manager.is_open(&doc_a));
    assert!(!manager.is_open(&doc_b));
    assert!(manager.is_open(&doc_c));
    assert_eq!(manager.open_document_ids(), vec!["doc-3".to_string()]);
    assert_eq!(manager.cache_stats().open_documents, 1);
    fail(&call_status(&manager, &doc_a), "DOCUMENT_NOT_FOUND");
    assert_eq!(ok(&call_status(&manager, &doc_c))["version"], 1);

    // Reopening an expired path creates a new clean session.
    let reopened = call_open(&manager, &path_a);
    let reopened_data = ok(&reopened);
    assert_eq!(reopened_data["document_id"], "doc-4");
    assert_eq!(reopened_data["already_open"], false);
    assert_eq!(reopened_data["version"], 1);
    assert_eq!(
        manager.open_document_ids(),
        vec!["doc-3".to_string(), "doc-4".to_string()]
    );

    // Setting idle_expiration_secs to 0 disables idle expiration.
    let temp_disabled = TempDir::new("cache-idle-disabled");
    let disabled_path = temp_disabled.write("d.txt", "d = 1\n");
    let disabled = limits_manager(&temp_disabled, 8, 128 * 1024 * 1024, 0, 32 * 1024 * 1024);
    let doc_d = open_ok(&disabled, &disabled_path);
    assert_eq!(disabled.purge_idle(), 0);
    assert!(disabled.is_open(&doc_d));
    assert_eq!(disabled.cache_stats().idle_expiration_secs, 0);
}

#[test]
fn idle_purge_never_removes_dirty_documents() {
    let temp = TempDir::new("cache-idle-dirty");
    let path_d = temp.write("d.txt", "d = 1\n");
    let path_e = temp.write("e.txt", "e = 1\n");
    let manager = limits_manager(&temp, 4, 128 * 1024 * 1024, 1, 32 * 1024 * 1024);

    let doc_d = open_ok(&manager, &path_d);
    let doc_e = open_ok(&manager, &path_e);
    assert_eq!(apply_replace(&manager, &doc_d, &[], "d", "2"), 2);
    assert_eq!(ok(&call_status(&manager, &doc_d))["dirty"], true);
    // Touch dirty doc and clean doc both near the same time, then wait past
    // the 1 second idle threshold.
    sleep_ms(1100);

    let removed = manager.purge_idle();
    assert_eq!(removed, 1);
    assert!(manager.is_open(&doc_d));
    assert!(!manager.is_open(&doc_e));
    assert_eq!(manager.open_document_ids(), vec![doc_d.clone()]);
    assert_eq!(manager.cache_stats().open_documents, 1);
    let status = call_status(&manager, &doc_d);
    let data = ok(&status);
    assert_eq!(data["version"], 2);
    assert_eq!(data["dirty"], true);
    assert_eq!(root_text(&manager, &doc_d), "d = 2\n");
    assert_eq!(temp.read("d.txt"), "d = 1\n");

    // Dirty documents stay even on repeated purge calls.
    assert_eq!(manager.purge_idle(), 0);
    assert!(manager.is_open(&doc_d));

    // Once saved and clean, it can expire after another idle period.
    let saved = call_save(&manager, &doc_d);
    assert_eq!(ok(&saved)["saved"], true);
    sleep_ms(1100);
    assert_eq!(manager.purge_idle(), 1);
    assert!(!manager.is_open(&doc_d));
    assert_eq!(manager.cache_stats().open_documents, 0);
}
