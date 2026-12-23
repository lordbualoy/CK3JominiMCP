//! MCP server surface: the stdio `McpServer`, its 24 tools, and the uniform
//! [`ToolResponse`] envelope every tool returns.

pub mod errors;
pub mod tools;

use crate::diff_ops::{DiffDocumentsArgs, DiffEntriesArgs};
use crate::document::manager::DocumentManager;
use crate::entry_ops::{CopyEntryArgs, ReplaceEntryArgs};
use crate::inspector::{
    CompareEntriesArgs, FindKeyArgs, GetFileOutlineArgs, GetSourceRangeArgs, InspectBlockArgs,
    InspectEntryArgs, ListFieldsArgs,
};
use crate::search::documents::{BatchUsageSearchArgs, SearchDocumentsArgs};
use crate::search::{
    FindEntryReferencesArgs, GetEntryContextArgs, SearchScriptArgs, UsageSearchArgs,
};
use crate::source_edit::{DeleteSourceRangeArgs, InsertSourceTextArgs, ReplaceSourceRangeArgs};
use crate::stitch::{GetStitchStatusArgs, StitchEntryArgs, StitchModDirectoryArgs};
use crate::validator::{ParseFileArgs, ValidateModFilesArgs, ValidateSyntaxArgs};
use errors::{AppError, ErrorCode};
use rmcp::ServerHandler;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::tool;
use rmcp::tool_handler;
use rmcp::tool_router;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Human-readable usage instructions advertised by the server during
/// initialization.
pub const SERVER_INSTRUCTIONS: &str = "Local persistent Jomini CK3 script server. \
Use open_document to load a file from an allowed root into the in-memory session cache; \
inspection, search and validation tools are read-only. \
Editing workflow: prepare_edit (compile operations into a pending transaction) -> \
preview_edit (diff and diagnostics) -> apply_edit (memory only, increments version) -> \
save_document (writes to disk with backup and external-modification check). \
Never assume a change reached disk until save_document succeeds. \
Use get_document_status to inspect version, dirty state, diagnostics and pending transactions. \
Documents in read-only roots cannot be edited, discarded or saved.";

/// Structured error payload accompanying `success: false` responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorDetails {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Uniform structured response returned by every tool.
///
/// The fields `success`, `error_code`, `message`, `document_id`, `version`,
/// `path`, `entry_id` and `data` are always present (as `null` when not
/// applicable) so MCP clients can rely on a single shape. On failure `data` is
/// `null` and structured context lives in `error.details`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResponse {
    pub success: bool,
    #[serde(rename = "error_code")]
    pub error_code: Option<ErrorCode>,
    pub message: String,
    pub document_id: Option<String>,
    pub version: Option<u64>,
    pub path: Option<String>,
    pub entry_id: Option<String>,
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorDetails>,
}

impl ToolResponse {
    /// Start a successful response with just a human-readable message.
    pub fn success(message: impl Into<String>) -> Self {
        Self {
            success: true,
            error_code: None,
            message: message.into(),
            document_id: None,
            version: None,
            path: None,
            entry_id: None,
            data: None,
            error: None,
        }
    }

    /// Build a failure response from an [`AppError`]. Document metadata found
    /// in the error details object is lifted to the top-level envelope fields.
    pub fn failure(error: &AppError) -> Self {
        let mut document_id = None;
        let mut version = None;
        let mut path = None;
        let mut entry_id = None;
        if let Some(Value::Object(object)) = &error.details {
            document_id = object
                .get("document_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            version = object.get("version").and_then(Value::as_u64);
            path = object
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string);
            entry_id = object
                .get("entry_id")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        Self {
            success: false,
            error_code: Some(error.code),
            message: error.message.clone(),
            document_id,
            version,
            path,
            entry_id,
            data: None,
            error: Some(ErrorDetails {
                code: error.code,
                message: error.message.clone(),
                details: error.details.clone(),
            }),
        }
    }

    /// Attach a serializable payload as `data`.
    pub fn data<T: Serialize + ?Sized>(mut self, data: &T) -> Self {
        self.data = Some(serde_json::to_value(data).unwrap_or(Value::Null));
        self
    }

    /// Attach an already-built JSON payload as `data`.
    pub fn data_value(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn document_id(mut self, id: impl Into<String>) -> Self {
        self.document_id = Some(id.into());
        self
    }

    pub fn version(mut self, version: u64) -> Self {
        self.version = Some(version);
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn entry_id(mut self, entry_id: impl Into<String>) -> Self {
        self.entry_id = Some(entry_id.into());
        self
    }

    /// Convert into the MCP SDK result. Successful responses and failures both
    /// carry the structured JSON payload; failures set `isError: true`.
    pub fn into_call_result(self) -> CallToolResult {
        let is_success = self.success;
        let value = serde_json::to_value(&self).unwrap_or_else(|error| {
            serde_json::json!({
                "success": false,
                "error_code": "INTERNAL_ERROR",
                "message": format!("failed to serialize tool response: {error}"),
                "document_id": null,
                "version": null,
                "path": null,
                "entry_id": null,
                "data": null,
                "error": {
                    "code": "INTERNAL_ERROR",
                    "message": format!("failed to serialize tool response: {error}"),
                },
            })
        });
        if is_success {
            CallToolResult::structured(value)
        } else {
            CallToolResult::structured_error(value)
        }
    }
}

/// The MCP stdio server. Cheap to clone: it holds a [`DocumentManager`] handle.
#[derive(Clone)]
pub struct McpServer {
    manager: DocumentManager,
}

impl McpServer {
    pub fn new(manager: DocumentManager) -> Self {
        Self { manager }
    }

    pub fn manager(&self) -> &DocumentManager {
        &self.manager
    }
}

#[tool_router]
impl McpServer {
    /// Open a CK3 script file from an allowed root into the persistent
    /// in-memory document cache. Returns a document_id used by all document
    /// tools. Re-opening an already-open file returns the existing session
    /// without resetting its version or in-memory edits. Opening parses the
    /// file losslessly and reports syntax diagnostics; it never modifies the
    /// file.
    #[tool(name = "open_document")]
    fn open_document(
        &self,
        Parameters(args): Parameters<tools::OpenDocumentArgs>,
    ) -> CallToolResult {
        tools::open_document(&self.manager, &args).into_call_result()
    }

    /// Close an open document and remove it from the cache. Refuses dirty
    /// (unsaved) documents with DOCUMENT_DIRTY unless discard_unsaved=true is
    /// explicitly passed; closing never writes changes to disk.
    #[tool(name = "close_document")]
    fn close_document(
        &self,
        Parameters(args): Parameters<tools::CloseDocumentArgs>,
    ) -> CallToolResult {
        tools::close_document(&self.manager, &args).into_call_result()
    }

    /// Re-read an open document from disk, replacing in-memory state and
    /// incrementing the version. Refuses dirty documents with DOCUMENT_DIRTY
    /// unless discard_unsaved=true is passed. Pending transactions become stale.
    #[tool(name = "reload_document")]
    fn reload_document(
        &self,
        Parameters(args): Parameters<tools::ReloadDocumentArgs>,
    ) -> CallToolResult {
        tools::reload_document(&self.manager, &args).into_call_result()
    }

    /// Return the full status of an open document: version, dirty flag,
    /// read-only/writable state, hashes, timestamps, applied edit count,
    /// diagnostics summary, pending transactions and cache limits.
    #[tool(name = "get_document_status")]
    fn get_document_status(
        &self,
        Parameters(args): Parameters<tools::GetDocumentStatusArgs>,
    ) -> CallToolResult {
        tools::get_document_status(&self.manager, &args).into_call_result()
    }

    /// Read and parse a file directly from disk (never cached, never
    /// modified). Returns content hash, syntax diagnostics, validity and an
    /// optional top-level outline.
    #[tool(name = "parse_file")]
    fn parse_file(&self, Parameters(args): Parameters<ParseFileArgs>) -> CallToolResult {
        tools::parse_file(&self.manager, &args).into_call_result()
    }

    /// Inspect a syntax entry by entry_id (root/...). Returns its kind,
    /// key/operator/value preview, byte and line range, optional exact source,
    /// and nested children for block values.
    #[tool(name = "inspect_entry")]
    fn inspect_entry(&self, Parameters(args): Parameters<InspectEntryArgs>) -> CallToolResult {
        tools::inspect_entry(&self.manager, &args).into_call_result()
    }

    /// Inspect the items directly inside a block, addressed by block_path
    /// (decoded key segments such as options[1] or #2); an empty block_path
    /// means the document root. Returns ordered items with summaries and
    /// optional nested children.
    #[tool(name = "inspect_block")]
    fn inspect_block(&self, Parameters(args): Parameters<InspectBlockArgs>) -> CallToolResult {
        tools::inspect_block(&self.manager, &args).into_call_result()
    }

    /// List the fields (key/value items) directly inside the block at
    /// block_path (empty means root) in source order, preserving duplicate
    /// keys and operators.
    #[tool(name = "list_fields")]
    fn list_fields(&self, Parameters(args): Parameters<ListFieldsArgs>) -> CallToolResult {
        tools::list_fields(&self.manager, &args).into_call_result()
    }

    /// Find fields by key inside a block (default root), recursively by
    /// default. Supports exact or substring matching, case sensitivity and a
    /// result limit; duplicate occurrences include their occurrence index.
    #[tool(name = "find_key")]
    fn find_key(&self, Parameters(args): Parameters<FindKeyArgs>) -> CallToolResult {
        tools::find_key(&self.manager, &args).into_call_result()
    }

    /// Return the exact byte and line range of an entry (entry_id) or block
    /// (block_path, empty = root) plus optionally its decoded source text
    /// (capped).
    #[tool(name = "get_source_range")]
    fn get_source_range(&self, Parameters(args): Parameters<GetSourceRangeArgs>) -> CallToolResult {
        tools::get_source_range(&self.manager, &args).into_call_result()
    }

    /// Return a nested outline of the top-level blocks and fields of an open
    /// document up to max_depth, with child counts and truncation flags.
    #[tool(name = "get_file_outline")]
    fn get_file_outline(&self, Parameters(args): Parameters<GetFileOutlineArgs>) -> CallToolResult {
        tools::get_file_outline(&self.manager, &args).into_call_result()
    }

    /// List top-level entries of an open document with stable selectors
    /// `{key, occurrence}`, indices, byte/line ranges and occurrence counts.
    #[tool(name = "list_entries")]
    fn list_entries(&self, Parameters(args): Parameters<tools::ListEntriesArgs>) -> CallToolResult {
        tools::list_entries(&self.manager, &args).into_call_result()
    }

    /// Inspect a top-level entry selected by stable `{key, occurrence}`
    /// selector or entry_id, optionally walking a nested key path below it.
    #[tool(name = "inspect_node")]
    fn inspect_node(&self, Parameters(args): Parameters<tools::InspectNodeArgs>) -> CallToolResult {
        tools::inspect_node(&self.manager, &args).into_call_result()
    }

    /// Compare two entries, optionally across two open documents. Reports
    /// canonical structural equality, per-top-level-field differences, a
    /// bounded list of structural differences and an optional unified source
    /// diff.
    #[tool(name = "compare_entries")]
    fn compare_entries(&self, Parameters(args): Parameters<CompareEntriesArgs>) -> CallToolResult {
        tools::compare_entries(&self.manager, &args).into_call_result()
    }

    /// Compile an ordered list of structured edit operations (insert_field,
    /// remove_field, replace_value, insert_block, replace_block, move_field)
    /// into a pending transaction against the current in-memory version. Does
    /// NOT modify the document or disk. Returns a transaction_id, proposed
    /// hash, diagnostics of the proposed source and introduces_errors. The
    /// transaction becomes stale if the document version or content changes.
    #[tool(name = "prepare_edit")]
    fn prepare_edit(&self, Parameters(args): Parameters<tools::PrepareEditArgs>) -> CallToolResult {
        tools::prepare_edit(&self.manager, &args).into_call_result()
    }

    /// Preview a pending transaction against the current document state:
    /// unified diff, diagnostics of the proposed source and a flag when it
    /// would introduce new syntax errors. Never mutates memory or disk. Stale
    /// transactions are rejected with TRANSACTION_STALE.
    #[tool(name = "preview_edit")]
    fn preview_edit(&self, Parameters(args): Parameters<tools::PreviewEditArgs>) -> CallToolResult {
        tools::preview_edit(&self.manager, &args).into_call_result()
    }

    /// Apply a pending transaction to the in-memory document only (version
    /// increments, dirty becomes true; disk is not touched). Rejects stale
    /// transactions and transactions that introduce new syntax errors
    /// (SYNTAX_ERROR). Nothing reaches disk until save_document is called.
    #[tool(name = "apply_edit")]
    fn apply_edit(&self, Parameters(args): Parameters<tools::ApplyEditArgs>) -> CallToolResult {
        tools::apply_edit(&self.manager, &args).into_call_result()
    }

    /// Write the in-memory document to disk after verifying the file was not
    /// modified externally since it was opened or last saved
    /// (EXTERNAL_MODIFICATION otherwise). Backs up the existing file, writes
    /// atomically and marks the document clean. Saving a clean document is a
    /// successful no-op. Version does not change.
    #[tool(name = "save_document")]
    fn save_document(
        &self,
        Parameters(args): Parameters<tools::SaveDocumentArgs>,
    ) -> CallToolResult {
        tools::save_document(&self.manager, &args).into_call_result()
    }

    /// Discard unsaved in-memory changes and restore the last synced source,
    /// incrementing the version. Requires confirm=true (CONFIRMATION_REQUIRED
    /// otherwise) and fails with DOCUMENT_NOT_DIRTY when there is nothing to
    /// discard. Disk is never touched.
    #[tool(name = "discard_changes")]
    fn discard_changes(
        &self,
        Parameters(args): Parameters<tools::DiscardChangesArgs>,
    ) -> CallToolResult {
        tools::discard_changes(&self.manager, &args).into_call_result()
    }

    /// Create a new CK3 script file under a writable named root and open it.
    /// Existing files are rejected with FILE_ALREADY_EXISTS unless
    /// overwrite=true; read-only roots return ROOT_READ_ONLY.
    #[tool(name = "create_document")]
    fn create_document(
        &self,
        Parameters(args): Parameters<tools::CreateDocumentArgs>,
    ) -> CallToolResult {
        tools::create_document(&self.manager, &args).into_call_result()
    }

    /// List every currently open document with its root, relative path,
    /// version, dirty/read-only/stale flags, parse status and entry count.
    #[tool(name = "list_open_documents")]
    fn list_open_documents(
        &self,
        Parameters(args): Parameters<tools::ListOpenDocumentsArgs>,
    ) -> CallToolResult {
        tools::list_open_documents(&self.manager, &args).into_call_result()
    }

    /// Search raw script text in exactly one scope: an open document (includes
    /// unsaved in-memory edits), a single file path, or a directory. Matches
    /// are syntax-aware: comments and quoted strings are skipped by default
    /// (include_comments and include_strings override this). Supports case
    /// sensitivity, whole-word matching, context lines and a result limit.
    #[tool(name = "search_script")]
    fn search_script(&self, Parameters(args): Parameters<SearchScriptArgs>) -> CallToolResult {
        tools::search_script(&self.manager, &args).into_call_result()
    }

    /// Find usages of an effect or scripted effect name in a document, file or
    /// directory. Matches fields whose decoded key equals name; reports yes
    /// values, block calls, definitions (include_definitions) and other scalar
    /// values (include_non_call_values) with context lines.
    #[tool(name = "find_effect_usage")]
    fn find_effect_usage(&self, Parameters(args): Parameters<UsageSearchArgs>) -> CallToolResult {
        tools::find_effect_usage(&self.manager, &args).into_call_result()
    }

    /// Find usages of a trigger or scripted trigger name in a document, file
    /// or directory. Matches fields whose decoded key equals name; reports yes
    /// values, block calls, definitions (include_definitions) and other scalar
    /// values (include_non_call_values) with context lines.
    #[tool(name = "find_trigger_usage")]
    fn find_trigger_usage(&self, Parameters(args): Parameters<UsageSearchArgs>) -> CallToolResult {
        tools::find_trigger_usage(&self.manager, &args).into_call_result()
    }

    /// Find references to an entry, key or string value in a document, file or
    /// directory. Scans field keys, unquoted scalar values, bare values and
    /// quoted strings, reporting token role, range and whether the token is a
    /// root-level definition.
    #[tool(name = "find_entry_references")]
    fn find_entry_references(
        &self,
        Parameters(args): Parameters<FindEntryReferencesArgs>,
    ) -> CallToolResult {
        tools::find_entry_references(&self.manager, &args).into_call_result()
    }

    /// Return rich context for an entry: ancestors, bounded preceding and
    /// following siblings with indices, exact entry source and surrounding
    /// source lines.
    #[tool(name = "get_entry_context")]
    fn get_entry_context(
        &self,
        Parameters(args): Parameters<GetEntryContextArgs>,
    ) -> CallToolResult {
        tools::get_entry_context(&self.manager, &args).into_call_result()
    }

    /// Search open documents and/or files under named roots by text, entry
    /// key, key path or scalar value. Each file is parsed at most once per
    /// operation; matches report ranges, lines, excerpts and containing
    /// top-level entries, grouped by file.
    #[tool(name = "search_documents")]
    fn search_documents(
        &self,
        Parameters(args): Parameters<SearchDocumentsArgs>,
    ) -> CallToolResult {
        tools::search_documents(&self.manager, &args).into_call_result()
    }

    /// Batch-search effect names across open documents and/or named roots,
    /// parsing each file once and grouping matches by effect name and file.
    #[tool(name = "find_effect_usages")]
    fn find_effect_usages(
        &self,
        Parameters(args): Parameters<BatchUsageSearchArgs>,
    ) -> CallToolResult {
        tools::find_effect_usages(&self.manager, &args).into_call_result()
    }

    /// Batch-search trigger names across open documents and/or named roots,
    /// parsing each file once and grouping matches by trigger name and file.
    #[tool(name = "find_trigger_usages")]
    fn find_trigger_usages(
        &self,
        Parameters(args): Parameters<BatchUsageSearchArgs>,
    ) -> CallToolResult {
        tools::find_trigger_usages(&self.manager, &args).into_call_result()
    }

    /// Replace an exact byte range of an open document in memory, preserving
    /// all bytes outside the range. Reparses, rejects newly introduced syntax
    /// errors with VALIDATION_FAILED, and bumps the version when changed.
    #[tool(name = "replace_source_range")]
    fn replace_source_range(
        &self,
        Parameters(args): Parameters<ReplaceSourceRangeArgs>,
    ) -> CallToolResult {
        tools::replace_source_range(&self.manager, &args).into_call_result()
    }

    /// Insert text at a byte offset of an open document in memory, preserving
    /// all existing bytes. Reparses, validates and bumps the version.
    #[tool(name = "insert_source_text")]
    fn insert_source_text(
        &self,
        Parameters(args): Parameters<InsertSourceTextArgs>,
    ) -> CallToolResult {
        tools::insert_source_text(&self.manager, &args).into_call_result()
    }

    /// Delete an exact byte range from an open document in memory, preserving
    /// all bytes outside the range. Reparses, validates and bumps the version.
    #[tool(name = "delete_source_range")]
    fn delete_source_range(
        &self,
        Parameters(args): Parameters<DeleteSourceRangeArgs>,
    ) -> CallToolResult {
        tools::delete_source_range(&self.manager, &args).into_call_result()
    }

    /// Copy an exact top-level entry source from a source root/file or open
    /// document into a destination document (append, replace or fail_if_exists),
    /// preserving every byte outside the edited range.
    #[tool(name = "copy_entry")]
    fn copy_entry(&self, Parameters(args): Parameters<CopyEntryArgs>) -> CallToolResult {
        tools::copy_entry(&self.manager, &args).into_call_result()
    }

    /// Replace a destination top-level entry with the exact source of another
    /// top-level entry, preserving every byte outside the replaced range.
    #[tool(name = "replace_entry")]
    fn replace_entry(&self, Parameters(args): Parameters<ReplaceEntryArgs>) -> CallToolResult {
        tools::replace_entry(&self.manager, &args).into_call_result()
    }

    /// Stitch one top-level mod entry into the `modded_vanilla` copy, with
    /// optional dry_run, per-file validation and an atomic write. Returns a
    /// manifest recorded for get_stitch_status.
    #[tool(name = "stitch_entry")]
    fn stitch_entry(&self, Parameters(args): Parameters<StitchEntryArgs>) -> CallToolResult {
        tools::stitch_entry(&self.manager, &args).into_call_result()
    }

    /// Stitch all supported `.txt` files under the `mod` root into the
    /// `modded_vanilla` copy, entry-by-entry, copying mod-only files whole and
    /// skipping unsupported file types. Dry-run and manifest are supported.
    #[tool(name = "stitch_mod_directory")]
    fn stitch_mod_directory(
        &self,
        Parameters(args): Parameters<StitchModDirectoryArgs>,
    ) -> CallToolResult {
        tools::stitch_mod_directory(&self.manager, &args).into_call_result()
    }

    /// Return the manifest of a recorded stitch run (latest when run_id is
    /// omitted), including statuses, hashes, operations and summary counts.
    #[tool(name = "get_stitch_status")]
    fn get_stitch_status(
        &self,
        Parameters(args): Parameters<GetStitchStatusArgs>,
    ) -> CallToolResult {
        tools::get_stitch_status(&self.manager, &args).into_call_result()
    }

    /// Diff two documents (open documents or root-relative files) and return
    /// a unified diff, line counts and changed regions annotated with
    /// containing top-level keys.
    #[tool(name = "diff_documents")]
    fn diff_documents(&self, Parameters(args): Parameters<DiffDocumentsArgs>) -> CallToolResult {
        tools::diff_documents(&self.manager, &args).into_call_result()
    }

    /// Diff two top-level entries by exact source and canonical structure,
    /// returning source ranges, unified diff, top-level field differences and
    /// bounded structural differences.
    #[tool(name = "diff_entries")]
    fn diff_entries(&self, Parameters(args): Parameters<DiffEntriesArgs>) -> CallToolResult {
        tools::diff_entries(&self.manager, &args).into_call_result()
    }

    /// Validate syntax for exactly one of an open document (in-memory source
    /// including unsaved edits) or a file path (on-disk bytes). Returns
    /// structured diagnostics, summary counts, validity and any suggested
    /// closing-delimiter edit.
    #[tool(name = "validate_syntax")]
    fn validate_syntax(&self, Parameters(args): Parameters<ValidateSyntaxArgs>) -> CallToolResult {
        tools::validate_syntax(&self.manager, &args).into_call_result()
    }

    /// Validate all matching script files under a directory on disk. Returns
    /// per-file diagnostics (clean files omitted unless include_clean_files),
    /// totals, unreadable-file errors, truncation flags and duration.
    #[tool(name = "validate_mod_files")]
    fn validate_mod_files(
        &self,
        Parameters(args): Parameters<ValidateModFilesArgs>,
    ) -> CallToolResult {
        tools::validate_mod_files(&self.manager, &args).into_call_result()
    }
}

#[tool_handler(
    name = "ck3-jomini-mcp",
    instructions = "Local persistent Jomini CK3 script server. Use open_document to load a file from an allowed root into the in-memory session cache; inspection, search and validation tools are read-only. Editing workflow: prepare_edit (compile operations into a pending transaction) -> preview_edit (diff and diagnostics) -> apply_edit (memory only, increments version) -> save_document (writes to disk with backup and external-modification check). Never assume a change reached disk until save_document succeeds. Use get_document_status to inspect version, dirty state, diagnostics and pending transactions. Documents in read-only roots cannot be edited, discarded or saved."
)]
impl ServerHandler for McpServer {}
