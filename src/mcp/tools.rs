//! Argument schemas and pure handler functions for all 24 MCP tools.
//!
//! Every function has the same shape: `(&DocumentManager, &Args) -> ToolResponse`.
//! MCP transport methods in [`crate::mcp`] are thin wrappers around these
//! functions, and tests can call them directly without speaking JSON-RPC.

use crate::document::manager::DocumentManager;
use crate::editor::operations::EditOperation;
use crate::inspector::{
    CompareEntriesArgs, FindKeyArgs, GetFileOutlineArgs, GetSourceRangeArgs, InspectBlockArgs,
    InspectEntryArgs, ListFieldsArgs,
};
use crate::mcp::ToolResponse;
use crate::search::{
    FindEntryReferencesArgs, GetEntryContextArgs, ScopeInfo, SearchScriptArgs, UsageSearchArgs,
};
use crate::validator::{ParseFileArgs, ValidateModFilesArgs, ValidateSyntaxArgs};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// ----------------------------------------------------------------------
// Argument types for the document lifecycle and editing tools
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct OpenDocumentArgs {
    /// Path to a CK3 script file inside an allowed directory.
    pub path: String,
    /// Open as read-only even when the containing root is writable (default false).
    #[serde(default)]
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CloseDocumentArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Explicitly allow closing a dirty document and losing unsaved changes (default false).
    #[serde(default)]
    pub discard_unsaved: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ReloadDocumentArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Explicitly allow reloading a dirty document and losing unsaved changes (default false).
    #[serde(default)]
    pub discard_unsaved: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetDocumentStatusArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct PrepareEditArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Ordered edit operations; each operation runs against the result of the previous one.
    pub operations: Vec<EditOperation>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct PreviewEditArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Transaction identifier returned by `prepare_edit`.
    pub transaction_id: String,
    /// Context lines around each diff hunk (default 3, max 20).
    #[serde(default)]
    pub context_lines: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ApplyEditArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Transaction identifier returned by `prepare_edit`.
    pub transaction_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SaveDocumentArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DiscardChangesArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Must be `true` to confirm discarding unsaved changes.
    #[serde(default)]
    pub confirm: Option<bool>,
}

// ----------------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------------

/// Fill in `version` and `path` from the live session status when a tool's
/// own payload does not carry them. Failure to look up the status is ignored:
/// the tool call itself already succeeded.
fn with_status_meta(
    mut response: ToolResponse,
    manager: &DocumentManager,
    document_id: &str,
) -> ToolResponse {
    if response.success
        && (response.version.is_none() || response.path.is_none())
        && let Ok(status) = manager.get_document_status(document_id)
    {
        if response.version.is_none() {
            response.version = Some(status.version);
        }
        if response.path.is_none() {
            response.path = Some(status.path);
        }
    }
    response
}

fn scope_description(info: &ScopeInfo) -> String {
    match info.kind.as_str() {
        "document" => format!(
            "document '{}'",
            info.document_id.as_deref().unwrap_or("unknown")
        ),
        "path" => format!("file '{}'", info.path.as_deref().unwrap_or("unknown")),
        "directory" => format!(
            "directory '{}'",
            info.directory.as_deref().unwrap_or("unknown")
        ),
        other => other.to_string(),
    }
}

fn with_scope_meta(response: ToolResponse, info: &ScopeInfo) -> ToolResponse {
    let mut response = response;
    if response.document_id.is_none() {
        response.document_id = info.document_id.clone();
    }
    if response.path.is_none() {
        response.path = info.path.clone().or_else(|| info.directory.clone());
    }
    response
}

fn truncation_note(returned: usize, total: usize, truncated: bool) -> String {
    if truncated {
        format!(" (returned first {returned} of {total})")
    } else {
        String::new()
    }
}

// ----------------------------------------------------------------------
// Document lifecycle tools
// ----------------------------------------------------------------------

pub fn open_document(manager: &DocumentManager, args: &OpenDocumentArgs) -> ToolResponse {
    match manager.open_document(&args.path, args.read_only) {
        Ok(result) => {
            let message = if result.already_open {
                format!(
                    "document '{}' is already open at version {} (existing session reused)",
                    result.document_id, result.version
                )
            } else if result.valid {
                format!(
                    "opened document '{}' at version {} ({} lines, {})",
                    result.document_id, result.version, result.line_count, result.path
                )
            } else {
                format!(
                    "opened document '{}' at version {} with {} syntax error(s) and {} warning(s); see data.diagnostics",
                    result.document_id,
                    result.version,
                    result.diagnostics_summary.errors,
                    result.diagnostics_summary.warnings
                )
            };
            ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.version)
                .path(result.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn close_document(manager: &DocumentManager, args: &CloseDocumentArgs) -> ToolResponse {
    let discard = args.discard_unsaved.unwrap_or(false);
    match manager.close_document(&args.document_id, discard) {
        Ok(result) => {
            let message = if result.discarded_unsaved_changes {
                format!(
                    "closed document '{}' and discarded its unsaved changes",
                    result.document_id
                )
            } else {
                format!("closed document '{}'", result.document_id)
            };
            ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.version)
                .path(result.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn reload_document(manager: &DocumentManager, args: &ReloadDocumentArgs) -> ToolResponse {
    let discard = args.discard_unsaved.unwrap_or(false);
    match manager.reload_document(&args.document_id, discard) {
        Ok(result) => {
            let message = if result.discarded_unsaved_changes {
                format!(
                    "reloaded document '{}' from disk at version {}, discarding unsaved changes",
                    result.document_id, result.version
                )
            } else {
                format!(
                    "reloaded document '{}' from disk at version {}",
                    result.document_id, result.version
                )
            };
            ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.version)
                .path(result.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn get_document_status(
    manager: &DocumentManager,
    args: &GetDocumentStatusArgs,
) -> ToolResponse {
    match manager.get_document_status(&args.document_id) {
        Ok(status) => {
            let message = format!(
                "document '{}' is at version {} (dirty={}, read_only={}, pending_transactions={})",
                status.document_id,
                status.version,
                status.dirty,
                status.read_only,
                status.pending_transactions.len()
            );
            ToolResponse::success(message)
                .data(&status)
                .document_id(status.document_id.clone())
                .version(status.version)
                .path(status.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Parsing and validation tools
// ----------------------------------------------------------------------

pub fn parse_file(manager: &DocumentManager, args: &ParseFileArgs) -> ToolResponse {
    match crate::validator::parse_file(manager, args) {
        Ok(data) => {
            let message = if data.valid {
                format!(
                    "parsed '{}' ({} bytes, {} lines): no syntax errors, {} warning(s)",
                    data.path, data.size_bytes, data.line_count, data.summary.warnings
                )
            } else {
                format!(
                    "parsed '{}' ({} bytes, {} lines): {} syntax error(s), {} warning(s)",
                    data.path,
                    data.size_bytes,
                    data.line_count,
                    data.summary.errors,
                    data.summary.warnings
                )
            };
            ToolResponse::success(message)
                .data(&data)
                .path(data.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn validate_syntax(manager: &DocumentManager, args: &ValidateSyntaxArgs) -> ToolResponse {
    match crate::validator::validate_syntax(manager, args) {
        Ok(data) => {
            let scope = match data.source.kind.as_str() {
                "document" => format!(
                    "document '{}'",
                    data.source.document_id.as_deref().unwrap_or("unknown")
                ),
                "file" => format!("file '{}'", data.source.path),
                other => format!("{other} '{}'", data.source.path),
            };
            let message = if data.valid {
                format!(
                    "syntax is valid for {scope}: 0 errors, {} warning(s)",
                    data.summary.warnings
                )
            } else {
                format!(
                    "syntax errors found in {scope}: {} error(s), {} warning(s){}",
                    data.summary.errors,
                    data.summary.warnings,
                    if data.closing_edit.is_some() {
                        "; a closing_edit is suggested"
                    } else {
                        ""
                    }
                )
            };
            let mut response = ToolResponse::success(message).data(&data);
            if let Some(document_id) = data.source.document_id.clone() {
                response = response.document_id(document_id);
            }
            if let Some(version) = data.source.version {
                response = response.version(version);
            }
            response = response.path(data.source.path.clone());
            response
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn validate_mod_files(manager: &DocumentManager, args: &ValidateModFilesArgs) -> ToolResponse {
    match crate::validator::validate_mod_files(manager, args) {
        Ok(data) => {
            let message = if data.valid {
                format!(
                    "validated {} file(s) under '{}': no syntax errors, {} warning(s) in {} file(s){}",
                    data.files_scanned,
                    data.directory,
                    data.totals.warnings,
                    data.files_with_warnings,
                    if data.truncated {
                        " (file list truncated)"
                    } else {
                        ""
                    }
                )
            } else {
                format!(
                    "validated {} file(s) under '{}': {} error(s) in {} file(s), {} warning(s), {} unreadable file(s){}",
                    data.files_scanned,
                    data.directory,
                    data.totals.errors,
                    data.files_with_errors,
                    data.totals.warnings,
                    data.file_errors.len(),
                    if data.truncated {
                        " (file list truncated)"
                    } else {
                        ""
                    }
                )
            };
            ToolResponse::success(message)
                .data(&data)
                .path(data.directory.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Inspection tools
// ----------------------------------------------------------------------

pub fn inspect_entry(manager: &DocumentManager, args: &InspectEntryArgs) -> ToolResponse {
    match crate::inspector::inspect_entry(manager, args) {
        Ok(data) => {
            let entry_id = data.entry_id.clone();
            let message = format!(
                "entry '{}' of document '{}': {}",
                entry_id, args.document_id, data.item.value_kind
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(entry_id);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn inspect_block(manager: &DocumentManager, args: &InspectBlockArgs) -> ToolResponse {
    match crate::inspector::inspect_block(manager, args) {
        Ok(data) => {
            let entry_id = data.entry_id.clone();
            let message = format!(
                "block '{}' of document '{}' has {} item(s){}",
                entry_id,
                args.document_id,
                data.item_count,
                if data.items_truncated {
                    " (items truncated)"
                } else {
                    ""
                }
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(entry_id);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn list_fields(manager: &DocumentManager, args: &ListFieldsArgs) -> ToolResponse {
    match crate::inspector::list_fields(manager, args) {
        Ok(data) => {
            let entry_id = data.entry_id.clone();
            let message = format!(
                "block '{}' of document '{}' has {} field(s) ({} item(s) total)",
                entry_id, args.document_id, data.field_count, data.item_count
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(entry_id);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn find_key(manager: &DocumentManager, args: &FindKeyArgs) -> ToolResponse {
    match crate::inspector::find_key(manager, args) {
        Ok(data) => {
            let entry_id = data.entry_id.clone();
            let message = format!(
                "found {} matching key(s) for '{}' from '{}' in document '{}'{}",
                data.match_count,
                data.key,
                entry_id,
                args.document_id,
                truncation_note(data.returned, data.match_count, data.truncated)
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(entry_id);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn get_source_range(manager: &DocumentManager, args: &GetSourceRangeArgs) -> ToolResponse {
    match crate::inspector::get_source_range(manager, args) {
        Ok(data) => {
            let target = data.entry_id.clone().unwrap_or_else(|| "root".to_string());
            let message = format!(
                "source range for '{}' of document '{}': bytes {}..{} (lines {}..{})",
                target,
                args.document_id,
                data.range.start,
                data.range.end,
                data.range.start_line,
                data.range.end_line
            );
            let mut response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone());
            if let Some(entry_id) = data.entry_id.clone() {
                response = response.entry_id(entry_id);
            }
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn get_file_outline(manager: &DocumentManager, args: &GetFileOutlineArgs) -> ToolResponse {
    match crate::inspector::get_file_outline(manager, args) {
        Ok(data) => {
            let message = format!(
                "outline of document '{}': {} top-level/chosen entries (visited {} items){}",
                args.document_id,
                data.entries_returned,
                data.items_visited,
                if data.truncated { ", truncated" } else { "" }
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id("root");
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn compare_entries(manager: &DocumentManager, args: &CompareEntriesArgs) -> ToolResponse {
    match crate::inspector::compare_entries(manager, args) {
        Ok(data) => {
            let message = if data.equal {
                format!(
                    "entries '{}' and '{}' are structurally equal{}",
                    args.entry_a,
                    args.entry_b,
                    if data.source_equal {
                        " and their source text is identical"
                    } else {
                        " (source text differs)"
                    }
                )
            } else {
                format!(
                    "entries '{}' and '{}' differ: {} structural difference(s) returned{}",
                    args.entry_a,
                    args.entry_b,
                    data.differences.len(),
                    if data.differences_truncated {
                        " (truncated)"
                    } else {
                        ""
                    }
                )
            };
            ToolResponse::success(message)
                .data(&data)
                .document_id(data.location_a.document_id.clone())
                .version(data.location_a.version)
                .path(data.location_a.path.clone())
                .entry_id(args.entry_a.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Editing tools
// ----------------------------------------------------------------------

pub fn prepare_edit(manager: &DocumentManager, args: &PrepareEditArgs) -> ToolResponse {
    match manager.prepare_edit(&args.document_id, args.operations.clone()) {
        Ok(result) => {
            let mut message = format!(
                "prepared transaction '{}' for document '{}' ({} operation(s), base version {}, proposed hash {})",
                result.transaction_id,
                result.document_id,
                result.operation_count,
                result.base_version,
                result.proposed_hash
            );
            if result.is_noop {
                message.push_str("; the transaction produces no change");
            }
            if result.introduces_errors {
                message.push_str(
                    "; WARNING: the proposed source would introduce new syntax errors and apply_edit will reject it",
                );
            }
            message.push_str("; document not modified, use preview_edit then apply_edit");
            let response = ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.base_version);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn preview_edit(manager: &DocumentManager, args: &PreviewEditArgs) -> ToolResponse {
    match manager.preview_edit(&args.document_id, &args.transaction_id, args.context_lines) {
        Ok(result) => {
            let mut message = if result.is_noop {
                format!(
                    "transaction '{}' is a no-op against document '{}' at version {}",
                    result.transaction_id, result.document_id, result.current_version
                )
            } else {
                format!(
                    "preview of transaction '{}' for document '{}' (base version {}, current version {}): +{} -{} line(s), {} hunk change(s), {} diagnostic(s)",
                    result.transaction_id,
                    result.document_id,
                    result.base_version,
                    result.current_version,
                    result.diff.additions,
                    result.diff.deletions,
                    result.diff.changed,
                    result.diagnostics.len()
                )
            };
            if result.introduces_errors {
                message.push_str("; WARNING: this transaction would introduce new syntax errors and apply_edit will reject it");
            }
            message.push_str("; preview only, nothing was modified");
            let response = ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.current_version);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn apply_edit(manager: &DocumentManager, args: &ApplyEditArgs) -> ToolResponse {
    match manager.apply_edit(&args.document_id, &args.transaction_id) {
        Ok(result) => {
            let mut message = if result.changed {
                format!(
                    "applied transaction '{}' to document '{}' in memory: version {} -> {} (dirty={})",
                    result.transaction_id,
                    result.document_id,
                    result.previous_version,
                    result.applied_version,
                    result.dirty
                )
            } else {
                format!(
                    "applied transaction '{}' to document '{}' in memory with no net change: version {} -> {} (dirty={})",
                    result.transaction_id,
                    result.document_id,
                    result.previous_version,
                    result.applied_version,
                    result.dirty
                )
            };
            message.push_str("; nothing was written to disk, call save_document to persist");
            let response = ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.applied_version);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn save_document(manager: &DocumentManager, args: &SaveDocumentArgs) -> ToolResponse {
    match manager.save_document(&args.document_id) {
        Ok(result) => {
            let message = if result.saved {
                match &result.backup_path {
                    Some(backup) => format!(
                        "saved document '{}' to '{}' at version {} ({} bytes written, backup at '{}')",
                        result.document_id,
                        result.path,
                        result.version,
                        result.bytes_written,
                        backup
                    ),
                    None => format!(
                        "saved document '{}' to '{}' at version {} ({} bytes written)",
                        result.document_id, result.path, result.version, result.bytes_written
                    ),
                }
            } else {
                format!(
                    "document '{}' at version {} has no unsaved changes; nothing was written",
                    result.document_id, result.version
                )
            };
            ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.version)
                .path(result.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn discard_changes(manager: &DocumentManager, args: &DiscardChangesArgs) -> ToolResponse {
    match manager.discard_changes(&args.document_id, args.confirm.unwrap_or(false)) {
        Ok(result) => {
            let message = format!(
                "discarded unsaved changes for document '{}': version {} -> {}, document again matches the last synced source",
                result.document_id, result.previous_version, result.version
            );
            ToolResponse::success(message)
                .data(&result)
                .document_id(result.document_id.clone())
                .version(result.version)
                .path(result.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Search tools
// ----------------------------------------------------------------------

pub fn search_script(manager: &DocumentManager, args: &SearchScriptArgs) -> ToolResponse {
    match crate::search::search_script(manager, args) {
        Ok(data) => {
            let scope = scope_description(&data.scope);
            let message = if data.match_count == 0 {
                format!(
                    "no matches for '{}' in {}{}",
                    data.query,
                    scope,
                    if data.errors.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} file error(s))", data.errors.len())
                    }
                )
            } else {
                format!(
                    "found {} match(es) for '{}' in {}{}{}",
                    data.match_count,
                    data.query,
                    scope,
                    truncation_note(data.returned, data.match_count, data.truncated),
                    if data.errors.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} file error(s))", data.errors.len())
                    }
                )
            };
            let response = ToolResponse::success(message).data(&data);
            let response = with_scope_meta(response, &data.scope);
            match response.document_id.clone() {
                Some(document_id) => with_status_meta(response, manager, &document_id),
                None => response,
            }
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

fn usage_response(
    manager: &DocumentManager,
    _args: &UsageSearchArgs,
    data: crate::search::UsageSearchData,
) -> ToolResponse {
    let scope = scope_description(&data.scope);
    let message = if data.match_count == 0 {
        format!(
            "no {} usages of '{}' found in {}{}",
            data.usage_kind,
            data.name,
            scope,
            if data.errors.is_empty() {
                String::new()
            } else {
                format!(" ({} file error(s))", data.errors.len())
            }
        )
    } else {
        format!(
            "found {} {} usage(s) of '{}' in {}{}{}",
            data.match_count,
            data.usage_kind,
            data.name,
            scope,
            truncation_note(data.returned, data.match_count, data.truncated),
            if data.errors.is_empty() {
                String::new()
            } else {
                format!(" ({} file error(s))", data.errors.len())
            }
        )
    };
    let response = ToolResponse::success(message).data(&data);
    let response = with_scope_meta(response, &data.scope);
    match response.document_id.clone() {
        Some(document_id) => with_status_meta(response, manager, &document_id),
        None => response,
    }
}

pub fn find_effect_usage(manager: &DocumentManager, args: &UsageSearchArgs) -> ToolResponse {
    match crate::search::find_effect_usage(manager, args) {
        Ok(data) => usage_response(manager, args, data),
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn find_trigger_usage(manager: &DocumentManager, args: &UsageSearchArgs) -> ToolResponse {
    match crate::search::find_trigger_usage(manager, args) {
        Ok(data) => usage_response(manager, args, data),
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn find_entry_references(
    manager: &DocumentManager,
    args: &FindEntryReferencesArgs,
) -> ToolResponse {
    match crate::search::find_entry_references(manager, args) {
        Ok(data) => {
            let scope = scope_description(&data.scope);
            let message = if data.match_count == 0 {
                format!(
                    "no references to '{}' found in {}{}",
                    data.name,
                    scope,
                    if data.errors.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} file error(s))", data.errors.len())
                    }
                )
            } else {
                format!(
                    "found {} reference(s) to '{}' in {}{}{}",
                    data.match_count,
                    data.name,
                    scope,
                    truncation_note(data.returned, data.match_count, data.truncated),
                    if data.errors.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} file error(s))", data.errors.len())
                    }
                )
            };
            let response = ToolResponse::success(message).data(&data);
            let response = with_scope_meta(response, &data.scope);
            match response.document_id.clone() {
                Some(document_id) => with_status_meta(response, manager, &document_id),
                None => response,
            }
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn get_entry_context(manager: &DocumentManager, args: &GetEntryContextArgs) -> ToolResponse {
    match crate::search::get_entry_context(manager, args) {
        Ok(data) => {
            let entry_id = data.entry_id.clone();
            let message = format!(
                "context for entry '{}' of document '{}': {} ancestor(s), siblings [{}/{} before shown, {}/{} after shown]{}",
                entry_id,
                args.document_id,
                data.ancestors.len(),
                data.siblings.before.len(),
                data.index_in_parent,
                data.siblings.after.len(),
                data.sibling_count.saturating_sub(data.index_in_parent + 1),
                if data.source_truncated == Some(true) {
                    " (source truncated)"
                } else {
                    ""
                }
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(entry_id);
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Convenience: JSON schema for a tool's arguments
// ----------------------------------------------------------------------

/// Return the JSON schema of any tool argument type.
pub fn schema_for<T: JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

/// A single tool's name, description and argument schema (useful for docs and
/// tests without starting an MCP transport).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDoc {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}
