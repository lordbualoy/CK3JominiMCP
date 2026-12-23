//! Entry-level stitching of mod Jomini files into the `modded_vanilla`
//! working copy, with dry runs, manifests and per-file transactional writes.

use crate::document::manager::DocumentManager;
use crate::entry_ops::{
    EntrySelector, append_entry, entry_source_bytes, list_top_level_entries,
    resolve_top_level_selector,
};
use crate::filesystem::paths::display_path;
use crate::filesystem::storage::{
    atomic_write, atomic_write_guarded, hash_bytes, hash_hex, read_file_limited,
};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::diagnostics::{build_diagnostics, introduces_new_errors};
use crate::parser::jomini::ParsedState;
use chrono::{SecondsFormat, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static STITCH_RUN_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_STITCH_FILES: usize = 20_000;

fn run_id() -> String {
    let seq = STITCH_RUN_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let timestamp = Utc::now().format("%Y%m%d-%H%M%S");
    format!("stitch-{seq}-{timestamp}")
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn entry_label(key: &str, occurrence: usize) -> String {
    if occurrence == 0 {
        key.to_string()
    } else {
        format!("{key}[{occurrence}]")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchFileRecord {
    pub source_path: String,
    pub destination_path: String,
    /// `updated`, `created`, `unchanged`, `skipped`, `ambiguous`, `error`, or
    /// in dry-run mode `would_update` / `would_create`.
    pub status: String,
    pub dry_run: bool,
    pub written: bool,
    pub created_file: bool,
    pub changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_hash_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_hash_after: Option<String>,
    #[serde(default)]
    pub replaced_entries: Vec<String>,
    #[serde(default)]
    pub added_entries: Vec<String>,
    #[serde(default)]
    pub unchanged_entries: Vec<String>,
    #[serde(default)]
    pub skipped_entries: Vec<String>,
    #[serde(default)]
    pub ambiguous_entries: Vec<serde_json::Value>,
    #[serde(default)]
    pub errors: Vec<serde_json::Value>,
    /// Per-entry operations applied (or planned in dry-run mode).
    #[serde(default)]
    pub ops: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl StitchFileRecord {
    fn new(source_path: &str, destination_path: &str, dry_run: bool) -> Self {
        Self {
            source_path: source_path.to_string(),
            destination_path: destination_path.to_string(),
            status: "unchanged".to_string(),
            dry_run,
            written: false,
            created_file: false,
            changed: false,
            source_hash: None,
            destination_hash_before: None,
            destination_hash_after: None,
            replaced_entries: Vec::new(),
            added_entries: Vec::new(),
            unchanged_entries: Vec::new(),
            skipped_entries: Vec::new(),
            ambiguous_entries: Vec::new(),
            errors: Vec::new(),
            ops: Vec::new(),
            note: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StitchSummary {
    pub files_processed: usize,
    pub files_updated: usize,
    pub files_created: usize,
    pub files_unchanged: usize,
    pub files_skipped: usize,
    pub files_with_errors: usize,
    pub entries_replaced: usize,
    pub entries_added: usize,
    pub entries_unchanged: usize,
    pub ambiguous_entries: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchManifest {
    pub run_id: String,
    pub timestamp: String,
    pub started_at: String,
    pub completed_at: String,
    /// `completed`, `completed_with_errors`, or `failed`.
    pub status: String,
    pub dry_run: bool,
    pub source_root: String,
    pub destination_root: String,
    pub files: Vec<StitchFileRecord>,
    pub summary: StitchSummary,
    #[serde(default)]
    pub skipped: Vec<serde_json::Value>,
    #[serde(default)]
    pub errors: Vec<serde_json::Value>,
    /// Flattened entry-level operations across every processed file.
    #[serde(default)]
    pub ops: Vec<serde_json::Value>,
}

impl StitchManifest {
    fn recalculate(&mut self) {
        let mut summary = StitchSummary::default();
        let manifest_errors = self.errors.len();
        let mut all_ops = Vec::new();
        for file in &mut self.files {
            summary.files_processed += 1;
            match file.status.as_str() {
                "updated" | "would_update" => summary.files_updated += 1,
                "created" | "would_create" => summary.files_created += 1,
                "unchanged" => summary.files_unchanged += 1,
                "skipped" => summary.files_skipped += 1,
                "ambiguous" => {
                    summary.files_skipped += 1;
                    summary.ambiguous_entries += 1;
                }
                "error" => summary.files_with_errors += 1,
                _ => {
                    if file.dry_run && file.changed {
                        summary.files_updated += 1;
                    }
                }
            }
            summary.entries_replaced += file.replaced_entries.len();
            summary.entries_added += file.added_entries.len();
            summary.entries_unchanged += file.unchanged_entries.len();
            summary.ambiguous_entries += file.ambiguous_entries.len();
            match file.status.as_str() {
                "error" => summary.errors += file.errors.len().max(1),
                "skipped" => {}
                _ => summary.errors += file.errors.len(),
            }

            let mut ops = Vec::new();
            for entry in &file.replaced_entries {
                ops.push(serde_json::json!({
                    "action": "replace",
                    "entry": entry,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            for entry in &file.added_entries {
                ops.push(serde_json::json!({
                    "action": "add",
                    "entry": entry,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            for entry in &file.unchanged_entries {
                ops.push(serde_json::json!({
                    "action": "unchanged",
                    "entry": entry,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            for entry in &file.skipped_entries {
                ops.push(serde_json::json!({
                    "action": "skip",
                    "entry": entry,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            for entry in &file.ambiguous_entries {
                ops.push(serde_json::json!({
                    "action": "ambiguous",
                    "entry": entry,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            for error in &file.errors {
                ops.push(serde_json::json!({
                    "action": if file.status == "skipped" { "skip" } else { "error" },
                    "error": error,
                    "source_path": file.source_path,
                    "destination_path": file.destination_path,
                    "file_status": file.status,
                }));
            }
            file.ops = ops;
            all_ops.extend(file.ops.iter().cloned());
        }
        self.ops = all_ops;
        summary.errors += manifest_errors;
        if self.status != "failed" {
            self.status = if self.errors.is_empty()
                && !self
                    .files
                    .iter()
                    .any(|file| file.status == "error" || file.status == "ambiguous")
            {
                "completed".to_string()
            } else {
                "completed_with_errors".to_string()
            };
        }
        self.summary = summary;
    }
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct StitchEntryArgs {
    /// Path of the mod file relative to the `mod` root.
    #[serde(alias = "path", alias = "source_path")]
    pub mod_path: String,
    /// Selector of the mod top-level entry to stitch.
    #[serde(alias = "selector", alias = "source_selector")]
    pub mod_selector: EntrySelector,
    /// Report planned operations without writing anything.
    #[serde(default, alias = "plan_only")]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct StitchModDirectoryArgs {
    /// Report planned operations without writing files.
    #[serde(default, alias = "plan_only")]
    pub dry_run: Option<bool>,
    /// Relative glob patterns of files to process (default `["**/*.txt"]`).
    #[serde(default, alias = "include")]
    pub include_globs: Option<Vec<String>>,
    /// Relative glob patterns to exclude.
    #[serde(default, alias = "exclude")]
    pub exclude_globs: Option<Vec<String>>,
    /// Optional cap on files processed.
    #[serde(default, alias = "limit")]
    pub max_files: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct GetStitchStatusArgs {
    /// Run identifier returned by a stitch tool; omit for the most recent run.
    #[serde(default, alias = "id")]
    pub run_id: Option<String>,
}

fn mapping_destination(
    manager: &DocumentManager,
    source_root: &str,
    destination_root: &str,
    relative_path: &str,
) -> Result<String, AppError> {
    let mapping = manager
        .config()
        .find_mapping(source_root, Some(destination_root))
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::StitchFailed,
                format!("no root mapping configured from '{source_root}' to '{destination_root}'"),
            )
            .with_details(serde_json::json!({
                "source_root": source_root,
                "destination_root": destination_root,
            }))
        })?;
    if !mapping.preserve_relative_paths {
        return Err(AppError::new(
            ErrorCode::StitchFailed,
            "only preserve_relative_paths=true mappings are supported for stitching",
        ));
    }
    // Validate the relative path even though it maps 1:1.
    crate::filesystem::paths::normalize_relative_path(relative_path).map_err(|error| {
        AppError::new(ErrorCode::StitchFailed, error.message).with_details(serde_json::json!({
            "source_root": source_root,
            "destination_root": destination_root,
            "relative_path": relative_path,
        }))
    })
}

fn ensure_root_writable(manager: &DocumentManager, root_name: &str) -> Result<PathBuf, AppError> {
    let root = manager.policy().root_by_name(root_name)?;
    if !root.writable {
        return Err(AppError::new(
            ErrorCode::RootReadOnly,
            format!("root '{root_name}' is read-only; stitching cannot write to it"),
        )
        .with_details(serde_json::json!({ "root": root_name })));
    }
    Ok(root.canonical.clone())
}

fn is_open_dirty(manager: &DocumentManager, canonical: &Path) -> bool {
    manager
        .cached_source_for_path(canonical)
        .map(|cached| cached.dirty)
        .unwrap_or(false)
}

fn error_value(code: ErrorCode, message: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    object.insert("error_code".to_string(), serde_json::json!(code.as_str()));
    object.insert("message".to_string(), serde_json::json!(message));
    if let serde_json::Value::Object(map) = extra {
        for (key, value) in map {
            object.insert(key, value);
        }
    }
    serde_json::Value::Object(object)
}

fn write_and_sync(
    manager: &DocumentManager,
    canonical: &Path,
    expected_hash: Option<&[u8; 32]>,
    bytes: &[u8],
) -> Result<(), AppError> {
    if let Some(parent) = canonical.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            AppError::new(
                ErrorCode::WriteFailed,
                format!(
                    "failed to create parent directories for '{}': {error}",
                    display_path(canonical)
                ),
            )
        })?;
    }
    let result = if let Some(expected) = expected_hash {
        atomic_write_guarded(canonical, bytes, Some(expected))
    } else {
        atomic_write(canonical, bytes)
    };
    result.map_err(|error| {
        let code = if error.code == ErrorCode::ExternalModification {
            ErrorCode::DocumentStale
        } else {
            ErrorCode::WriteFailed
        };
        AppError::new(code, error.message)
            .with_details(error.details.unwrap_or_else(|| serde_json::json!({})))
    })?;
    manager.sync_open_after_external_write(canonical, bytes)?;
    Ok(())
}

fn stitch_entry_internal(
    manager: &DocumentManager,
    args: &StitchEntryArgs,
    write_manifest: bool,
) -> Result<StitchManifest, AppError> {
    let dry_run = args.dry_run.unwrap_or(false);
    let started = timestamp();
    let run = run_id();
    let source_root = "mod";
    let destination_root = "modded_vanilla";
    // Validate roots first so errors are root errors, not generic failures.
    manager.policy().root_by_name(source_root)?;
    manager.policy().root_by_name(destination_root)?;
    let rel = crate::filesystem::paths::normalize_relative_path(&args.mod_path)?;
    if !is_jomini_extension(&rel) {
        return Err(AppError::new(
            ErrorCode::UnsupportedFileType,
            format!(
                "file '{}' has an unsupported extension; only .txt files can be stitched",
                rel
            ),
        )
        .with_details(serde_json::json!({
            "source_root": source_root,
            "relative_path": rel,
        })));
    }
    let dest_rel = mapping_destination(manager, source_root, destination_root, &rel)?;
    ensure_root_writable(manager, destination_root)?;

    let mod_resolved = manager.policy().resolve_file_in_root(source_root, &rel)?;
    let (mod_source, mod_doc_id, mod_version, _) =
        manager.source_bytes_for_canonical(&mod_resolved.canonical)?;
    let mod_state = ParsedState::parse(mod_source.clone());
    let mod_diags = build_diagnostics(&mod_state);
    if mod_diags
        .iter()
        .any(|diagnostic| diagnostic.severity == "error")
    {
        let errors: Vec<_> = mod_diags
            .iter()
            .filter(|diagnostic| diagnostic.severity == "error")
            .cloned()
            .collect();
        return Err(AppError::new(
            ErrorCode::ParseError,
            format!("mod file '{rel}' contains syntax errors and cannot be stitched"),
        )
        .with_details(serde_json::json!({
            "source_root": source_root,
            "relative_path": rel,
            "errors": errors,
        })));
    }
    let selected = resolve_top_level_selector(&mod_state, &args.mod_selector)?;
    let entry_bytes = entry_source_bytes(&mod_state, &selected).to_vec();
    let key = selected.key.clone();
    let occurrence = selected.occurrence;
    let source_hash = hash_hex(&hash_bytes(mod_state.source.as_ref()));

    let dest_resolved = manager
        .policy()
        .resolve_new_in_root(destination_root, &dest_rel, false)?;
    let dest_canonical = dest_resolved.canonical.clone();
    let mut record = StitchFileRecord::new(&rel, &dest_rel, dry_run);
    record.source_hash = Some(source_hash);
    record.note = Some(format!(
        "mod_document={} mod_version={}",
        mod_doc_id.as_deref().unwrap_or("not_open"),
        mod_version.unwrap_or(0)
    ));

    let mut manifest = StitchManifest {
        run_id: run,
        timestamp: started.clone(),
        started_at: started,
        completed_at: String::new(),
        status: "completed".to_string(),
        dry_run,
        source_root: source_root.to_string(),
        destination_root: destination_root.to_string(),
        files: Vec::new(),
        summary: StitchSummary::default(),
        skipped: Vec::new(),
        errors: Vec::new(),
        ops: Vec::new(),
    };

    if !dest_canonical.exists() {
        // Destination file does not exist: create it containing only this entry.
        let new_bytes = entry_bytes.clone();
        let new_state = ParsedState::parse(new_bytes.clone());
        let new_diags = build_diagnostics(&new_state);
        if introduces_new_errors(&[], &new_diags) {
            let errors: Vec<_> = new_diags
                .iter()
                .filter(|diagnostic| diagnostic.severity == "error")
                .cloned()
                .collect();
            record.status = "error".to_string();
            record.errors.push(error_value(
                ErrorCode::ValidationFailed,
                "stitched entry introduces syntax errors",
                serde_json::json!({ "diagnostics": errors }),
            ));
            manifest.files.push(record);
            manifest.completed_at = timestamp();
            manifest.recalculate();
            if write_manifest {
                manager.record_stitch_manifest(manifest.clone());
            }
            return Err(AppError::new(
                ErrorCode::ValidationFailed,
                format!("stitching '{rel}' would introduce syntax errors"),
            )
            .with_details(serde_json::json!({
                "source_path": rel,
                "destination_path": dest_rel,
                "errors": errors,
            })));
        }
        record.created_file = true;
        record.changed = true;
        record
            .added_entries
            .push(entry_label(key.as_deref().unwrap_or("#entry"), occurrence));
        record.destination_hash_before = None;
        record.destination_hash_after = Some(hash_hex(&hash_bytes(&new_bytes)));
        if dry_run {
            record.status = "would_create".to_string();
        } else if let Err(error) = write_and_sync(manager, &dest_canonical, None, &new_bytes) {
            record.status = "error".to_string();
            record.errors.push(error_value(
                error.code,
                &error.message,
                serde_json::json!({ "destination_path": dest_rel }),
            ));
            manifest.files.push(record);
            manifest.completed_at = timestamp();
            manifest.recalculate();
            if write_manifest {
                manager.record_stitch_manifest(manifest);
            }
            return Err(error);
        } else {
            record.written = true;
            record.status = "created".to_string();
        }
        manifest.files.push(record);
        manifest.completed_at = timestamp();
        manifest.recalculate();
        if write_manifest {
            manager.record_stitch_manifest(manifest.clone());
        }
        return Ok(manifest);
    }

    if is_open_dirty(manager, &dest_canonical) {
        let message = format!(
            "destination document '{}' has unsaved changes; save or discard them before stitching",
            dest_rel
        );
        let details = serde_json::json!({
            "root": destination_root,
            "relative_path": dest_rel,
        });
        record.status = "error".to_string();
        record.errors.push(error_value(
            ErrorCode::DocumentDirty,
            &message,
            serde_json::json!({ "destination_path": dest_rel }),
        ));
        manifest.files.push(record);
        manifest.completed_at = timestamp();
        manifest.recalculate();
        if write_manifest {
            manager.record_stitch_manifest(manifest.clone());
        }
        return Err(AppError::new(ErrorCode::DocumentDirty, message).with_details(details));
    }

    let disk_bytes = read_file_limited(&dest_canonical, manager.config().max_file_size_bytes)?;
    record.destination_hash_before = Some(hash_hex(&hash_bytes(&disk_bytes)));
    let old_state = ParsedState::parse(disk_bytes.clone());

    let target = if let Some(key) = key.as_deref() {
        let matches = crate::entry_ops::top_level_by_key(&old_state, key);
        matches.get(occurrence).cloned()
    } else {
        None
    };

    let (new_bytes, changed) = if let Some(target) = target {
        let old = &old_state.source[target.start..target.end];
        let occ = target.occurrence;
        if old == entry_bytes.as_slice() {
            record
                .unchanged_entries
                .push(entry_label(key.as_deref().unwrap_or(""), occ));
            (disk_bytes.clone(), false)
        } else {
            let mut out = Vec::with_capacity(disk_bytes.len());
            out.extend_from_slice(&disk_bytes[..target.start]);
            out.extend_from_slice(&entry_bytes);
            out.extend_from_slice(&disk_bytes[target.end..]);
            record
                .replaced_entries
                .push(entry_label(key.as_deref().unwrap_or(""), occ));
            (out, true)
        }
    } else {
        let existing = key
            .as_deref()
            .map(|key| crate::entry_ops::top_level_by_key(&old_state, key).len())
            .unwrap_or(0);
        let occ = if key.is_some() { existing } else { 0 };
        let (out, _, _) = append_entry(&disk_bytes, &entry_bytes);
        record
            .added_entries
            .push(entry_label(key.as_deref().unwrap_or("#entry"), occ));
        (out, true)
    };

    if changed {
        let new_state = ParsedState::parse(new_bytes.clone());
        let old_diags = build_diagnostics(&old_state);
        let new_diags = build_diagnostics(&new_state);
        if introduces_new_errors(&old_diags, &new_diags) {
            let errors: Vec<_> = new_diags
                .iter()
                .filter(|diagnostic| diagnostic.severity == "error")
                .cloned()
                .collect();
            record.status = "error".to_string();
            record.errors.push(error_value(
                ErrorCode::ValidationFailed,
                "stitched result introduces syntax errors",
                serde_json::json!({ "diagnostics": errors }),
            ));
            manifest.files.push(record);
            manifest.completed_at = timestamp();
            manifest.recalculate();
            if write_manifest {
                manager.record_stitch_manifest(manifest.clone());
            }
            return Err(AppError::new(
                ErrorCode::ValidationFailed,
                format!("stitching '{rel}' would introduce syntax errors"),
            )
            .with_details(serde_json::json!({
                "source_path": rel,
                "destination_path": dest_rel,
                "errors": errors,
            })));
        }
    }

    record.destination_hash_after = Some(hash_hex(&hash_bytes(&new_bytes)));
    record.changed = changed;
    if !changed {
        record.status = "unchanged".to_string();
    } else if dry_run {
        record.status = "would_update".to_string();
    } else {
        let expected = hash_bytes(&disk_bytes);
        if let Err(error) = write_and_sync(manager, &dest_canonical, Some(&expected), &new_bytes) {
            record.status = "error".to_string();
            record.errors.push(error_value(
                error.code,
                &error.message,
                serde_json::json!({ "destination_path": dest_rel }),
            ));
            manifest.files.push(record);
            manifest.completed_at = timestamp();
            manifest.recalculate();
            if write_manifest {
                manager.record_stitch_manifest(manifest);
            }
            return Err(error);
        }
        record.written = true;
        record.status = "updated".to_string();
    }
    manifest.files.push(record);
    manifest.completed_at = timestamp();
    manifest.recalculate();
    if write_manifest {
        manager.record_stitch_manifest(manifest.clone());
    }
    Ok(manifest)
}

pub fn stitch_entry(
    manager: &DocumentManager,
    args: &StitchEntryArgs,
) -> Result<StitchManifest, AppError> {
    if args.mod_path.trim().is_empty() {
        return Err(AppError::invalid_params("mod_path must not be empty"));
    }
    stitch_entry_internal(manager, args, true)
}

// ----------------------------------------------------------------------
// Glob matching (supports `**`, `*`, `?` and `[abc]`)
// ----------------------------------------------------------------------

fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.replace('\\', "/");
    let path = path.replace('\\', "/");
    fn matches(p: &[u8], s: &[u8], memo: &mut HashMap<(usize, usize), bool>) -> bool {
        if let Some(&known) = memo.get(&(p.len(), s.len())) {
            return known;
        }
        let result = if p.is_empty() {
            s.is_empty()
        } else if p[0] == b'*' {
            if p.get(1) == Some(&b'*') {
                // `**` matches zero or more characters; `**/` may also match
                // zero path segments.
                let mut rest = 2;
                let mut candidates = vec![(rest, s)];
                if p.get(2) == Some(&b'/') {
                    candidates.push((3, s));
                    rest = 3;
                }
                let _ = rest;
                candidates.into_iter().any(|(next_p, next_s)| {
                    matches(&p[next_p..], next_s, memo)
                        || (!next_s.is_empty() && matches(p, &next_s[1..], memo))
                })
            } else {
                matches(&p[1..], s, memo)
                    || (!s.is_empty() && s[0] != b'/' && matches(p, &s[1..], memo))
            }
        } else if p[0] == b'?' {
            !s.is_empty() && matches(&p[1..], &s[1..], memo)
        } else if p[0] == b'[' {
            if let Some(close) = p.iter().position(|&b| b == b']') {
                let class = &p[1..close];
                let negate = class.first() == Some(&b'!') || class.first() == Some(&b'^');
                let class = if negate { &class[1..] } else { class };
                let ok = !s.is_empty()
                    && class.iter().enumerate().any(|(index, &byte)| {
                        if byte == b'-'
                            && index > 0
                            && index + 1 < class.len()
                            && s[0] >= class[index - 1]
                            && s[0] <= class[index + 1]
                        {
                            true
                        } else {
                            s[0] == byte
                        }
                    }) == !negate;
                ok && matches(&p[close + 1..], &s[1..], memo)
            } else {
                !s.is_empty() && s[0] == p[0] && matches(&p[1..], &s[1..], memo)
            }
        } else {
            !s.is_empty() && p[0] == s[0] && matches(&p[1..], &s[1..], memo)
        };
        memo.insert((p.len(), s.len()), result);
        result
    }
    matches(pattern.as_bytes(), path.as_bytes(), &mut HashMap::new())
}

fn matches_any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|pattern| glob_match(pattern, path))
}

fn collect_all_files(
    root: &Path,
    max_files: usize,
) -> Result<(Vec<(String, PathBuf)>, bool), AppError> {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(current) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&current)
            .map_err(|error| {
                AppError::new(
                    ErrorCode::StitchFailed,
                    format!("failed to read directory: {error}"),
                )
            })?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                subdirs.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if out.len() >= max_files {
                truncated = true;
                break;
            }
            let rel = path
                .strip_prefix(root)
                .ok()
                .map(|rel| {
                    rel.components()
                        .filter_map(|component| match component {
                            std::path::Component::Normal(part) => {
                                Some(part.to_string_lossy().into_owned())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            out.push((rel, path));
        }
        if truncated {
            break;
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((out, truncated))
}

fn is_jomini_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("txt"))
        .unwrap_or(false)
}

// ----------------------------------------------------------------------
// stitch_mod_directory
// ----------------------------------------------------------------------

pub fn stitch_mod_directory(
    manager: &DocumentManager,
    args: &StitchModDirectoryArgs,
) -> Result<StitchManifest, AppError> {
    let dry_run = args.dry_run.unwrap_or(false);
    let started = timestamp();
    let source_root = "mod";
    let destination_root = "modded_vanilla";
    let source_cfg = manager.policy().root_by_name(source_root)?.clone();
    manager.policy().root_by_name(destination_root)?;
    ensure_root_writable(manager, destination_root)?;

    let include = args
        .include_globs
        .clone()
        .unwrap_or_else(|| vec!["**/*.txt".to_string()]);
    let exclude = args.exclude_globs.clone().unwrap_or_default();
    let max_files = args
        .max_files
        .unwrap_or(MAX_STITCH_FILES)
        .clamp(1, MAX_STITCH_FILES);
    let (files, truncated) = collect_all_files(&source_cfg.canonical, max_files)?;

    let mut manifest = StitchManifest {
        run_id: run_id(),
        timestamp: started.clone(),
        started_at: started,
        completed_at: String::new(),
        status: "completed".to_string(),
        dry_run,
        source_root: source_root.to_string(),
        destination_root: destination_root.to_string(),
        files: Vec::new(),
        summary: StitchSummary::default(),
        skipped: Vec::new(),
        errors: Vec::new(),
        ops: Vec::new(),
    };
    if truncated {
        manifest.skipped.push(serde_json::json!({
            "reason": "max_files_reached",
            "max_files": max_files,
        }));
    }

    for (rel, source_canonical) in files {
        if matches_any(&exclude, &rel) {
            continue;
        }
        let dest_rel = match mapping_destination(manager, source_root, destination_root, &rel) {
            Ok(rel) => rel,
            Err(error) => {
                manifest.errors.push(error_value(
                    ErrorCode::StitchFailed,
                    &error.message,
                    serde_json::json!({ "source_path": rel }),
                ));
                continue;
            }
        };
        if !is_jomini_extension(&rel) {
            let mut record = StitchFileRecord::new(&rel, &dest_rel, dry_run);
            record.status = "skipped".to_string();
            record.errors.push(error_value(
                ErrorCode::UnsupportedFileType,
                "file type is not supported by Jomini stitching",
                serde_json::json!({ "extension": Path::new(&rel).extension().map(|e| e.to_string_lossy().into_owned()) }),
            ));
            record.note = Some("unsupported file type".to_string());
            manifest.skipped.push(serde_json::json!({
                "source_path": rel,
                "reason": "UNSUPPORTED_FILE_TYPE",
            }));
            manifest.files.push(record);
            continue;
        }
        if !matches_any(&include, &rel) {
            continue;
        }

        let mut record = StitchFileRecord::new(&rel, &dest_rel, dry_run);
        let dest_resolved =
            match manager
                .policy()
                .resolve_new_in_root(destination_root, &dest_rel, false)
            {
                Ok(resolved) => resolved,
                Err(error) => {
                    record.status = "error".to_string();
                    record.errors.push(error_value(
                        error.code,
                        &error.message,
                        serde_json::json!({ "source_path": rel }),
                    ));
                    manifest.files.push(record);
                    continue;
                }
            };
        let dest_canonical = dest_resolved.canonical.clone();

        // Source bytes reuse the open in-memory document if present.
        let source_bytes = match manager.source_bytes_for_canonical(&source_canonical) {
            Ok((bytes, _, _, _)) => bytes,
            Err(error) => {
                record.status = "error".to_string();
                record.errors.push(error_value(
                    error.code,
                    &error.message,
                    serde_json::json!({ "source_path": rel }),
                ));
                manifest.files.push(record);
                continue;
            }
        };
        record.source_hash = Some(hash_hex(&hash_bytes(source_bytes.as_ref())));

        let mod_state = ParsedState::parse(source_bytes.clone());
        let mod_diags = build_diagnostics(&mod_state);
        if mod_diags.iter().any(|d| d.severity == "error") {
            let errors: Vec<_> = mod_diags
                .iter()
                .filter(|d| d.severity == "error")
                .cloned()
                .collect();
            record.status = "error".to_string();
            record.errors.push(error_value(
                ErrorCode::ParseError,
                "mod file contains syntax errors and was not stitched",
                serde_json::json!({ "errors": errors }),
            ));
            manifest.files.push(record);
            continue;
        }
        let entries = list_top_level_entries(&mod_state);

        if !dest_canonical.exists() {
            let parent_result = if dry_run {
                Ok(())
            } else if let Some(parent) = dest_canonical.parent().filter(|parent| !parent.exists()) {
                std::fs::create_dir_all(parent)
            } else {
                Ok(())
            };
            if let Err(error) = parent_result {
                record.status = "error".to_string();
                record.errors.push(error_value(
                    ErrorCode::WriteFailed,
                    &format!("failed to create parent directories: {error}"),
                    serde_json::json!({ "destination_path": dest_rel }),
                ));
                manifest.files.push(record);
                continue;
            }
            record.created_file = true;
            record.changed = true;
            for entry in &entries {
                record.added_entries.push(entry_label(
                    entry.key.as_deref().unwrap_or("#item"),
                    entry.occurrence,
                ));
            }
            record.destination_hash_after = Some(hash_hex(&hash_bytes(source_bytes.as_ref())));
            if dry_run {
                record.status = "would_create".to_string();
            } else {
                if let Err(error) =
                    write_and_sync(manager, &dest_canonical, None, source_bytes.as_ref())
                {
                    record.status = "error".to_string();
                    record.errors.push(error_value(
                        error.code,
                        &error.message,
                        serde_json::json!({ "destination_path": dest_rel }),
                    ));
                    manifest.files.push(record);
                    continue;
                }
                record.written = true;
                record.status = "created".to_string();
            }
            manifest.files.push(record);
            continue;
        }

        if is_open_dirty(manager, &dest_canonical) {
            record.status = "error".to_string();
            record.errors.push(error_value(
                ErrorCode::DocumentDirty,
                "destination document has unsaved changes",
                serde_json::json!({ "destination_path": dest_rel }),
            ));
            manifest.files.push(record);
            continue;
        }

        let disk_bytes =
            match read_file_limited(&dest_canonical, manager.config().max_file_size_bytes) {
                Ok(bytes) => bytes,
                Err(error) => {
                    record.status = "error".to_string();
                    record.errors.push(error_value(
                        error.code,
                        &error.message,
                        serde_json::json!({ "destination_path": dest_rel }),
                    ));
                    manifest.files.push(record);
                    continue;
                }
            };
        record.destination_hash_before = Some(hash_hex(&hash_bytes(&disk_bytes)));
        let old_state = ParsedState::parse(disk_bytes.clone());
        let old_diags = build_diagnostics(&old_state);
        let mut work = disk_bytes.clone();
        let mut changed = false;
        let mut mod_occurrences: HashMap<String, usize> = HashMap::new();

        for entry in &entries {
            let entry_bytes = entry_source_bytes(&mod_state, entry).to_vec();
            let state_now = ParsedState::parse(work.clone());
            match entry.key.as_deref() {
                Some(key) => {
                    let occ = *mod_occurrences.entry(key.to_string()).or_insert(0);
                    *mod_occurrences.get_mut(key).unwrap() += 1;
                    let label = entry_label(key, occ);
                    let matches = crate::entry_ops::top_level_by_key(&state_now, key);
                    if let Some(target) = matches.get(occ) {
                        let existing = &state_now.source[target.start..target.end];
                        if existing == entry_bytes.as_slice() {
                            record.unchanged_entries.push(label);
                        } else {
                            let mut out = Vec::with_capacity(work.len());
                            out.extend_from_slice(&work[..target.start]);
                            out.extend_from_slice(&entry_bytes);
                            out.extend_from_slice(&work[target.end..]);
                            work = out;
                            changed = true;
                            record.replaced_entries.push(label);
                        }
                    } else {
                        let (out, _, _) = append_entry(&work, &entry_bytes);
                        work = out;
                        changed = true;
                        record.added_entries.push(label);
                    }
                }
                None => {
                    // Top-level bare items are appended in source order.
                    let label = format!("#{}", entry.index);
                    let (out, _, _) = append_entry(&work, &entry_bytes);
                    work = out;
                    changed = true;
                    record.added_entries.push(label);
                }
            }
        }
        if changed {
            let new_state = ParsedState::parse(work.clone());
            let new_diags = build_diagnostics(&new_state);
            if introduces_new_errors(&old_diags, &new_diags) {
                let errors: Vec<_> = new_diags
                    .iter()
                    .filter(|d| d.severity == "error")
                    .cloned()
                    .collect();
                record.status = "error".to_string();
                record.errors.push(error_value(
                    ErrorCode::ValidationFailed,
                    "stitched result introduces syntax errors",
                    serde_json::json!({ "errors": errors }),
                ));
                manifest.files.push(record);
                continue;
            }
        }

        record.changed = changed;
        record.destination_hash_after = Some(hash_hex(&hash_bytes(&work)));
        if !changed {
            record.status = "unchanged".to_string();
            manifest.files.push(record);
            continue;
        }
        if dry_run {
            record.status = "would_update".to_string();
            manifest.files.push(record);
            continue;
        }
        let expected = hash_bytes(&disk_bytes);
        match write_and_sync(manager, &dest_canonical, Some(&expected), &work) {
            Ok(()) => {
                record.written = true;
                record.status = "updated".to_string();
            }
            Err(error) => {
                record.status = "error".to_string();
                record.errors.push(error_value(
                    error.code,
                    &error.message,
                    serde_json::json!({ "destination_path": dest_rel }),
                ));
            }
        }
        manifest.files.push(record);
    }

    manifest.completed_at = timestamp();
    manifest.recalculate();
    manager.record_stitch_manifest(manifest.clone());
    Ok(manifest)
}

pub fn get_stitch_status(
    manager: &DocumentManager,
    args: &GetStitchStatusArgs,
) -> Result<StitchManifest, AppError> {
    let runs = manager.stitch_runs();
    if runs.is_empty() {
        return Err(AppError::new(
            ErrorCode::StitchFailed,
            "no stitching run has been recorded yet",
        ));
    }
    if let Some(run_id) = args.run_id.as_deref().filter(|id| !id.trim().is_empty()) {
        runs.into_iter()
            .rev()
            .find(|manifest| manifest.run_id == run_id)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::StitchFailed,
                    format!("stitch run '{run_id}' was not found"),
                )
                .with_details(serde_json::json!({ "run_id": run_id }))
            })
    } else {
        Ok(runs.into_iter().last().unwrap())
    }
}
