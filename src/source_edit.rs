//! Exact byte-range source editing tools. Edits are applied in memory only,
//! preserve every byte outside the replaced range, reparse and validate the
//! result, and increment the document version.

use crate::document::manager::DocumentManager;
use crate::document::session::SourceEditResult;
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::diagnostics::{DiagnosticSummary, RangeJson, offset_range_json};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ReplaceSourceRangeArgs {
    pub document_id: String,
    /// Inclusive start byte offset.
    pub start: usize,
    /// Exclusive end byte offset.
    pub end: usize,
    /// Replacement text (UTF-8).
    #[serde(
        default,
        alias = "text",
        alias = "replacement_text",
        alias = "content",
        alias = "new_text",
        alias = "new_content"
    )]
    pub replacement: String,
    /// Optional expected document version; stale versions are rejected.
    #[serde(default, alias = "document_version")]
    pub version: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct InsertSourceTextArgs {
    pub document_id: String,
    /// Byte offset at which to insert.
    #[serde(default, alias = "position", alias = "start")]
    pub offset: usize,
    /// Text to insert.
    #[serde(
        default,
        alias = "content",
        alias = "insert_text",
        alias = "replacement",
        alias = "new_text",
        alias = "value"
    )]
    pub text: String,
    #[serde(default, alias = "document_version")]
    pub version: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct DeleteSourceRangeArgs {
    pub document_id: String,
    /// Inclusive start byte offset.
    pub start: usize,
    /// Exclusive end byte offset.
    pub end: usize,
    #[serde(default, alias = "document_version")]
    pub version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceEditResponse {
    pub document_id: String,
    pub operation: String,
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
    /// Exact range of the replacement in the resulting document.
    pub range: RangeJson,
    /// The text that was inserted (for delete, empty).
    pub inserted_text: String,
}

fn ensure_writable(manager: &DocumentManager, document_id: &str) -> Result<(), AppError> {
    manager
        .with_document_read(document_id, |session| {
            if session.read_only {
                let root = session
                    .root_name
                    .clone()
                    .unwrap_or_else(|| crate::filesystem::paths::display_path(&session.root));
                return Err(AppError::new(
                    ErrorCode::RootReadOnly,
                    format!(
                        "root '{root}' is read-only; document '{}' cannot be edited",
                        session.document_id
                    ),
                )
                .with_details(serde_json::json!({
                    "root": root,
                    "document_id": session.document_id,
                    "relative_path": session.relative_path,
                }))
                .with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                ));
            }
            Ok(())
        })
        .map_err(AppError::map_document_not_open)
}

fn finish(
    manager: &DocumentManager,
    operation: &str,
    result: SourceEditResult,
    inserted_text: String,
) -> Result<SourceEditResponse, AppError> {
    let range = manager.with_document_read(&result.document_id, |session| {
        let resulting_end = result.start + result.replacement_length;
        Ok(offset_range_json(
            session.state.source.as_ref(),
            &session.state.line_index,
            result.start,
            resulting_end,
        ))
    })?;
    Ok(SourceEditResponse {
        document_id: result.document_id,
        operation: operation.to_string(),
        previous_version: result.previous_version,
        version: result.version,
        start: result.start,
        end: result.end,
        replacement_length: result.replacement_length,
        changed: result.changed,
        dirty: result.dirty,
        content_hash: result.content_hash,
        diagnostics_summary: result.diagnostics_summary,
        parse_status: result.parse_status,
        range,
        inserted_text,
    })
}

pub fn replace_source_range(
    manager: &DocumentManager,
    args: &ReplaceSourceRangeArgs,
) -> Result<SourceEditResponse, AppError> {
    ensure_writable(manager, &args.document_id)?;
    let result = manager
        .apply_source_edit(
            &args.document_id,
            args.start,
            args.end,
            args.replacement.as_bytes(),
            args.version,
        )
        .map_err(AppError::map_document_not_open)?;
    finish(
        manager,
        "replace_source_range",
        result,
        args.replacement.clone(),
    )
}

pub fn insert_source_text(
    manager: &DocumentManager,
    args: &InsertSourceTextArgs,
) -> Result<SourceEditResponse, AppError> {
    ensure_writable(manager, &args.document_id)?;
    let result = manager
        .apply_source_edit(
            &args.document_id,
            args.offset,
            args.offset,
            args.text.as_bytes(),
            args.version,
        )
        .map_err(AppError::map_document_not_open)?;
    finish(manager, "insert_source_text", result, args.text.clone())
}

pub fn delete_source_range(
    manager: &DocumentManager,
    args: &DeleteSourceRangeArgs,
) -> Result<SourceEditResponse, AppError> {
    ensure_writable(manager, &args.document_id)?;
    let result = manager
        .apply_source_edit(&args.document_id, args.start, args.end, &[], args.version)
        .map_err(AppError::map_document_not_open)?;
    finish(manager, "delete_source_range", result, String::new())
}
