//! Per-document state: parsed buffer, version, dirty tracking, backups and
//! save/reload/discard workflows.

use crate::document::cache::{CacheStats, ms_to_iso};
use crate::editor::operations::EditOperation;
use crate::editor::transactions::{
    ApplyResult, MAX_PENDING_TRANSACTIONS, PreparedTransaction, PreviewResult, TransactionInfo,
    build_transaction, format_timestamp,
};
use crate::filesystem::paths::{ResolvedPath, display_path};
use crate::filesystem::storage::{
    ContentHash, atomic_write_guarded, backup_file, hash_bytes, hash_hex,
};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::diagnostics::{Diagnostic, DiagnosticSummary, build_diagnostics, summarize};
use crate::parser::jomini::ParsedState;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Count logical lines in a byte buffer (empty buffer has zero lines).
pub fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    newlines + usize::from(!bytes.ends_with(b"\n"))
}

fn transaction_not_found(transaction_id: &str) -> AppError {
    AppError::new(
        ErrorCode::TransactionNotFound,
        format!("transaction '{transaction_id}' does not exist for this document"),
    )
    .with_details(serde_json::json!({ "transaction_id": transaction_id }))
}

/// Live state of one open document.
pub struct DocumentSession {
    pub document_id: String,
    /// Canonical filesystem path.
    pub path: PathBuf,
    /// Human-readable path used in JSON output.
    pub display_path: String,
    /// Most specific allowed root (canonical).
    pub root: PathBuf,
    /// Configured root name (`vanilla`, `mod`, `modded_vanilla`, ...).
    pub root_name: Option<String>,
    /// Forward-slash path relative to the root.
    pub relative_path: Option<String>,
    pub label: Option<String>,
    /// True when writes are refused (read-only root or requested read-only).
    pub read_only: bool,
    /// Whether the containing root is writable at all.
    pub writable: bool,
    pub state: ParsedState,
    pub version: u64,
    pub current_hash: ContentHash,
    pub dirty: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_summary: DiagnosticSummary,
    pub opened_at: DateTime<Utc>,
    pub last_modified_at: Option<DateTime<Utc>>,
    pub last_saved_at: Option<DateTime<Utc>>,
    pub last_synced_at: DateTime<Utc>,
    pub last_synced_source: Arc<[u8]>,
    /// Content originally loaded from disk when the document was opened or
    /// last reloaded. Never overwritten by in-memory edits.
    pub original_source: Arc<[u8]>,
    pub last_synced_hash: ContentHash,
    pub applied_edits: u64,
    pub transactions: HashMap<String, PreparedTransaction>,
    pub tx_seq: u64,
    pub estimated_memory_bytes: u64,
}

impl DocumentSession {
    pub fn new(
        document_id: String,
        resolved: ResolvedPath,
        state: ParsedState,
        requested_read_only: bool,
        now: DateTime<Utc>,
    ) -> Self {
        let current_hash = hash_bytes(state.source.as_ref());
        let diagnostics = build_diagnostics(&state);
        let diagnostics_summary = summarize(&diagnostics);
        let estimated_memory_bytes = state.estimated_memory_bytes();
        let read_only = !resolved.writable || requested_read_only;
        let last_synced_source = state.source.clone();
        let original_source = state.source.clone();
        Self {
            document_id,
            path: resolved.canonical,
            display_path: resolved.display_path,
            root: resolved.root,
            root_name: resolved.root_name,
            relative_path: resolved.relative_path,
            label: resolved.label,
            read_only,
            writable: resolved.writable,
            state,
            version: 1,
            current_hash,
            dirty: false,
            diagnostics,
            diagnostics_summary,
            opened_at: now,
            last_modified_at: None,
            last_saved_at: None,
            last_synced_at: now,
            last_synced_source,
            original_source,
            last_synced_hash: current_hash,
            applied_edits: 0,
            transactions: HashMap::new(),
            tx_seq: 0,
            estimated_memory_bytes,
        }
    }

    pub fn refresh_dirty(&mut self) {
        self.dirty = self.current_hash != self.last_synced_hash;
    }

    pub fn line_count(&self) -> usize {
        count_lines(self.state.source.as_ref())
    }

    pub fn size_bytes(&self) -> usize {
        self.state.source.len()
    }

    pub fn parse_status(&self) -> &'static str {
        if self.diagnostics_summary.errors == 0 {
            "ok"
        } else {
            "error"
        }
    }

    pub fn last_parse_error(&self) -> Option<String> {
        self.diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity == "error")
            .map(|diagnostic| diagnostic.message.clone())
    }

    pub fn top_level_entry_count(&self) -> usize {
        self.state.tree().ast().items().count()
    }

    /// Inspect the current on-disk version of the file without mutating the
    /// document.
    pub fn disk_state(&self) -> DiskState {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let hash = hash_bytes(&bytes);
                let modified = hash != self.last_synced_hash;
                DiskState {
                    exists: true,
                    content_hash: Some(hash_hex(&hash)),
                    modified,
                    stale: modified,
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DiskState {
                exists: false,
                content_hash: None,
                modified: true,
                stale: true,
            },
            Err(_) => DiskState {
                exists: false,
                content_hash: None,
                modified: true,
                stale: true,
            },
        }
    }

    /// Apply an exact source byte replacement in memory, reparse, validate and
    /// increment the document version.
    pub fn apply_source_replace(
        &mut self,
        start: usize,
        end: usize,
        replacement: &[u8],
        expected_version: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<SourceEditResult, AppError> {
        if self.read_only {
            return Err(self.read_only_error());
        }
        if let Some(expected) = expected_version
            && expected != self.version
        {
            return Err(AppError::new(
                ErrorCode::StaleSourceRange,
                format!(
                    "document '{}' is at version {} but the edit expected version {}",
                    self.document_id, self.version, expected
                ),
            )
            .with_details(serde_json::json!({
                "expected_version": expected,
                "current_version": self.version,
                "reason": "version_changed",
            }))
            .with_document_meta(&self.document_id, self.version, &self.display_path));
        }
        let len = self.state.source.len();
        if start > end || end > len {
            return Err(AppError::new(
                ErrorCode::InvalidSourceRange,
                format!(
                    "source range {start}..{end} is invalid for document '{}' of length {len}",
                    self.document_id
                ),
            )
            .with_details(serde_json::json!({
                "start": start,
                "end": end,
                "source_length": len,
            }))
            .with_document_meta(&self.document_id, self.version, &self.display_path));
        }
        let mut proposed = Vec::with_capacity(len - (end - start) + replacement.len());
        proposed.extend_from_slice(&self.state.source[..start]);
        proposed.extend_from_slice(replacement);
        proposed.extend_from_slice(&self.state.source[end..]);
        let changed = &self.state.source[start..end] != replacement;
        let proposed_hash = hash_bytes(&proposed);
        if !changed || proposed_hash == self.current_hash {
            return Ok(SourceEditResult {
                document_id: self.document_id.clone(),
                previous_version: self.version,
                version: self.version,
                start,
                end,
                replacement_length: replacement.len(),
                changed: false,
                dirty: self.dirty,
                content_hash: hash_hex(&self.current_hash),
                diagnostics_summary: self.diagnostics_summary,
                parse_status: self.parse_status().to_string(),
            });
        }
        let proposed_state = ParsedState::parse(proposed);
        let diagnostics = build_diagnostics(&proposed_state);
        let summary = summarize(&diagnostics);
        if crate::parser::diagnostics::introduces_new_errors(&self.diagnostics, &diagnostics) {
            let errors: Vec<Diagnostic> = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == "error")
                .cloned()
                .collect();
            let first = errors
                .first()
                .map(|diagnostic| diagnostic.message.clone())
                .unwrap_or_else(|| "the edited source contains syntax errors".to_string());
            return Err(AppError::new(
                ErrorCode::ValidationFailed,
                format!("the edit introduces syntax errors and was not applied: {first}"),
            )
            .with_details(serde_json::json!({
                "diagnostics_summary": summary,
                "errors": errors,
            }))
            .with_document_meta(&self.document_id, self.version, &self.display_path));
        }
        let previous_version = self.version;
        self.state = proposed_state;
        self.current_hash = proposed_hash;
        self.diagnostics = diagnostics;
        self.diagnostics_summary = summary;
        self.version += 1;
        self.applied_edits += 1;
        self.last_modified_at = Some(now);
        self.estimated_memory_bytes = self.state.estimated_memory_bytes();
        self.refresh_dirty();
        Ok(SourceEditResult {
            document_id: self.document_id.clone(),
            previous_version,
            version: self.version,
            start,
            end,
            replacement_length: replacement.len(),
            changed: true,
            dirty: self.dirty,
            content_hash: hash_hex(&self.current_hash),
            diagnostics_summary: self.diagnostics_summary,
            parse_status: self.parse_status().to_string(),
        })
    }

    pub fn read_only_error(&self) -> AppError {
        let reason = if !self.writable {
            "the containing allowed directory is read-only"
        } else {
            "the document was opened read-only"
        };
        AppError::new(
            ErrorCode::ReadOnlyPath,
            format!(
                "document '{}' ({}) is read-only: {reason}",
                self.document_id, self.display_path
            ),
        )
        .with_details(serde_json::json!({
            "read_only": true,
            "writable": self.writable,
        }))
        .with_document_meta(&self.document_id, self.version, &self.display_path)
    }

    /// Prepare an edit transaction against the current state, pruning stale
    /// transactions and enforcing the pending-transaction cap.
    pub fn prepare_transaction(
        &mut self,
        operations: Vec<EditOperation>,
        now: DateTime<Utc>,
    ) -> Result<PreparedTransaction, AppError> {
        let current_version = self.version;
        let current_hash = self.current_hash;
        self.transactions
            .retain(|_, tx| !tx.is_stale(current_version, &current_hash));
        if self.transactions.len() >= MAX_PENDING_TRANSACTIONS {
            let mut oldest: Vec<(u64, String)> = self
                .transactions
                .values()
                .map(|tx| (tx.seq, tx.transaction_id.clone()))
                .collect();
            oldest.sort_by_key(|(seq, _)| *seq);
            let remove_count = self.transactions.len() + 1 - MAX_PENDING_TRANSACTIONS;
            for (_, id) in oldest.into_iter().take(remove_count) {
                self.transactions.remove(&id);
            }
        }
        self.tx_seq += 1;
        let seq = self.tx_seq;
        let transaction_id = format!("tx-{seq}");
        let tx = build_transaction(
            &self.document_id,
            &transaction_id,
            seq,
            &self.state,
            self.version,
            self.current_hash,
            &self.diagnostics,
            operations,
            now,
        )?;
        self.transactions.insert(transaction_id, tx.clone());
        Ok(tx)
    }

    pub fn transaction(&self, transaction_id: &str) -> Result<&PreparedTransaction, AppError> {
        self.transactions
            .get(transaction_id)
            .ok_or_else(|| transaction_not_found(transaction_id))
    }

    pub fn preview_transaction(
        &self,
        transaction_id: &str,
        context_lines: usize,
    ) -> Result<PreviewResult, AppError> {
        let tx = self.transaction(transaction_id)?;
        tx.preview_defaults(
            self.state.source.as_ref(),
            self.version,
            &self.current_hash,
            &self.display_path,
            context_lines,
        )
    }

    /// Apply a prepared transaction to memory only. Every accepted apply
    /// reparses the proposed source and increments the document version.
    pub fn apply_transaction(
        &mut self,
        transaction_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ApplyResult, AppError> {
        let tx = self.transaction(transaction_id)?.clone();
        if tx.is_stale(self.version, &self.current_hash) {
            return Err(tx.stale_error(self.version, &self.current_hash));
        }

        // Reparse the proposed source at apply time. New syntax errors are
        // rejected without mutating the live document.
        let proposed_state = ParsedState::parse(tx.proposed_source.clone());
        let diagnostics = build_diagnostics(&proposed_state);
        let summary = summarize(&diagnostics);
        let new_errors =
            crate::parser::diagnostics::introduces_new_errors(&self.diagnostics, &diagnostics);
        if new_errors {
            let errors: Vec<Diagnostic> = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == "error")
                .cloned()
                .collect();
            let first_message = errors
                .first()
                .map(|diagnostic| diagnostic.message.clone())
                .unwrap_or_else(|| "the proposed source contains syntax errors".to_string());
            return Err(AppError::new(
                ErrorCode::SyntaxError,
                format!(
                    "transaction '{}' introduces syntax errors and was not applied: {first_message}",
                    transaction_id
                ),
            )
            .with_details(serde_json::json!({
                "transaction_id": transaction_id,
                "diagnostics_summary": summary,
                "errors": errors,
                "hint": "fix the edit operations and prepare a new transaction",
            })));
        }

        let previous_version = self.version;
        let before_hash = self.current_hash;
        let changed = before_hash != tx.proposed_hash;
        self.state = proposed_state;
        self.current_hash = tx.proposed_hash;
        self.diagnostics = diagnostics;
        self.diagnostics_summary = summary;
        self.version += 1;
        self.applied_edits += 1;
        self.last_modified_at = Some(now);
        self.estimated_memory_bytes = self.state.estimated_memory_bytes();
        self.refresh_dirty();

        let applied_version = self.version;
        let dirty = self.dirty;
        if let Some(stored) = self.transactions.get_mut(transaction_id) {
            stored.applied = true;
            stored.applied_version = Some(applied_version);
            stored.applied_at = Some(now);
        }
        Ok(ApplyResult {
            transaction_id: tx.transaction_id.clone(),
            document_id: self.document_id.clone(),
            previous_version,
            base_version: tx.base_version,
            applied_version,
            changed,
            dirty,
            diagnostics_summary: summary,
            introduces_errors: false,
            applied_to_disk: false,
        })
    }

    pub fn save(&mut self, now: DateTime<Utc>) -> Result<SaveResult, AppError> {
        if self.read_only {
            return Err(self.read_only_error());
        }
        if !self.dirty {
            return Ok(SaveResult {
                document_id: self.document_id.clone(),
                saved: false,
                reason: Some("no_changes".to_string()),
                path: self.display_path.clone(),
                version: self.version,
                dirty: false,
                bytes_written: 0,
                backup_path: None,
                content_hash: hash_hex(&self.current_hash),
            });
        }

        // Detect external modifications before writing anything.
        let disk_bytes = match std::fs::read(&self.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(AppError::io(format!(
                    "failed to re-read '{}' before saving: {error}",
                    self.display_path
                ))
                .with_document_meta(
                    &self.document_id,
                    self.version,
                    &self.display_path,
                ));
            }
        };
        let actual_hash = disk_bytes.as_ref().map(|bytes| hash_bytes(bytes));
        if actual_hash != Some(self.last_synced_hash) {
            let message = if actual_hash.is_none() {
                format!(
                    "file '{}' was deleted on disk since it was opened; the save was aborted",
                    self.display_path
                )
            } else {
                format!(
                    "file '{}' was modified on disk since it was opened; the save was aborted",
                    self.display_path
                )
            };
            return Err(AppError::new(ErrorCode::ExternalModification, message)
                .with_details(serde_json::json!({
                    "path": self.display_path,
                    "expected_hash": hash_hex(&self.last_synced_hash),
                    "actual_disk_hash": actual_hash.as_ref().map(hash_hex),
                }))
                .with_document_meta(&self.document_id, self.version, &self.display_path));
        }

        // Back up the existing file before replacing it.
        let backup = backup_file(&self.path).map_err(|error| {
            error.with_document_meta(&self.document_id, self.version, &self.display_path)
        })?;
        let backup_display = backup.as_ref().map(|path| display_path(path));

        atomic_write_guarded(
            &self.path,
            self.state.source.as_ref(),
            Some(&self.last_synced_hash),
        )
        .map_err(|error| {
            error.with_document_meta(&self.document_id, self.version, &self.display_path)
        })?;

        self.last_synced_source = self.state.source.clone();
        self.last_synced_hash = self.current_hash;
        self.last_saved_at = Some(now);
        self.last_synced_at = now;
        self.refresh_dirty();
        Ok(SaveResult {
            document_id: self.document_id.clone(),
            saved: true,
            reason: None,
            path: self.display_path.clone(),
            version: self.version,
            dirty: self.dirty,
            bytes_written: self.state.source.len() as u64,
            backup_path: backup_display,
            content_hash: hash_hex(&self.current_hash),
        })
    }

    /// Replace the in-memory state after a reload from disk. The version is
    /// incremented; pending transactions become stale.
    pub fn reload_with(&mut self, state: ParsedState, now: DateTime<Utc>) -> ReloadResult {
        let previous_version = self.version;
        let was_dirty = self.dirty;
        self.current_hash = hash_bytes(state.source.as_ref());
        self.state = state;
        self.last_synced_source = self.state.source.clone();
        self.original_source = self.state.source.clone();
        self.last_synced_hash = self.current_hash;
        self.version += 1;
        self.dirty = false;
        self.diagnostics = build_diagnostics(&self.state);
        self.diagnostics_summary = summarize(&self.diagnostics);
        self.last_modified_at = None;
        self.last_synced_at = now;
        self.estimated_memory_bytes = self.state.estimated_memory_bytes();
        ReloadResult {
            document_id: self.document_id.clone(),
            path: self.display_path.clone(),
            version: self.version,
            previous_version,
            discarded_unsaved_changes: was_dirty,
            size_bytes: self.size_bytes(),
            content_hash: hash_hex(&self.current_hash),
            diagnostics: self.diagnostics.clone(),
            diagnostics_summary: self.diagnostics_summary,
            line_count: self.line_count(),
        }
    }

    /// Revert unsaved changes to the last synced source. Increments version.
    pub fn discard_changes(&mut self) -> Result<DiscardResult, AppError> {
        if !self.dirty {
            return Err(AppError::new(
                ErrorCode::DocumentNotDirty,
                format!("document '{}' has no unsaved changes", self.document_id),
            )
            .with_details(serde_json::json!({ "dirty": false }))
            .with_document_meta(&self.document_id, self.version, &self.display_path));
        }
        let previous_version = self.version;
        self.state = ParsedState::parse(self.last_synced_source.clone());
        self.current_hash = self.last_synced_hash;
        self.version += 1;
        self.refresh_dirty();
        self.diagnostics = build_diagnostics(&self.state);
        self.diagnostics_summary = summarize(&self.diagnostics);
        self.last_modified_at = None;
        self.estimated_memory_bytes = self.state.estimated_memory_bytes();
        Ok(DiscardResult {
            document_id: self.document_id.clone(),
            path: self.display_path.clone(),
            version: self.version,
            previous_version,
            discarded_unsaved_changes: true,
            diagnostics_summary: self.diagnostics_summary,
        })
    }

    pub fn pending_transactions(&self) -> Vec<TransactionInfo> {
        let mut txs: Vec<&PreparedTransaction> = self.transactions.values().collect();
        txs.sort_by_key(|tx| tx.seq);
        txs.into_iter()
            .map(|tx| tx.info(self.version, &self.current_hash))
            .collect()
    }

    pub fn status(&self, cache: CacheStats, last_accessed_ms: u64) -> DocumentStatus {
        let disk = self.disk_state();
        let root_display = self
            .root_name
            .clone()
            .unwrap_or_else(|| display_path(&self.root));
        DocumentStatus {
            document_id: self.document_id.clone(),
            path: self.display_path.clone(),
            version: self.version,
            dirty: self.dirty,
            read_only: self.read_only,
            writable: self.writable,
            root: root_display,
            root_name: self.root_name.clone(),
            root_absolute: display_path(&self.root),
            relative_path: self.relative_path.clone(),
            label: self.label.clone(),
            open: true,
            stale: disk.stale,
            disk_exists: disk.exists,
            disk_content_hash: disk.content_hash.clone(),
            last_known_disk_hash: hash_hex(&self.last_synced_hash),
            original_content_hash: hash_hex(&hash_bytes(self.original_source.as_ref())),
            original_source_hash: hash_hex(&hash_bytes(self.original_source.as_ref())),
            parse_status: self.parse_status().to_string(),
            parse_error: self.last_parse_error(),
            last_parse_error: self.last_parse_error(),
            top_level_entry_count: self.top_level_entry_count(),
            size_bytes: self.size_bytes(),
            line_count: self.line_count(),
            current_hash: hash_hex(&self.current_hash),
            current_source_hash: hash_hex(&self.current_hash),
            last_synced_hash: hash_hex(&self.last_synced_hash),
            opened_at: format_timestamp(&self.opened_at),
            last_accessed_at: ms_to_iso(last_accessed_ms),
            last_modified_at: self.last_modified_at.as_ref().map(format_timestamp),
            last_saved_at: self.last_saved_at.as_ref().map(format_timestamp),
            last_synced_at: format_timestamp(&self.last_synced_at),
            applied_edits: self.applied_edits,
            diagnostics: self.diagnostics_summary,
            pending_transactions: self.pending_transactions(),
            cache,
        }
    }

    pub fn open_result(&self, already_open: bool) -> OpenDocumentResult {
        OpenDocumentResult {
            document_id: self.document_id.clone(),
            path: self.display_path.clone(),
            version: self.version,
            size_bytes: self.size_bytes(),
            line_count: self.line_count(),
            content_hash: hash_hex(&self.current_hash),
            valid: self.diagnostics_summary.errors == 0,
            parse_status: self.parse_status().to_string(),
            parse_error: self.last_parse_error(),
            last_parse_error: self.last_parse_error(),
            top_level_entry_count: self.top_level_entry_count(),
            diagnostics: self.diagnostics.clone(),
            diagnostics_summary: self.diagnostics_summary,
            already_open,
            read_only: self.read_only,
            writable: self.writable,
            root: self
                .root_name
                .clone()
                .unwrap_or_else(|| display_path(&self.root)),
            root_name: self.root_name.clone(),
            root_absolute: display_path(&self.root),
            relative_path: self.relative_path.clone(),
            label: self.label.clone(),
        }
    }
}

/// Snapshot of the on-disk state compared with the last synced version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskState {
    pub exists: bool,
    pub content_hash: Option<String>,
    pub modified: bool,
    pub stale: bool,
}

/// Result of an exact source-range edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceEditResult {
    pub document_id: String,
    pub previous_version: u64,
    pub version: u64,
    pub start: usize,
    pub end: usize,
    pub replacement_length: usize,
    pub changed: bool,
    pub dirty: bool,
    pub content_hash: String,
    pub diagnostics_summary: DiagnosticSummary,
    pub parse_status: String,
}

/// Result returned by `open_document`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenDocumentResult {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub size_bytes: usize,
    pub line_count: usize,
    pub content_hash: String,
    pub valid: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_summary: DiagnosticSummary,
    pub already_open: bool,
    pub read_only: bool,
    pub writable: bool,
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_name: Option<String>,
    pub root_absolute: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    pub parse_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_parse_error: Option<String>,
    pub top_level_entry_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Result returned by `save_document`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveResult {
    pub document_id: String,
    pub saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub path: String,
    pub version: u64,
    pub dirty: bool,
    pub bytes_written: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub content_hash: String,
}

/// Result returned by `reload_document`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReloadResult {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub previous_version: u64,
    pub discarded_unsaved_changes: bool,
    pub size_bytes: usize,
    pub content_hash: String,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_summary: DiagnosticSummary,
    pub line_count: usize,
}

/// Result returned by `discard_changes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscardResult {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub previous_version: u64,
    pub discarded_unsaved_changes: bool,
    pub diagnostics_summary: DiagnosticSummary,
}

/// Result returned by `close_document`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloseResult {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub was_dirty: bool,
    pub discarded_unsaved_changes: bool,
}

/// Complete document status returned by `get_document_status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentStatus {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub dirty: bool,
    pub read_only: bool,
    pub writable: bool,
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_name: Option<String>,
    pub root_absolute: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub open: bool,
    pub stale: bool,
    pub disk_exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_content_hash: Option<String>,
    pub last_known_disk_hash: String,
    pub original_content_hash: String,
    pub original_source_hash: String,
    pub parse_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_parse_error: Option<String>,
    pub top_level_entry_count: usize,
    pub size_bytes: usize,
    pub line_count: usize,
    pub current_hash: String,
    pub current_source_hash: String,
    pub last_synced_hash: String,
    pub opened_at: String,
    pub last_accessed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_saved_at: Option<String>,
    pub last_synced_at: String,
    pub applied_edits: u64,
    pub diagnostics: DiagnosticSummary,
    pub pending_transactions: Vec<TransactionInfo>,
    pub cache: CacheStats,
}

/// Warning about a dirty document at shutdown or cache inspection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirtyDocumentWarning {
    pub document_id: String,
    pub path: String,
    pub version: u64,
    pub dirty: bool,
    pub estimated_bytes: u64,
}

/// Source bytes plus cached-document metadata used by search/validation.
#[derive(Debug, Clone)]
pub struct CachedSource {
    pub document_id: Option<String>,
    pub version: Option<u64>,
    pub path: String,
    pub source: Arc<[u8]>,
    pub dirty: bool,
}
