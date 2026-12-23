//! Argument schemas and pure handler functions for all 24 MCP tools.
//!
//! Every function has the same shape: `(&DocumentManager, &Args) -> ToolResponse`.
//! MCP transport methods in [`crate::mcp`] are thin wrappers around these
//! functions, and tests can call them directly without speaking JSON-RPC.

use crate::document::manager::DocumentManager;
use crate::editor::operations::EditOperation;
use crate::entry_ops::{
    CopyEntryArgs, EntrySelector, ReplaceEntryArgs, SelectedEntry, list_top_level_entries,
    resolve_top_level_selector,
};
use crate::inspector::entries::{
    SegmentSpec, canonical_entry_segment, parse_segment, resolve_entry,
};
use crate::inspector::views::build_item_view;
use crate::inspector::{
    CompareEntriesArgs, FindKeyArgs, GetFileOutlineArgs, GetSourceRangeArgs, InspectBlockArgs,
    InspectEntryArgs, ItemView, ListFieldsArgs,
};
use crate::mcp::ToolResponse;
use crate::search::documents::{BatchUsageSearchArgs, BatchUsageSearchData, SearchDocumentsArgs};
use crate::search::{
    FindEntryReferencesArgs, GetEntryContextArgs, ScopeInfo, SearchScriptArgs, UsageSearchArgs,
};
use crate::source_edit::{
    DeleteSourceRangeArgs, InsertSourceTextArgs, ReplaceSourceRangeArgs, SourceEditResponse,
};
use crate::stitch::{GetStitchStatusArgs, StitchEntryArgs, StitchManifest, StitchModDirectoryArgs};
use crate::validator::{ParseFileArgs, ValidateModFilesArgs, ValidateSyntaxArgs};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// ----------------------------------------------------------------------
// Argument types for the document lifecycle and editing tools
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct OpenDocumentArgs {
    /// Path to a CK3 script file inside an allowed directory. When `root` is
    /// supplied this is interpreted as a path relative to that named root.
    pub path: String,
    /// Optional named root (`vanilla`, `mod`, `modded_vanilla`).
    #[serde(default, alias = "root_name")]
    pub root: Option<String>,
    /// Open as read-only even when the containing root is writable (default false).
    #[serde(default)]
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CloseDocumentArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Explicitly allow closing a dirty document and losing unsaved changes (default false).
    #[serde(default, alias = "discard")]
    pub discard_unsaved: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ReloadDocumentArgs {
    /// Document identifier returned by `open_document`.
    pub document_id: String,
    /// Explicitly allow reloading a dirty document and losing unsaved changes (default false).
    #[serde(default, alias = "discard")]
    pub discard_unsaved: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListOpenDocumentsArgs {}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct CreateDocumentArgs {
    /// Writable named root.
    #[serde(alias = "root_name")]
    pub root: String,
    /// Path relative to the root.
    pub path: String,
    /// Overwrite an existing file (default false => FILE_ALREADY_EXISTS).
    #[serde(default)]
    pub overwrite: Option<bool>,
    /// Optional initial file content.
    #[serde(default, alias = "content", alias = "text", alias = "initial_text")]
    pub initial_content: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ListEntriesArgs {
    pub document_id: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct InspectNodeArgs {
    pub document_id: String,
    /// Stable top-level selector `{key, occurrence}`.
    #[serde(default)]
    pub selector: Option<EntrySelector>,
    /// Alternative entry_id (`root/...`).
    #[serde(default)]
    pub entry_id: Option<String>,
    /// Optional nested key path segments below the selected entry.
    #[serde(default)]
    pub key_path: Option<Vec<String>>,
    /// Optional slash/dot separated nested key path.
    #[serde(default, alias = "node_path")]
    pub path: Option<String>,
    #[serde(default)]
    pub depth: Option<usize>,
    #[serde(default)]
    pub include_source: Option<bool>,
    #[serde(default)]
    pub max_items_per_block: Option<usize>,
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
    let opened = match args.root.as_deref() {
        Some(root) => manager.open_document_in_root(root, &args.path, args.read_only),
        None => manager.open_document(&args.path, args.read_only),
    };
    match opened {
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

pub fn create_document(manager: &DocumentManager, args: &CreateDocumentArgs) -> ToolResponse {
    let content = args.initial_content.as_deref().map(str::as_bytes);
    match manager.create_document(
        &args.root,
        &args.path,
        args.overwrite.unwrap_or(false),
        content,
    ) {
        Ok(result) => {
            let message = format!(
                "created document '{}' at version {} in root '{}' ({})",
                result.document_id, result.version, args.root, result.path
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

pub fn list_open_documents(
    manager: &DocumentManager,
    _args: &ListOpenDocumentsArgs,
) -> ToolResponse {
    let documents = manager.list_open_documents();
    let count = documents.len();
    let message = format!("{count} document(s) are currently open");
    ToolResponse::success(message).data_value(serde_json::json!({
        "count": count,
        "documents": documents,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListEntriesData {
    pub document_id: String,
    pub version: u64,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    pub entry_count: usize,
    pub entries: Vec<SelectedEntry>,
}

pub fn list_entries(manager: &DocumentManager, args: &ListEntriesArgs) -> ToolResponse {
    match manager
        .with_document_read(&args.document_id, |session| {
            let entries = list_top_level_entries(&session.state);
            Ok(ListEntriesData {
                document_id: session.document_id.clone(),
                version: session.version,
                path: session.display_path.clone(),
                root: session.root_name.clone(),
                relative_path: session.relative_path.clone(),
                entry_count: entries.len(),
                entries,
            })
        })
        .map_err(crate::mcp::errors::AppError::map_document_not_open)
    {
        Ok(data) => {
            let message = format!(
                "document '{}' has {} top-level entries",
                data.document_id, data.entry_count
            );
            ToolResponse::success(message)
                .data(&data)
                .document_id(data.document_id.clone())
                .version(data.version)
                .path(data.path.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectNodeData {
    pub entry_id: String,
    pub parent_entry_id: String,
    pub path: Vec<String>,
    pub range: crate::parser::diagnostics::RangeJson,
    pub item: ItemView,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<EntrySelector>,
}

pub fn inspect_node(manager: &DocumentManager, args: &InspectNodeArgs) -> ToolResponse {
    if args.selector.is_some() && args.entry_id.is_some() {
        return ToolResponse::failure(&crate::mcp::errors::AppError::invalid_params(
            "specify only one of selector and entry_id",
        ));
    }
    let depth = args.depth.unwrap_or(2).min(16);
    let include_source = args.include_source.unwrap_or(true);
    let upper = manager.config().max_result_limit.max(1);
    let max_items = args.max_items_per_block.unwrap_or(200).clamp(1, upper);
    let result = manager
        .with_document_read(&args.document_id, |session| {
            let state = &session.state;
            let selected = if let Some(selector) = &args.selector {
                Some(resolve_top_level_selector(state, selector).map_err(|error| {
                    error.with_document_meta(
                        &session.document_id,
                        session.version,
                        &session.display_path,
                    )
                })?)
            } else {
                None
            };
            let path_only = args
                .path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty());
            let key_path_only = args
                .key_path
                .as_ref()
                .is_some_and(|segments| !segments.is_empty());
            let mut entry_id = if let Some(selected) = &selected {
                selected.entry_id.clone()
            } else if let Some(entry_id) =
                args.entry_id.as_deref().filter(|id| !id.trim().is_empty())
            {
                entry_id.trim().to_string()
            } else if path_only || key_path_only {
                "root".to_string()
            } else {
                return Err(crate::mcp::errors::AppError::invalid_params(
                    "selector, entry_id or path is required",
                )
                .with_details(serde_json::json!({
                    "document_id": session.document_id,
                    "version": session.version,
                    "path": session.display_path,
                })));
            };
            if entry_id == "root" && !path_only && !key_path_only {
                return Err(crate::mcp::errors::AppError::invalid_params(
                    "entry_id 'root' identifies the whole document; use inspect_block, get_file_outline or pass path",
                ));
            }
            if let Some(key_path) = &args.key_path {
                for segment in key_path {
                    let spec = parse_segment(segment).map_err(|error| {
                        error.with_document_meta(
                            &session.document_id,
                            session.version,
                            &session.display_path,
                        )
                    })?;
                    append_segment(&mut entry_id, &spec);
                }
            }
            if let Some(path) = args.path.as_deref().filter(|path| !path.trim().is_empty()) {
                let parts: Vec<&str> = if path.contains('/') {
                    path.split('/').collect()
                } else {
                    path.split('.').collect()
                };
                for segment in parts {
                    if segment.is_empty() || segment == "root" {
                        continue;
                    }
                    let spec = parse_segment(segment).map_err(|error| {
                        error.with_document_meta(
                            &session.document_id,
                            session.version,
                            &session.display_path,
                        )
                    })?;
                    append_segment(&mut entry_id, &spec);
                }
            }
            let resolved = resolve_entry(state, &entry_id).map_err(|error| {
                error.with_document_meta(&session.document_id, session.version, &session.display_path)
            })?;
            let view = build_item_view(
                state,
                &resolved.item,
                &resolved.info,
                depth,
                max_items,
                include_source,
            );
            Ok(InspectNodeData {
                entry_id: resolved.entry_id,
                parent_entry_id: resolved.parent_entry_id,
                path: resolved.user_path,
                range: resolved.info.range,
                item: view,
                selector: selected.map(|entry| entry.selector()),
            })
        })
        .map_err(crate::mcp::errors::AppError::map_document_not_open);
    match result {
        Ok(data) => {
            let message = format!(
                "node '{}' of document '{}': {}",
                data.entry_id, args.document_id, data.item.value_kind
            );
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(args.document_id.clone())
                .entry_id(data.entry_id.clone());
            with_status_meta(response, manager, &args.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

fn append_segment(entry_id: &mut String, spec: &SegmentSpec) {
    let segment = match spec {
        SegmentSpec::Index(index) => format!("#{index}"),
        SegmentSpec::Key { key, occurrence } => canonical_entry_segment(key, *occurrence),
    };
    entry_id.push('/');
    entry_id.push_str(&segment);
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
// Root-aware document search and batch usage search
// ----------------------------------------------------------------------

pub fn search_documents(manager: &DocumentManager, args: &SearchDocumentsArgs) -> ToolResponse {
    match crate::search::search_documents(manager, args) {
        Ok(data) => {
            let message = if data.match_count == 0 {
                format!(
                    "no matches in {} file(s) scanned ({} root(s))",
                    data.files_scanned,
                    data.roots.len()
                )
            } else {
                format!(
                    "found {} match(es) in {} file(s) (returned {}){}",
                    data.match_count,
                    data.files_scanned,
                    data.returned,
                    if data.truncated { ", truncated" } else { "" }
                )
            };
            ToolResponse::success(message).data(&data)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

fn batch_usage_response(
    manager: &DocumentManager,
    _args: &BatchUsageSearchArgs,
    result: Result<BatchUsageSearchData, crate::mcp::errors::AppError>,
) -> ToolResponse {
    let _ = manager;
    match result {
        Ok(data) => {
            let message = format!(
                "found {} {} usage(s) across {} name(s) in {} file(s) (returned {})",
                data.total_match_count,
                data.usage_kind,
                data.names.len(),
                data.files_scanned,
                data.total_returned
            );
            ToolResponse::success(message).data(&data)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn find_effect_usages(manager: &DocumentManager, args: &BatchUsageSearchArgs) -> ToolResponse {
    batch_usage_response(
        manager,
        args,
        crate::search::find_effect_usages(manager, args),
    )
}

pub fn find_trigger_usages(manager: &DocumentManager, args: &BatchUsageSearchArgs) -> ToolResponse {
    batch_usage_response(
        manager,
        args,
        crate::search::find_trigger_usages(manager, args),
    )
}

// ----------------------------------------------------------------------
// Exact source-range editing
// ----------------------------------------------------------------------

fn source_edit_response(
    manager: &DocumentManager,
    result: Result<SourceEditResponse, crate::mcp::errors::AppError>,
) -> ToolResponse {
    match result {
        Ok(data) => {
            let message = if data.changed {
                format!(
                    "{} applied to document '{}' in memory: version {} -> {} (dirty={})",
                    data.operation,
                    data.document_id,
                    data.previous_version,
                    data.version,
                    data.dirty
                )
            } else {
                format!(
                    "{} made no change to document '{}' at version {}",
                    data.operation, data.document_id, data.version
                )
            };
            let response = ToolResponse::success(message)
                .data(&data)
                .document_id(data.document_id.clone())
                .version(data.version);
            with_status_meta(response, manager, &data.document_id)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn replace_source_range(
    manager: &DocumentManager,
    args: &ReplaceSourceRangeArgs,
) -> ToolResponse {
    source_edit_response(
        manager,
        crate::source_edit::replace_source_range(manager, args),
    )
}

pub fn insert_source_text(manager: &DocumentManager, args: &InsertSourceTextArgs) -> ToolResponse {
    source_edit_response(
        manager,
        crate::source_edit::insert_source_text(manager, args),
    )
}

pub fn delete_source_range(
    manager: &DocumentManager,
    args: &DeleteSourceRangeArgs,
) -> ToolResponse {
    source_edit_response(
        manager,
        crate::source_edit::delete_source_range(manager, args),
    )
}

// ----------------------------------------------------------------------
// Entry copy / replace
// ----------------------------------------------------------------------

pub fn copy_entry(manager: &DocumentManager, args: &CopyEntryArgs) -> ToolResponse {
    match crate::entry_ops::copy_entry(manager, args) {
        Ok(data) => {
            let message = format!(
                "copied entry '{}' from {} to {} ({}; changed={}, version {} -> {})",
                data.source.entry_id,
                data.source_root
                    .as_deref()
                    .zip(data.source_path.as_deref())
                    .map(|(root, path)| format!("{root}:{path}"))
                    .unwrap_or_else(|| data.source.document_id.clone().unwrap_or_default()),
                data.destination_root
                    .as_deref()
                    .zip(data.destination_path.as_deref())
                    .map(|(root, path)| format!("{root}:{path}"))
                    .unwrap_or_else(|| data.document_id.clone()),
                data.destination_behavior,
                data.changed,
                data.previous_version,
                data.version
            );
            ToolResponse::success(message)
                .data(&data)
                .document_id(data.document_id.clone())
                .version(data.version)
                .entry_id(data.destination_entry_id.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn replace_entry(manager: &DocumentManager, args: &ReplaceEntryArgs) -> ToolResponse {
    match crate::entry_ops::replace_entry(manager, args) {
        Ok(data) => {
            let message = format!(
                "replaced entry '{}' in destination (changed={}, version {} -> {})",
                data.destination_entry_id, data.changed, data.previous_version, data.version
            );
            ToolResponse::success(message)
                .data(&data)
                .document_id(data.document_id.clone())
                .version(data.version)
                .entry_id(data.destination_entry_id.clone())
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

// ----------------------------------------------------------------------
// Stitching
// ----------------------------------------------------------------------

fn stitch_response(
    manager: &DocumentManager,
    result: Result<StitchManifest, crate::mcp::errors::AppError>,
) -> ToolResponse {
    let _ = manager;
    match result {
        Ok(data) => {
            let message = format!(
                "stitch run '{}' {}: {} file(s) processed, {} updated, {} created, {} unchanged, {} skipped, {} error(s) (dry_run={})",
                data.run_id,
                data.status,
                data.summary.files_processed,
                data.summary.files_updated,
                data.summary.files_created,
                data.summary.files_unchanged,
                data.summary.files_skipped,
                data.summary.files_with_errors,
                data.dry_run
            );
            ToolResponse::success(message).data(&data)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn stitch_entry(manager: &DocumentManager, args: &StitchEntryArgs) -> ToolResponse {
    stitch_response(manager, crate::stitch::stitch_entry(manager, args))
}

pub fn stitch_mod_directory(
    manager: &DocumentManager,
    args: &StitchModDirectoryArgs,
) -> ToolResponse {
    stitch_response(manager, crate::stitch::stitch_mod_directory(manager, args))
}

pub fn get_stitch_status(manager: &DocumentManager, args: &GetStitchStatusArgs) -> ToolResponse {
    stitch_response(manager, crate::stitch::get_stitch_status(manager, args))
}

// ----------------------------------------------------------------------
// Source and structural diffs
// ----------------------------------------------------------------------

pub fn diff_documents(
    manager: &DocumentManager,
    args: &crate::diff_ops::DiffDocumentsArgs,
) -> ToolResponse {
    match crate::diff_ops::diff_documents(manager, args) {
        Ok(data) => {
            let message = if data.identical {
                "documents are byte-for-byte identical".to_string()
            } else {
                format!(
                    "documents differ: +{} -{} line(s), {} changed region(s){}",
                    data.additions,
                    data.deletions,
                    data.changed_regions.len(),
                    if data.regions_truncated {
                        ", truncated"
                    } else {
                        ""
                    }
                )
            };
            ToolResponse::success(message).data(&data)
        }
        Err(error) => ToolResponse::failure(&error),
    }
}

pub fn diff_entries(
    manager: &DocumentManager,
    args: &crate::diff_ops::DiffEntriesArgs,
) -> ToolResponse {
    match crate::diff_ops::diff_entries(manager, args) {
        Ok(data) => {
            let message = if data.identical_source {
                format!(
                    "entries '{}' and '{}' have identical source",
                    data.left_entry_id, data.right_entry_id
                )
            } else if data.identical_structure {
                format!(
                    "entries '{}' and '{}' differ in source formatting but are structurally equal",
                    data.left_entry_id, data.right_entry_id
                )
            } else {
                format!(
                    "entries '{}' and '{}' differ structurally ({} difference(s))",
                    data.left_entry_id,
                    data.right_entry_id,
                    data.structural_differences.len()
                )
            };
            ToolResponse::success(message).data(&data)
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
