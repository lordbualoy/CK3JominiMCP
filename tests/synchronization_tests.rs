//! Synchronization, backup, external-modification and stdio smoke tests.

mod common;

use ck3_jomini_mcp::document::manager::DocumentManager;
use ck3_jomini_mcp::editor::operations::EditOperation;
use ck3_jomini_mcp::inspector::GetSourceRangeArgs;
use ck3_jomini_mcp::mcp::tools::get_source_range;
use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};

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

fn hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn temp_artifacts(dir: &Path) -> Vec<String> {
    file_names(dir)
        .into_iter()
        .filter(|name| name.contains(".tmp-"))
        .collect()
}

// ----------------------------------------------------------------------
// External modification and deletion detection
// ----------------------------------------------------------------------

#[test]
fn external_modification_blocks_save_without_writing_backups_or_temp_files() {
    let temp = TempDir::new("sync-external");
    let original = b"a = 1\n";
    let external = b"a = 99\n";
    let path = temp.write("event.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);
    assert_eq!(apply_replace(&manager, &doc, &[], "a", "2"), 2);
    assert_eq!(temp.read("event.txt"), "a = 1\n");
    assert_eq!(file_names(temp.path()), vec!["event.txt".to_string()]);

    // Another tool rewrites the file on disk after it was opened.
    temp.write("event.txt", "a = 99\n");
    let save = call_save(&manager, &doc);
    let details = fail(&save, "EXTERNAL_MODIFICATION");
    assert!(details["path"].as_str().unwrap().ends_with("event.txt"));
    assert_eq!(details["expected_hash"], hash_hex(original));
    assert_eq!(details["actual_disk_hash"], hash_hex(external));
    assert!(save.message.contains("modified on disk since"));
    assert_eq!(save.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(save.version, Some(2));
    assert!(save.path.as_deref().unwrap().ends_with("event.txt"));
    assert_eq!(save.data, None);
    assert_eq!(
        save.error_code,
        Some(ck3_jomini_mcp::mcp::errors::ErrorCode::ExternalModification)
    );

    // Nothing was overwritten, backed up or left behind.
    assert_eq!(temp.read("event.txt"), "a = 99\n");
    assert!(backup_files(temp.path(), "event.txt").is_empty());
    assert!(temp_artifacts(temp.path()).is_empty());
    assert_eq!(file_names(temp.path()), vec!["event.txt".to_string()]);

    // In-memory edits remain intact and dirty.
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], true);
    assert_eq!(status_data["current_hash"], hash_hex(b"a = 2\n"));
    assert_eq!(status_data["last_synced_hash"], hash_hex(original));
    assert!(status_data.get("last_saved_at").is_none());

    // Retrying still fails and still writes nothing.
    let retry = call_save(&manager, &doc);
    let retry_details = fail(&retry, "EXTERNAL_MODIFICATION");
    assert_eq!(retry_details["actual_disk_hash"], hash_hex(external));
    assert!(backup_files(temp.path(), "event.txt").is_empty());
    assert!(temp_artifacts(temp.path()).is_empty());

    // Reloading requires discard authorization for the dirty document.
    let reload_refused = call_reload(&manager, &doc, false);
    fail(&reload_refused, "DOCUMENT_DIRTY");
    assert_eq!(root_text(&manager, &doc), "a = 2\n");

    // Explicit reload adopts the externally modified disk content.
    let reloaded = call_reload(&manager, &doc, true);
    let reloaded_data = ok(&reloaded);
    assert_eq!(reloaded_data["version"], 3);
    assert_eq!(reloaded_data["previous_version"], 2);
    assert_eq!(reloaded_data["discarded_unsaved_changes"], true);
    assert_eq!(reloaded_data["content_hash"], hash_hex(external));
    assert_eq!(reloaded_data["size_bytes"], 7);
    assert_eq!(root_text(&manager, &doc), "a = 99\n");
    assert_eq!(temp.read("event.txt"), "a = 99\n");
    let clean_status = call_status(&manager, &doc);
    let clean_data = ok(&clean_status);
    assert_eq!(clean_data["version"], 3);
    assert_eq!(clean_data["dirty"], false);
    assert_eq!(clean_data["current_hash"], hash_hex(external));
    assert_eq!(clean_data["last_synced_hash"], hash_hex(external));

    // Clean save is still a no-op; no backup is made for unchanged content.
    let no_changes = call_save(&manager, &doc);
    let no_changes_data = ok(&no_changes);
    assert_eq!(no_changes_data["saved"], false);
    assert_eq!(no_changes_data["reason"], "no_changes");
    assert_eq!(no_changes_data["bytes_written"], 0);
    assert!(no_changes_data.get("backup_path").is_none());
    assert!(backup_files(temp.path(), "event.txt").is_empty());
    assert_eq!(temp.read("event.txt"), "a = 99\n");

    // A new edit against the reloaded baseline saves normally, backing up the
    // external version that was on disk at reload time.
    assert_eq!(apply_replace(&manager, &doc, &[], "a", "100"), 4);
    let saved = call_save(&manager, &doc);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert_eq!(saved_data["version"], 4);
    assert_eq!(saved_data["dirty"], false);
    assert_eq!(temp.read("event.txt"), "a = 100\n");
    let backup_path = saved_data["backup_path"].as_str().unwrap();
    assert_eq!(std::fs::read(backup_path).unwrap(), external);
    assert!(backup_path.ends_with("event.txt.bak-") || backup_path.contains("event.txt.bak-"));
    assert_eq!(backup_files(temp.path(), "event.txt").len(), 1);
    assert!(temp_artifacts(temp.path()).is_empty());
}

#[test]
fn deleted_file_before_save_is_reported_and_never_recreated() {
    let temp = TempDir::new("sync-deleted");
    let original = b"a = 1\n";
    let path = temp.write("removed.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);
    assert_eq!(apply_replace(&manager, &doc, &[], "a", "2"), 2);
    std::fs::remove_file(temp.join("removed.txt")).unwrap();

    let save = call_save(&manager, &doc);
    let details = fail(&save, "EXTERNAL_MODIFICATION");
    assert!(details["path"].as_str().unwrap().ends_with("removed.txt"));
    assert_eq!(details["expected_hash"], hash_hex(original));
    assert!(details.get("actual_disk_hash").is_some_and(|v| v.is_null()));
    assert!(save.message.contains("deleted on disk since"));
    assert_eq!(save.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(save.version, Some(2));

    // The save must not recreate the deleted file or leave artifacts behind.
    assert!(!temp.join("removed.txt").exists());
    assert!(file_names(temp.path()).is_empty());
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], true);
    assert_eq!(status_data["current_hash"], hash_hex(b"a = 2\n"));
    assert_eq!(status_data["last_synced_hash"], hash_hex(original));

    // Reload cannot read the deleted file; the dirty state is unchanged.
    let reload = call_reload(&manager, &doc, true);
    let details = fail(&reload, "FILE_NOT_FOUND");
    assert!(details["path"].as_str().unwrap().ends_with("removed.txt"));
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 2);
    assert_eq!(reload.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(reload.version, Some(2));
    assert!(!temp.join("removed.txt").exists());
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    let after_reload = call_status(&manager, &doc);
    let after_data = ok(&after_reload);
    assert_eq!(after_data["version"], 2);
    assert_eq!(after_data["dirty"], true);

    // Saving still refuses because the file is absent.
    let retry = call_save(&manager, &doc);
    let details = fail(&retry, "EXTERNAL_MODIFICATION");
    assert!(details.get("actual_disk_hash").is_some_and(|v| v.is_null()));
    assert!(!temp.join("removed.txt").exists());

    // Closing with explicit discard succeeds and leaves the file absent.
    let closed = call_close(&manager, &doc, true);
    let closed_data = ok(&closed);
    assert_eq!(closed_data["was_dirty"], true);
    assert_eq!(closed_data["discarded_unsaved_changes"], true);
    assert!(!temp.join("removed.txt").exists());
    assert!(!manager.is_open(&doc));
    assert!(file_names(temp.path()).is_empty());
}

// ----------------------------------------------------------------------
// Successful saves, backups and backup name collisions
// ----------------------------------------------------------------------

#[test]
fn successful_saves_backup_previous_content_and_keep_version() {
    let temp = TempDir::new("sync-save");
    let path = temp.write("save.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    assert_eq!(apply_replace(&manager, &doc, &[], "a", "2"), 2);
    let first_save = call_save(&manager, &doc);
    let first_data = ok(&first_save);
    assert_eq!(first_data["saved"], true);
    assert_eq!(first_data["document_id"], doc);
    assert_eq!(first_data["version"], 2);
    assert_eq!(first_data["dirty"], false);
    assert_eq!(first_data["bytes_written"], 6);
    assert_eq!(first_data["content_hash"], hash_hex(b"a = 2\n"));
    assert_eq!(first_save.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(first_save.version, Some(2));
    assert!(
        first_save.message.contains("saved document"),
        "{}",
        first_save.message
    );
    assert!(first_data.get("reason").is_none());

    let backup_one = first_data["backup_path"].as_str().unwrap().to_string();
    let backup_one_name = Path::new(&backup_one)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let prefix = "save.txt.bak-";
    assert!(backup_one_name.starts_with(prefix), "{backup_one_name}");
    let stamp = &backup_one_name[prefix.len()..];
    assert_eq!(stamp.len(), 15, "YYYYMMDD-HHMMSS: {stamp}");
    assert_eq!(std::fs::read(&backup_one).unwrap(), b"a = 1\n");
    assert_eq!(temp.read("save.txt"), "a = 2\n");
    assert!(temp_artifacts(temp.path()).is_empty());
    let backups = backup_files(temp.path(), "save.txt");
    assert_eq!(backups.len(), 1);
    assert_eq!(
        backups[0].file_name().unwrap().to_string_lossy(),
        backup_one_name
    );

    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], false);
    assert_eq!(status_data["current_hash"], hash_hex(b"a = 2\n"));
    assert_eq!(status_data["last_synced_hash"], hash_hex(b"a = 2\n"));
    assert_eq!(status_data["applied_edits"], 1);
    assert!(status_data["last_saved_at"].is_string());
    assert!(status_data["last_synced_at"].is_string());
    let first_saved_at = status_data["last_saved_at"].as_str().unwrap().to_string();

    // Saving a clean document is a successful no-op that touches nothing.
    let no_changes = call_save(&manager, &doc);
    let no_changes_data = ok(&no_changes);
    assert_eq!(no_changes_data["saved"], false);
    assert_eq!(no_changes_data["reason"], "no_changes");
    assert_eq!(no_changes_data["bytes_written"], 0);
    assert_eq!(no_changes_data["version"], 2);
    assert_eq!(no_changes_data["dirty"], false);
    assert_eq!(no_changes_data["content_hash"], hash_hex(b"a = 2\n"));
    assert!(no_changes_data.get("backup_path").is_none());
    assert_eq!(temp.read("save.txt"), "a = 2\n");
    assert_eq!(backup_files(temp.path(), "save.txt").len(), 1);
    assert_eq!(
        ok(&call_status(&manager, &doc))["last_saved_at"],
        first_saved_at
    );

    // A second edit and save backs up the previously saved bytes.
    assert_eq!(apply_replace(&manager, &doc, &[], "a", "3"), 3);
    let second_save = call_save(&manager, &doc);
    let second_data = ok(&second_save);
    assert_eq!(second_data["saved"], true);
    assert_eq!(second_data["version"], 3);
    assert_eq!(second_data["dirty"], false);
    assert_eq!(second_data["bytes_written"], 6);
    assert_eq!(second_data["content_hash"], hash_hex(b"a = 3\n"));
    let backup_two = second_data["backup_path"].as_str().unwrap().to_string();
    assert_ne!(backup_two, backup_one);
    assert_eq!(std::fs::read(&backup_two).unwrap(), b"a = 2\n");
    assert_eq!(std::fs::read(&backup_one).unwrap(), b"a = 1\n");
    assert_eq!(temp.read("save.txt"), "a = 3\n");
    assert_eq!(backup_files(temp.path(), "save.txt").len(), 2);
    assert!(temp_artifacts(temp.path()).is_empty());

    // Save does not bump the version; a subsequent clean reload does.
    let final_status = call_status(&manager, &doc);
    let final_data = ok(&final_status);
    assert_eq!(final_data["version"], 3);
    assert_eq!(final_data["dirty"], false);
    assert_eq!(final_data["applied_edits"], 2);
    assert_eq!(final_data["current_hash"], hash_hex(b"a = 3\n"));
    let reloaded = call_reload(&manager, &doc, false);
    let reloaded_data = ok(&reloaded);
    assert_eq!(reloaded_data["version"], 4);
    assert_eq!(reloaded_data["previous_version"], 3);
    assert_eq!(reloaded_data["discarded_unsaved_changes"], false);
    assert_eq!(root_text(&manager, &doc), "a = 3\n");
    assert_eq!(backup_files(temp.path(), "save.txt").len(), 2);
}

#[test]
fn backup_name_collisions_use_numeric_suffix_and_preserve_older_backups() {
    let temp = TempDir::new("sync-backup-collision");
    let path = temp.write("collide.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // Pre-create candidates for timestamps around now so the first backup
    // name choice collides regardless of a second boundary crossing.
    let now = chrono::Utc::now();
    let mut sentinels = Vec::new();
    for offset in -2..=10 {
        let timestamp = (now + chrono::Duration::seconds(offset))
            .format("%Y%m%d-%H%M%S")
            .to_string();
        let name = format!("collide.txt.bak-{timestamp}");
        temp.write(&name, "sentinel");
        sentinels.push(name);
    }

    assert_eq!(apply_replace(&manager, &doc, &[], "a", "2"), 2);
    let saved = call_save(&manager, &doc);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    let backup_path = saved_data["backup_path"].as_str().unwrap();
    let backup_name = Path::new(backup_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(backup_name.starts_with("collide.txt.bak-"));
    assert!(
        backup_name.ends_with("-1"),
        "collision should pick the -1 suffix, got {backup_name}"
    );
    assert_eq!(std::fs::read(backup_path).unwrap(), b"a = 1\n");
    assert_eq!(temp.read("collide.txt"), "a = 2\n");

    // Every pre-existing sentinel backup is untouched.
    for sentinel in &sentinels {
        assert_eq!(temp.read(sentinel), "sentinel", "{sentinel}");
    }
    let backups = backup_files(temp.path(), "collide.txt");
    assert_eq!(backups.len(), sentinels.len() + 1);
    assert!(temp_artifacts(temp.path()).is_empty());
}

// ----------------------------------------------------------------------
// Version and transaction staleness
// ----------------------------------------------------------------------

#[test]
fn transaction_staleness_reasons_and_save_version_invariance() {
    let temp = TempDir::new("sync-versions");
    let path = temp.write("versions.txt", "a = 1\n");
    let manager = manager_for(temp.path(), true);
    let doc = open_ok(&manager, &path);

    // Two independent transactions prepared against version 1.
    let prepared_one = call_prepare(&manager, &doc, vec![replace_value(&[], "a", "2")]);
    let tx1 = ok(&prepared_one)["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(ok(&prepared_one)["base_version"], 1);
    let prepared_two = call_prepare(&manager, &doc, vec![replace_value(&[], "a", "3")]);
    let tx2 = ok(&prepared_two)["transaction_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(ok(&prepared_two)["base_version"], 1);
    assert_eq!(tx1, "tx-1");
    assert_eq!(tx2, "tx-2");
    let before_apply = call_status(&manager, &doc);
    let before_data = ok(&before_apply);
    assert_eq!(before_data["version"], 1);
    assert_eq!(before_data["dirty"], false);
    assert_eq!(
        before_data["pending_transactions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Applying tx1 increments the version and makes both transactions stale.
    let applied = call_apply(&manager, &doc, &tx1);
    let applied_data = ok(&applied);
    assert_eq!(applied_data["transaction_id"], tx1);
    assert_eq!(applied_data["previous_version"], 1);
    assert_eq!(applied_data["base_version"], 1);
    assert_eq!(applied_data["applied_version"], 2);
    assert_eq!(applied_data["changed"], true);
    assert_eq!(applied_data["dirty"], true);
    assert_eq!(applied_data["applied_to_disk"], false);
    assert_eq!(applied_data["diagnostics_summary"]["errors"], 0);
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    assert_eq!(temp.read("versions.txt"), "a = 1\n");

    let status = call_status(&manager, &doc);
    let status_data = ok(&status);
    assert_eq!(status_data["version"], 2);
    assert_eq!(status_data["dirty"], true);
    let pending = status_data["pending_transactions"].as_array().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0]["transaction_id"], tx1);
    assert_eq!(pending[0]["applied"], true);
    assert_eq!(pending[0]["applied_version"], 2);
    assert_eq!(pending[0]["stale"], true);
    assert_eq!(pending[0]["stale_reason"], "already_applied");
    assert_eq!(pending[1]["transaction_id"], tx2);
    assert_eq!(pending[1]["base_version"], 1);
    assert_eq!(pending[1]["current_version"], 2);
    assert_eq!(pending[1]["applied"], false);
    assert_eq!(pending[1]["stale"], true);
    assert_eq!(pending[1]["stale_reason"], "version_changed");

    // Re-applying the already applied transaction is rejected.
    let stale_applied = call_apply(&manager, &doc, &tx1);
    let details = fail(&stale_applied, "TRANSACTION_STALE");
    assert_eq!(details["transaction_id"], tx1);
    assert_eq!(details["base_version"], 1);
    assert_eq!(details["current_version"], 2);
    assert_eq!(details["reason"], "already_applied");
    assert_eq!(stale_applied.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(stale_applied.version, Some(2));
    assert_eq!(stale_applied.data, None);
    assert_eq!(root_text(&manager, &doc), "a = 2\n");
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 2);

    // The other version-1 transaction is rejected as version_changed.
    let stale_version = call_apply(&manager, &doc, &tx2);
    let details = fail(&stale_version, "TRANSACTION_STALE");
    assert_eq!(details["transaction_id"], tx2);
    assert_eq!(details["base_version"], 1);
    assert_eq!(details["current_version"], 2);
    assert_eq!(details["reason"], "version_changed");
    assert_eq!(stale_version.version, Some(2));
    assert_eq!(root_text(&manager, &doc), "a = 2\n");

    // Preview rejects stale transactions with the same reason.
    let preview_two = call_preview(&manager, &doc, &tx2);
    let details = fail(&preview_two, "TRANSACTION_STALE");
    assert_eq!(details["reason"], "version_changed");
    let preview_one = call_preview(&manager, &doc, &tx1);
    let details = fail(&preview_one, "TRANSACTION_STALE");
    assert_eq!(details["reason"], "already_applied");

    // Unknown transactions use a different error code.
    let missing = call_apply(&manager, &doc, "tx-404");
    let details = fail(&missing, "TRANSACTION_NOT_FOUND");
    assert_eq!(details["transaction_id"], "tx-404");
    assert_eq!(missing.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(missing.version, Some(2));

    // Preparing a new transaction prunes the stale pending entries.
    let prepared_three = call_prepare(&manager, &doc, vec![replace_value(&[], "a", "4")]);
    let prep_three_data = ok(&prepared_three);
    assert_eq!(prep_three_data["transaction_id"], "tx-3");
    assert_eq!(prep_three_data["base_version"], 2);
    let before_three = call_status(&manager, &doc);
    let before_three_data = ok(&before_three);
    let pending_three = before_three_data["pending_transactions"]
        .as_array()
        .unwrap();
    assert_eq!(pending_three.len(), 1);
    assert_eq!(pending_three[0]["transaction_id"], "tx-3");
    assert_eq!(pending_three[0]["stale"], false);

    let applied_three = call_apply(&manager, &doc, "tx-3");
    let applied_three_data = ok(&applied_three);
    assert_eq!(applied_three_data["applied_version"], 3);
    assert_eq!(applied_three_data["dirty"], true);
    assert_eq!(root_text(&manager, &doc), "a = 4\n");
    assert_eq!(ok(&call_status(&manager, &doc))["version"], 3);

    // Saving does not increment the version.
    let saved = call_save(&manager, &doc);
    let saved_data = ok(&saved);
    assert_eq!(saved_data["saved"], true);
    assert_eq!(saved_data["version"], 3);
    assert_eq!(saved_data["dirty"], false);
    assert_eq!(temp.read("versions.txt"), "a = 4\n");
    let final_status = call_status(&manager, &doc);
    let final_data = ok(&final_status);
    assert_eq!(final_data["version"], 3);
    assert_eq!(final_data["dirty"], false);
    assert_eq!(final_data["current_hash"], hash_hex(b"a = 4\n"));
    assert_eq!(final_data["last_synced_hash"], hash_hex(b"a = 4\n"));
    assert_eq!(
        final_data["pending_transactions"][0]["stale_reason"],
        "already_applied"
    );
}

// ----------------------------------------------------------------------
// Dirty snapshot and no auto-save
// ----------------------------------------------------------------------

#[test]
fn dirty_documents_snapshot_is_accurate_and_drop_does_not_auto_save() {
    let temp = TempDir::new("sync-dirty-snapshot");
    let dirty_path = temp.write("pending.txt", "a = 1\n");
    let clean_path = temp.write("clean.txt", "b = 1\n");
    let manager = manager_for(temp.path(), true);
    let dirty_doc = open_ok(&manager, &dirty_path);
    let clean_doc = open_ok(&manager, &clean_path);
    assert_eq!((dirty_doc.as_str(), clean_doc.as_str()), ("doc-1", "doc-2"));
    assert!(manager.dirty_documents().is_empty());

    assert_eq!(apply_replace(&manager, &dirty_doc, &[], "a", "2"), 2);
    let dirty = manager.dirty_documents();
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].document_id, dirty_doc);
    assert!(dirty[0].path.ends_with("pending.txt"));
    assert_eq!(dirty[0].version, 2);
    assert!(dirty[0].dirty);
    assert!(dirty[0].estimated_bytes > 0);
    assert_eq!(temp.read("pending.txt"), "a = 1\n");
    assert_eq!(temp.read("clean.txt"), "b = 1\n");
    assert_eq!(manager.cache_stats().open_documents, 2);

    // Dropping the manager performs no writes and leaves the file untouched.
    drop(manager);
    assert_eq!(temp.read("pending.txt"), "a = 1\n");
    assert_eq!(temp.read("clean.txt"), "b = 1\n");
    assert!(backup_files(temp.path(), "pending.txt").is_empty());
    assert!(backup_files(temp.path(), "clean.txt").is_empty());
    assert!(temp_artifacts(temp.path()).is_empty());
}

// ----------------------------------------------------------------------
// CLI and stdio server smoke tests
// ----------------------------------------------------------------------

fn run_binary(args: &[&str], stdin_data: Option<&str>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ck3-jomini-mcp"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ck3-jomini-mcp");
    if let Some(data) = stdin_data {
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin.write_all(data.as_bytes()).expect("write stdin");
        // Dropping `stdin` closes the pipe so the stdio server shuts down.
    } else {
        drop(child.stdin.take());
    }
    child.wait_with_output().expect("wait for ck3-jomini-mcp")
}

/// Interactive stdio MCP client used to wait for each response before issuing
/// the next request (the server dispatches tool calls concurrently).
struct StdioSession {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl StdioSession {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ck3-jomini-mcp"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ck3-jomini-mcp");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout,
        }
    }

    fn send_raw(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().expect("stdin still open");
        writeln!(stdin, "{text}").expect("write stdin line");
        stdin.flush().expect("flush stdin");
    }

    fn send(&mut self, message: &serde_json::Value) {
        self.send_raw(&message.to_string());
    }

    fn read_response(&mut self, id: u64) -> serde_json::Value {
        loop {
            let mut line = String::new();
            let bytes = self.stdout.read_line(&mut line).expect("read stdout line");
            if bytes == 0 {
                let mut stderr = String::new();
                if let Some(mut pipe) = self.child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                panic!("stdout closed before response id {id}; stderr:\n{stderr}");
            }
            if line.trim().is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|error| panic!("non-JSON stdout line ({error}): {line}"));
            assert_eq!(value["jsonrpc"], "2.0");
            if value.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
                return value;
            }
        }
    }

    fn finish(mut self) -> Output {
        drop(self.stdin.take());
        let mut trailing = String::new();
        self.stdout
            .read_to_string(&mut trailing)
            .expect("read trailing stdout");
        assert!(
            trailing.trim().is_empty(),
            "unexpected trailing stdout after requests: {trailing}"
        );
        drop(self.stdout);
        self.child.wait_with_output().expect("wait for server exit")
    }
}

#[test]
fn cli_help_version_and_startup_errors_never_write_to_stdout() {
    let help = run_binary(&["--help"], None);
    assert!(help.status.success(), "help status: {:?}", help.status);
    assert!(help.stdout.is_empty(), "help stdout must be empty");
    let help_err = String::from_utf8_lossy(&help.stderr);
    assert!(help_err.contains("USAGE:"));
    assert!(help_err.contains("--config <PATH>"));
    assert!(help_err.contains("Stdout carries only MCP JSON-RPC protocol frames"));

    let version = run_binary(&["--version"], None);
    assert!(version.status.success());
    assert!(version.stdout.is_empty(), "version stdout must be empty");
    let version_err = String::from_utf8_lossy(&version.stderr);
    assert!(
        version_err.contains(&format!("ck3-jomini-mcp {}", env!("CARGO_PKG_VERSION"))),
        "{version_err}"
    );

    let unknown = run_binary(&["--definitely-not-an-option"], None);
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown argument"));

    let missing = run_binary(&["--config"], None);
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("requires a path argument"));

    let bad_config = run_binary(&["--config", "does-not-exist-ck3-config.json"], None);
    assert!(!bad_config.status.success());
    assert!(bad_config.stdout.is_empty());
    assert!(!bad_config.stderr.is_empty());
}

#[test]
fn stdio_server_serves_mcp_tools_survives_malformed_input_and_warns_without_autosave() {
    let temp = TempDir::new("sync-stdio");
    let file_path = copy_fixture(
        &temp,
        "events/example_event.txt",
        "events/example_event.txt",
    );
    let original = temp.read_bytes("events/example_event.txt");
    let allowed_path = temp.path().to_string_lossy().into_owned();
    let config_json = serde_json::json!({
        "allowed_dirs": [{
            "path": allowed_path,
            "writable": true,
            "label": "stdio-smoke"
        }],
        "max_open_documents": 8
    })
    .to_string();
    let config_path = temp.write("config.json", &config_json);

    let mut session = StdioSession::start(&["--config", &config_path, "--quiet"]);

    // 1. MCP initialize handshake.
    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "ck3-smoke-test", "version": "0.1.0"}
        }
    }));
    let init = session.read_response(1);
    assert!(init.get("error").is_none(), "initialize failed: {init}");
    assert_eq!(init["result"]["serverInfo"]["name"], "ck3-jomini-mcp");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["protocolVersion"].is_string());

    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }));

    // 2. tools/list returns every required tool (the original 24 plus the
    //    root-aware, source-edit, entry, stitching and diff extensions).
    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }));
    let list = session.read_response(2);
    assert!(list.get("error").is_none(), "tools/list failed: {list}");
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 41);
    let mut names: Vec<String> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_string())
        .collect();
    names.sort();
    let mut expected = vec![
        "open_document",
        "close_document",
        "reload_document",
        "get_document_status",
        "parse_file",
        "inspect_entry",
        "inspect_block",
        "list_fields",
        "find_key",
        "get_source_range",
        "get_file_outline",
        "compare_entries",
        "prepare_edit",
        "preview_edit",
        "apply_edit",
        "save_document",
        "discard_changes",
        "search_script",
        "find_effect_usage",
        "find_trigger_usage",
        "find_entry_references",
        "get_entry_context",
        "validate_syntax",
        "validate_mod_files",
        "create_document",
        "list_open_documents",
        "list_entries",
        "inspect_node",
        "search_documents",
        "find_effect_usages",
        "find_trigger_usages",
        "replace_source_range",
        "insert_source_text",
        "delete_source_range",
        "copy_entry",
        "replace_entry",
        "stitch_entry",
        "stitch_mod_directory",
        "get_stitch_status",
        "diff_documents",
        "diff_entries",
    ];
    expected.sort();
    assert_eq!(names, expected);
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(tool["inputSchema"].is_object());
    }

    // 3. Raw malformed input is ignored and must not poison the connection.
    session.send_raw("this is not valid JSON");
    // A well-formed JSON-RPC request naming an unknown tool is still an error.
    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {"name": "no_such_tool", "arguments": {}}
    }));
    let unknown = session.read_response(99);
    assert!(
        unknown.get("error").is_some(),
        "unknown tool response: {unknown}"
    );

    let success_content = |response: &serde_json::Value| -> serde_json::Value {
        assert!(
            response.get("error").is_none(),
            "unexpected JSON-RPC error: {response}"
        );
        let result = &response["result"];
        assert_eq!(result["isError"], false, "tool returned an error: {result}");
        assert!(
            result["structuredContent"].is_object(),
            "missing structuredContent: {result}"
        );
        assert_eq!(result["content"][0]["type"], "text");
        let text: serde_json::Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
                .expect("text content should be JSON");
        assert_eq!(text, result["structuredContent"]);
        result["structuredContent"].clone()
    };

    // 4. Open a document through the protocol and edit it.
    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "open_document",
            "arguments": {"path": file_path}
        }
    }));
    let open = success_content(&session.read_response(3));
    assert_eq!(open["success"], true);
    assert_eq!(open["document_id"], "doc-1");
    assert_eq!(open["version"], 1);
    assert_eq!(open["data"]["document_id"], "doc-1");
    assert_eq!(open["data"]["already_open"], false);
    assert_eq!(open["data"]["valid"], true);
    assert_eq!(open["data"]["diagnostics_summary"]["errors"], 0);
    assert!(open["error"].is_null());

    // Another malformed frame in the middle of the editing workflow.
    session.send_raw("{not json either");
    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "prepare_edit",
            "arguments": {
                "document_id": "doc-1",
                "operations": [{
                    "op": "replace_value",
                    "block_path": ["example.0001", "trigger"],
                    "key": "age",
                    "value": "18"
                }]
            }
        }
    }));
    let prepare = success_content(&session.read_response(4));
    assert_eq!(prepare["success"], true);
    assert_eq!(prepare["document_id"], "doc-1");
    assert_eq!(prepare["version"], 1);
    assert_eq!(prepare["data"]["transaction_id"], "tx-1");
    assert_eq!(prepare["data"]["base_version"], 1);
    assert_eq!(prepare["data"]["changed"], true);

    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "apply_edit",
            "arguments": {"document_id": "doc-1", "transaction_id": "tx-1"}
        }
    }));
    let apply = success_content(&session.read_response(5));
    assert_eq!(apply["success"], true);
    assert_eq!(apply["document_id"], "doc-1");
    assert_eq!(apply["version"], 2);
    assert_eq!(apply["data"]["transaction_id"], "tx-1");
    assert_eq!(apply["data"]["applied_version"], 2);
    assert_eq!(apply["data"]["dirty"], true);
    assert_eq!(apply["data"]["applied_to_disk"], false);

    session.send(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "get_document_status",
            "arguments": {"document_id": "doc-1"}
        }
    }));
    let status = success_content(&session.read_response(6));
    assert_eq!(status["success"], true);
    assert_eq!(status["data"]["version"], 2);
    assert_eq!(status["data"]["dirty"], true);
    assert_eq!(status["data"]["applied_edits"], 1);
    assert_eq!(status["data"]["pending_transactions"][0]["applied"], true);
    assert_eq!(status["data"]["current_hash"].as_str().unwrap().len(), 64);

    // Closing stdin shuts the server down cleanly and logs the dirty warning.
    let output = session.finish();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "server exited with {:?}; stderr:\n{stderr}",
        output.status
    );
    assert!(stderr.contains("[WARN]"), "stderr:\n{stderr}");
    assert!(
        stderr.contains(
            "with 1 document(s) that have unsaved in-memory changes; nothing was auto-saved"
        ),
        "stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("doc-1 is dirty at version 2"),
        "stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("[INFO]"),
        "--quiet should suppress info logs: {stderr}"
    );

    // The on-disk file is byte-for-byte unchanged, with no backup or temp file.
    assert_eq!(temp.read_bytes("events/example_event.txt"), original);
    assert_eq!(
        file_names(&temp.join("events")),
        vec!["example_event.txt".to_string()]
    );
    assert!(temp_artifacts(&temp.join("events")).is_empty());
}
