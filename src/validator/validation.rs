//! Syntax validation for open documents, single files and mod directories,
//! plus standalone file parsing.

use crate::document::manager::DocumentManager;
use crate::filesystem::paths::{collect_files, display_path};
use crate::filesystem::storage::{hash_hex, read_file_limited};
use crate::inspector::views::{OutlineEntry, build_outline};
use crate::mcp::errors::AppError;
use crate::parser::diagnostics::{
    Diagnostic, DiagnosticSummary, RangeJson, build_diagnostics, range_json, summarize,
};
use crate::parser::jomini::ParsedState;
use crate::search::scope::resolve_extensions;
use crate::validator::DEFAULT_PARSER_DESCRIPTION;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Default cap on diagnostics returned per file.
pub const DEFAULT_MAX_DIAGNOSTICS: usize = 200;
/// Default cap on diagnostics returned per file in `validate_mod_files`.
pub const DEFAULT_MAX_DIAGNOSTICS_PER_FILE: usize = 20;
/// Default cap on files scanned by `validate_mod_files`.
pub const DEFAULT_MAX_MOD_FILES: usize = 2000;
/// Maximum characters of source preview in parse results.
const PARSE_FILE_MAX_DIAGNOSTICS: usize = 500;

/// A closing-delimiter edit proposed by Jomini for an unclosed source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClosingEditJson {
    pub range: RangeJson,
    pub new_text: String,
}

fn closing_edit_json(state: &ParsedState) -> Option<ClosingEditJson> {
    let edit = state.tree().closing_edit()?;
    Some(ClosingEditJson {
        range: range_json(state.source.as_ref(), &state.line_index, edit.range),
        new_text: crate::parser::decode_bytes(&edit.new_text),
    })
}

fn truncate_diagnostics(
    diagnostics: &[Diagnostic],
    max_diagnostics: usize,
) -> (Vec<Diagnostic>, bool) {
    if diagnostics.len() > max_diagnostics {
        (diagnostics[..max_diagnostics].to_vec(), true)
    } else {
        (diagnostics.to_vec(), false)
    }
}

// ----------------------------------------------------------------------
// validate_syntax
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ValidateSyntaxArgs {
    /// Open document to validate (validates the in-memory source, including
    /// unsaved edits). Mutually exclusive with `path`.
    #[serde(default)]
    pub document_id: Option<String>,
    /// File path to validate (always reads the on-disk bytes). Mutually
    /// exclusive with `document_id`.
    #[serde(default)]
    pub path: Option<String>,
    /// Maximum diagnostics returned (default 200).
    #[serde(default)]
    pub max_diagnostics: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationSourceInfo {
    /// `document` or `file`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub size_bytes: usize,
    pub line_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidateSyntaxData {
    pub source: ValidationSourceInfo,
    /// True when there are no error-severity diagnostics.
    pub valid: bool,
    /// Total diagnostics before truncation.
    pub diagnostic_count: usize,
    pub summary: DiagnosticSummary,
    pub diagnostics: Vec<Diagnostic>,
    /// True when `diagnostics` was cut at `max_diagnostics`.
    pub truncated: bool,
    pub parser: String,
    /// Suggested edit that would close the final unclosed delimiter, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closing_edit: Option<ClosingEditJson>,
}

pub fn validate_syntax(
    manager: &DocumentManager,
    args: &ValidateSyntaxArgs,
) -> Result<ValidateSyntaxData, AppError> {
    match (args.document_id.as_deref(), args.path.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(AppError::invalid_params(
                "specify exactly one of document_id and path",
            ));
        }
        (None, None) => {
            return Err(AppError::invalid_params(
                "no validation source: specify one of document_id or path",
            ));
        }
        _ => {}
    }
    let upper = manager.config().max_result_limit.max(1);
    let max_diagnostics = args
        .max_diagnostics
        .unwrap_or(DEFAULT_MAX_DIAGNOSTICS)
        .clamp(1, upper);

    if let Some(document_id) = args.document_id.as_deref() {
        if document_id.trim().is_empty() {
            return Err(AppError::invalid_params("document_id must not be empty"));
        }
        return manager.with_document_read(document_id, |session| {
            let diagnostics = &session.diagnostics;
            let summary = session.diagnostics_summary;
            let (shown, truncated) = truncate_diagnostics(diagnostics, max_diagnostics);
            Ok(ValidateSyntaxData {
                source: ValidationSourceInfo {
                    kind: "document".to_string(),
                    document_id: Some(session.document_id.clone()),
                    path: session.display_path.clone(),
                    version: Some(session.version),
                    size_bytes: session.size_bytes(),
                    line_count: session.line_count(),
                },
                valid: summary.errors == 0,
                diagnostic_count: diagnostics.len(),
                summary,
                diagnostics: shown,
                truncated,
                parser: DEFAULT_PARSER_DESCRIPTION.to_string(),
                closing_edit: closing_edit_json(&session.state),
            })
        });
    }

    let path = args.path.as_deref().unwrap_or_default();
    let resolved = manager.policy().resolve_file(path)?;
    let bytes = read_file_limited(&resolved.canonical, manager.config().max_file_size_bytes)?;
    let state = ParsedState::parse(bytes);
    let diagnostics = build_diagnostics(&state);
    let summary = summarize(&diagnostics);
    let (shown, truncated) = truncate_diagnostics(&diagnostics, max_diagnostics);
    Ok(ValidateSyntaxData {
        source: ValidationSourceInfo {
            kind: "file".to_string(),
            document_id: None,
            path: resolved.display_path.clone(),
            version: None,
            size_bytes: state.source.len(),
            line_count: crate::document::session::count_lines(state.source.as_ref()),
        },
        valid: summary.errors == 0,
        diagnostic_count: diagnostics.len(),
        summary,
        diagnostics: shown,
        truncated,
        parser: DEFAULT_PARSER_DESCRIPTION.to_string(),
        closing_edit: closing_edit_json(&state),
    })
}

// ----------------------------------------------------------------------
// validate_mod_files
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ValidateModFilesArgs {
    /// Directory to validate.
    pub directory: String,
    /// Recurse into subdirectories (default true).
    #[serde(default)]
    pub recursive: Option<bool>,
    /// File extensions to validate (default server config `default_extensions`).
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    /// Maximum files scanned (default 2000).
    #[serde(default)]
    pub max_files: Option<usize>,
    /// Maximum diagnostics returned per file (default 20).
    #[serde(default)]
    pub max_diagnostics_per_file: Option<usize>,
    /// Include files with no diagnostics in `files` (default false).
    #[serde(default)]
    pub include_clean_files: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticTotals {
    pub errors: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileError {
    pub path: String,
    pub error_code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModFileValidation {
    pub path: String,
    pub size_bytes: usize,
    pub line_count: usize,
    pub valid: bool,
    /// Total diagnostics for this file before truncation.
    pub diagnostic_count: usize,
    pub summary: DiagnosticSummary,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closing_edit: Option<ClosingEditJson>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidateModFilesData {
    pub directory: String,
    pub recursive: bool,
    pub extensions: Vec<String>,
    pub files_scanned: usize,
    pub files_with_errors: usize,
    pub files_with_warnings: usize,
    pub totals: DiagnosticTotals,
    /// True when there are no syntax errors and no unreadable files.
    pub valid: bool,
    /// True when the directory walk hit `max_files`.
    pub truncated: bool,
    pub duration_ms: u64,
    pub file_errors: Vec<FileError>,
    /// Files with diagnostics (and clean files when `include_clean_files`).
    pub files: Vec<ModFileValidation>,
}

pub fn validate_mod_files(
    manager: &DocumentManager,
    args: &ValidateModFilesArgs,
) -> Result<ValidateModFilesData, AppError> {
    if args.directory.trim().is_empty() {
        return Err(AppError::invalid_params("directory must not be empty"));
    }
    let upper = manager.config().max_result_limit.max(1);
    let max_files = args
        .max_files
        .unwrap_or(DEFAULT_MAX_MOD_FILES)
        .clamp(1, upper);
    let max_diagnostics_per_file = args
        .max_diagnostics_per_file
        .unwrap_or(DEFAULT_MAX_DIAGNOSTICS_PER_FILE)
        .clamp(1, upper);
    let recursive = args.recursive.unwrap_or(true);
    let include_clean_files = args.include_clean_files.unwrap_or(false);
    let extensions = resolve_extensions(manager, args.extensions.clone());

    let started = Instant::now();
    let resolved = manager.policy().resolve_directory(&args.directory)?;
    let (paths, truncated) = collect_files(&resolved.canonical, recursive, &extensions, max_files)?;

    let max_file_size = manager.config().max_file_size_bytes;
    let mut totals = DiagnosticTotals {
        errors: 0,
        warnings: 0,
    };
    let mut files_with_errors = 0usize;
    let mut files_with_warnings = 0usize;
    let mut file_errors = Vec::new();
    let mut files = Vec::new();

    for path in &paths {
        let display = display_path(path);
        match read_file_limited(path, max_file_size) {
            Ok(bytes) => {
                let state = ParsedState::parse(bytes);
                let diagnostics = build_diagnostics(&state);
                let summary = summarize(&diagnostics);
                totals.errors += summary.errors;
                totals.warnings += summary.warnings;
                if summary.errors > 0 {
                    files_with_errors += 1;
                }
                if summary.warnings > 0 {
                    files_with_warnings += 1;
                }
                let has_diagnostics = summary.errors > 0 || summary.warnings > 0;
                if has_diagnostics || include_clean_files {
                    let (shown, diagnostics_truncated) =
                        truncate_diagnostics(&diagnostics, max_diagnostics_per_file);
                    files.push(ModFileValidation {
                        path: display,
                        size_bytes: state.source.len(),
                        line_count: crate::document::session::count_lines(state.source.as_ref()),
                        valid: summary.errors == 0,
                        diagnostic_count: diagnostics.len(),
                        summary,
                        diagnostics: shown,
                        diagnostics_truncated,
                        closing_edit: closing_edit_json(&state),
                    });
                }
            }
            Err(error) => {
                file_errors.push(FileError {
                    path: display,
                    error_code: error.code.as_str().to_string(),
                    message: error.message,
                });
            }
        }
    }

    let valid = totals.errors == 0 && file_errors.is_empty();
    Ok(ValidateModFilesData {
        directory: resolved.display_path,
        recursive,
        extensions,
        files_scanned: paths.len(),
        files_with_errors,
        files_with_warnings,
        totals,
        valid,
        truncated,
        duration_ms: started.elapsed().as_millis() as u64,
        file_errors,
        files,
    })
}

// ----------------------------------------------------------------------
// parse_file
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ParseFileArgs {
    /// File path to parse (always reads the on-disk bytes; never cached).
    pub path: String,
    /// Include a top-level file outline (default true).
    #[serde(default)]
    pub include_outline: Option<bool>,
    /// Outline depth (default 1, max 16).
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Maximum outline entries returned (default server max result limit).
    #[serde(default)]
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParseFileOutline {
    pub max_depth: usize,
    pub max_entries: usize,
    pub entries: Vec<OutlineEntry>,
    pub items_visited: usize,
    pub entries_returned: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParseFileData {
    pub path: String,
    pub size_bytes: usize,
    pub line_count: usize,
    pub content_hash: String,
    pub valid: bool,
    pub summary: DiagnosticSummary,
    pub diagnostic_count: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_truncated: bool,
    pub parser: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closing_edit: Option<ClosingEditJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<ParseFileOutline>,
}

pub fn parse_file(
    manager: &DocumentManager,
    args: &ParseFileArgs,
) -> Result<ParseFileData, AppError> {
    if args.path.trim().is_empty() {
        return Err(AppError::invalid_params("path must not be empty"));
    }
    let resolved = manager.policy().resolve_file(&args.path)?;
    let bytes = read_file_limited(&resolved.canonical, manager.config().max_file_size_bytes)?;
    let content_hash = hash_hex(&crate::filesystem::storage::hash_bytes(&bytes));
    let state = ParsedState::parse(bytes);
    let diagnostics = build_diagnostics(&state);
    let summary = summarize(&diagnostics);
    let diagnostic_limit = PARSE_FILE_MAX_DIAGNOSTICS.min(manager.config().max_result_limit.max(1));
    let diagnostic_count = diagnostics.len();
    let diagnostics_truncated = diagnostic_count > diagnostic_limit;
    let mut shown = diagnostics;
    shown.truncate(diagnostic_limit);

    let include_outline = args.include_outline.unwrap_or(true);
    let max_depth = args.max_depth.unwrap_or(1).min(16);
    let max_entries = args
        .max_entries
        .unwrap_or(manager.config().max_result_limit)
        .clamp(1, manager.config().max_result_limit.max(1));
    let outline = if include_outline {
        let outline = build_outline(&state, max_depth, max_entries);
        Some(ParseFileOutline {
            max_depth,
            max_entries,
            entries: outline.entries,
            items_visited: outline.items_visited,
            entries_returned: outline.entries_returned,
            truncated: outline.truncated,
        })
    } else {
        None
    };

    Ok(ParseFileData {
        path: resolved.display_path,
        size_bytes: state.source.len(),
        line_count: crate::document::session::count_lines(state.source.as_ref()),
        content_hash,
        valid: summary.errors == 0,
        summary,
        diagnostic_count,
        diagnostics: shown,
        diagnostics_truncated,
        parser: DEFAULT_PARSER_DESCRIPTION.to_string(),
        closing_edit: closing_edit_json(&state),
        outline,
    })
}
