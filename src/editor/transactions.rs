//! Prepared edit transactions: building, staleness checks and status views.

use crate::editor::diff::{DEFAULT_MAX_DIFF_CHARS, DiffData, unified_diff};
use crate::editor::operations::{EditOperation, apply_operations};
use crate::filesystem::storage::{ContentHash, hash_bytes, hash_hex};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::diagnostics::{
    Diagnostic, DiagnosticSummary, build_diagnostics, introduces_new_errors, summarize,
};
use crate::parser::jomini::ParsedState;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Maximum number of pending transactions kept per document.
pub const MAX_PENDING_TRANSACTIONS: usize = 128;

/// Format a UTC instant for JSON output.
pub fn format_timestamp(value: &DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A prepared (not yet applied) edit transaction owned by a document session.
#[derive(Debug, Clone)]
pub struct PreparedTransaction {
    /// Monotonic per-document sequence, used for pruning and ordering only.
    pub seq: u64,
    pub transaction_id: String,
    pub document_id: String,
    pub base_version: u64,
    pub base_hash: ContentHash,
    pub operations: Vec<EditOperation>,
    pub proposed_source: Arc<[u8]>,
    pub proposed_hash: ContentHash,
    pub diagnostics: Vec<Diagnostic>,
    pub summary: DiagnosticSummary,
    pub introduces_errors: bool,
    pub created_at: DateTime<Utc>,
    pub applied: bool,
    pub applied_version: Option<u64>,
    pub applied_at: Option<DateTime<Utc>>,
    pub is_noop: bool,
}

impl PreparedTransaction {
    /// Whether this transaction cannot be applied to the given document state.
    pub fn is_stale(&self, current_version: u64, current_hash: &ContentHash) -> bool {
        self.stale_reason(current_version, current_hash).is_some()
    }

    /// Machine-readable reason why the transaction is stale, if it is.
    pub fn stale_reason(
        &self,
        current_version: u64,
        current_hash: &ContentHash,
    ) -> Option<&'static str> {
        if self.applied {
            Some("already_applied")
        } else if self.base_version != current_version {
            Some("version_changed")
        } else if self.base_hash != *current_hash {
            Some("content_changed")
        } else {
            None
        }
    }

    pub fn stale_error(&self, current_version: u64, current_hash: &ContentHash) -> AppError {
        let reason = self
            .stale_reason(current_version, current_hash)
            .unwrap_or("version_changed");
        let message = match reason {
            "already_applied" => format!(
                "transaction '{}' was already applied (at document version {:?})",
                self.transaction_id, self.applied_version
            ),
            "content_changed" => format!(
                "transaction '{}' was prepared against different document content; prepare a new edit",
                self.transaction_id
            ),
            _ => format!(
                "transaction '{}' was prepared for document version {} but the document is now at version {}; prepare a new edit",
                self.transaction_id, self.base_version, current_version
            ),
        };
        AppError::new(ErrorCode::TransactionStale, message).with_details(serde_json::json!({
            "transaction_id": self.transaction_id,
            "base_version": self.base_version,
            "current_version": current_version,
            "reason": reason,
        }))
    }

    pub fn info(&self, current_version: u64, current_hash: &ContentHash) -> TransactionInfo {
        let reason = self.stale_reason(current_version, current_hash);
        TransactionInfo {
            transaction_id: self.transaction_id.clone(),
            base_version: self.base_version,
            current_version,
            applied: self.applied,
            applied_version: self.applied_version,
            stale: reason.is_some(),
            stale_reason: reason.map(str::to_string),
            operation_count: self.operations.len(),
            is_noop: self.is_noop,
            introduces_errors: self.introduces_errors,
            created_at: format_timestamp(&self.created_at),
        }
    }

    fn preview_header(&self) -> PreparedEditResult {
        PreparedEditResult {
            transaction_id: self.transaction_id.clone(),
            document_id: self.document_id.clone(),
            base_version: self.base_version,
            operation_count: self.operations.len(),
            proposed_hash: hash_hex(&self.proposed_hash),
            changed: !self.is_noop,
            is_noop: self.is_noop,
            diagnostics: self.diagnostics.clone(),
            diagnostics_summary: self.summary,
            introduces_errors: self.introduces_errors,
            created_at: format_timestamp(&self.created_at),
        }
    }
}

/// Serializable summary of a pending transaction shown in document status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionInfo {
    pub transaction_id: String,
    pub base_version: u64,
    pub current_version: u64,
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_version: Option<u64>,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    pub operation_count: usize,
    pub is_noop: bool,
    pub introduces_errors: bool,
    pub created_at: String,
}

/// Result returned by `prepare_edit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedEditResult {
    pub transaction_id: String,
    pub document_id: String,
    pub base_version: u64,
    pub operation_count: usize,
    pub proposed_hash: String,
    pub changed: bool,
    pub is_noop: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_summary: DiagnosticSummary,
    pub introduces_errors: bool,
    pub created_at: String,
}

impl From<&PreparedTransaction> for PreparedEditResult {
    fn from(tx: &PreparedTransaction) -> Self {
        tx.preview_header()
    }
}

/// Result returned by `preview_edit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewResult {
    pub transaction_id: String,
    pub document_id: String,
    pub base_version: u64,
    pub current_version: u64,
    pub operation_count: usize,
    pub changed: bool,
    pub is_noop: bool,
    pub diff: DiffData,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_summary: DiagnosticSummary,
    pub introduces_errors: bool,
    pub applied_to_disk: bool,
    pub applied_to_memory: bool,
}

impl PreparedTransaction {
    /// Build a preview of this transaction against the current document state.
    pub fn preview(
        &self,
        current_source: &[u8],
        current_version: u64,
        current_hash: &ContentHash,
        display_path: &str,
        context_lines: usize,
        max_diff_chars: usize,
    ) -> Result<PreviewResult, AppError> {
        if let Some(reason) = self.stale_reason(current_version, current_hash) {
            let _ = reason;
            return Err(self.stale_error(current_version, current_hash));
        }
        let diff = unified_diff(
            current_source,
            &self.proposed_source,
            display_path,
            context_lines,
            max_diff_chars.max(1),
        );
        Ok(PreviewResult {
            transaction_id: self.transaction_id.clone(),
            document_id: self.document_id.clone(),
            base_version: self.base_version,
            current_version,
            operation_count: self.operations.len(),
            changed: !self.is_noop,
            is_noop: self.is_noop,
            diff,
            diagnostics: self.diagnostics.clone(),
            diagnostics_summary: self.summary,
            introduces_errors: self.introduces_errors,
            applied_to_disk: false,
            applied_to_memory: false,
        })
    }

    pub fn preview_defaults(
        &self,
        current_source: &[u8],
        current_version: u64,
        current_hash: &ContentHash,
        display_path: &str,
        context_lines: usize,
    ) -> Result<PreviewResult, AppError> {
        self.preview(
            current_source,
            current_version,
            current_hash,
            display_path,
            context_lines,
            DEFAULT_MAX_DIFF_CHARS,
        )
    }

    /// Diagnostics that are syntax errors in the proposed source.
    pub fn error_diagnostics(&self) -> Vec<Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == "error")
            .cloned()
            .collect()
    }
}

/// Apply a sequence of operations to `base` and collect the proposed state and
/// diagnostics without touching any live document.
#[allow(clippy::too_many_arguments)]
pub fn build_transaction(
    document_id: &str,
    transaction_id: &str,
    seq: u64,
    base: &ParsedState,
    base_version: u64,
    base_hash: ContentHash,
    base_diagnostics: &[Diagnostic],
    operations: Vec<EditOperation>,
    now: DateTime<Utc>,
) -> Result<PreparedTransaction, AppError> {
    let proposed = apply_operations(base.source.as_ref(), &operations)?;
    let proposed_hash = hash_bytes(&proposed);
    let proposed_source: Arc<[u8]> = Arc::from(proposed.into_boxed_slice());
    let proposed_state = ParsedState::parse(proposed_source.clone());
    let diagnostics = build_diagnostics(&proposed_state);
    let summary = summarize(&diagnostics);
    let introduces_errors = introduces_new_errors(base_diagnostics, &diagnostics);
    let is_noop = proposed_hash == base_hash;
    Ok(PreparedTransaction {
        seq,
        transaction_id: transaction_id.to_string(),
        document_id: document_id.to_string(),
        base_version,
        base_hash,
        operations,
        proposed_source,
        proposed_hash,
        diagnostics,
        summary,
        introduces_errors,
        created_at: now,
        applied: false,
        applied_version: None,
        applied_at: None,
        is_noop,
    })
}

/// Result returned by `apply_edit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyResult {
    pub transaction_id: String,
    pub document_id: String,
    pub previous_version: u64,
    pub base_version: u64,
    pub applied_version: u64,
    pub changed: bool,
    pub dirty: bool,
    pub diagnostics_summary: DiagnosticSummary,
    pub introduces_errors: bool,
    pub applied_to_disk: bool,
}
