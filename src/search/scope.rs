//! Scope resolution shared by search tools.
//!
//! A search runs against exactly one of:
//! - an open document in the persistent cache (including unsaved in-memory
//!   edits),
//! - a single file path (reusing the cached source when the file is open,
//!   otherwise a temporary read that is never cached),
//! - a directory of mod scripts (again reusing cached sources for open files
//!   and temporary reads for the rest).

use crate::document::manager::DocumentManager;
use crate::filesystem::paths::{collect_files, display_path};
use crate::filesystem::storage::read_file_limited;
use crate::mcp::errors::AppError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Hard cap on files scanned in a directory scope.
pub const MAX_DIRECTORY_FILES: usize = 5000;

/// A per-file error encountered while resolving a directory scope. These are
/// reported in the tool result rather than aborting the whole search.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeError {
    pub path: String,
    pub error_code: String,
    pub message: String,
}

/// Description of the resolved scope echoed in tool responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeInfo {
    /// `document`, `path` or `directory`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
}

/// One source file ready to be scanned.
#[derive(Debug, Clone)]
pub struct ScopedFile {
    pub file_path: String,
    pub document_id: Option<String>,
    pub version: Option<u64>,
    pub dirty: Option<bool>,
    pub source: Arc<[u8]>,
}

/// Resolved search scope with all source bytes loaded (outside any document
/// lock).
pub struct ResolvedScope {
    pub info: ScopeInfo,
    pub files: Vec<ScopedFile>,
    pub errors: Vec<ScopeError>,
    pub files_truncated: bool,
}

/// Normalize a requested extension list, falling back to the configured
/// defaults when nothing usable was provided.
pub fn resolve_extensions(manager: &DocumentManager, provided: Option<Vec<String>>) -> Vec<String> {
    let clean = |values: &[String]| -> Vec<String> {
        values
            .iter()
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect()
    };
    let requested = match provided {
        Some(list) => {
            let cleaned = clean(&list);
            if cleaned.is_empty() {
                clean(&manager.config().default_extensions)
            } else {
                cleaned
            }
        }
        None => clean(&manager.config().default_extensions),
    };
    if requested.is_empty() {
        vec!["txt".to_string()]
    } else {
        requested
    }
}

/// Resolve a search scope from the mutually exclusive document/path/directory
/// arguments.
pub fn resolve_scope(
    manager: &DocumentManager,
    document_id: Option<&str>,
    path: Option<&str>,
    directory: Option<&str>,
    recursive: Option<bool>,
    extensions: Option<Vec<String>>,
) -> Result<ResolvedScope, AppError> {
    let provided = [
        document_id.map(|_| "document_id"),
        path.map(|_| "path"),
        directory.map(|_| "directory"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if provided.is_empty() {
        return Err(AppError::invalid_params(
            "no search scope: specify exactly one of document_id, path or directory",
        ));
    }
    if provided.len() > 1 {
        return Err(AppError::invalid_params(format!(
            "ambiguous search scope: specify only one of document_id, path or directory (got {})",
            provided.join(", ")
        )));
    }

    if let Some(id) = document_id {
        if id.trim().is_empty() {
            return Err(AppError::invalid_params("document_id must not be empty"));
        }
        let source = manager.document_source(id)?;
        return Ok(ResolvedScope {
            info: ScopeInfo {
                kind: "document".to_string(),
                document_id: Some(id.to_string()),
                path: None,
                directory: None,
                recursive: None,
                extensions: None,
            },
            files: vec![ScopedFile {
                file_path: source.path,
                document_id: Some(id.to_string()),
                version: source.version,
                dirty: Some(source.dirty),
                source: source.source,
            }],
            errors: Vec::new(),
            files_truncated: false,
        });
    }

    if let Some(input) = path {
        let resolved = manager.policy().resolve_file(input)?;
        let file = if let Some(cached) = manager.cached_source_for_path(&resolved.canonical) {
            ScopedFile {
                file_path: cached.path,
                document_id: cached.document_id,
                version: cached.version,
                dirty: Some(cached.dirty),
                source: cached.source,
            }
        } else {
            let bytes =
                read_file_limited(&resolved.canonical, manager.config().max_file_size_bytes)?;
            ScopedFile {
                file_path: resolved.display_path.clone(),
                document_id: None,
                version: None,
                dirty: None,
                source: Arc::from(bytes.into_boxed_slice()),
            }
        };
        return Ok(ResolvedScope {
            info: ScopeInfo {
                kind: "path".to_string(),
                document_id: None,
                path: Some(resolved.display_path),
                directory: None,
                recursive: None,
                extensions: None,
            },
            files: vec![file],
            errors: Vec::new(),
            files_truncated: false,
        });
    }

    let input = directory.unwrap_or_default();
    let resolved = manager.policy().resolve_directory(input)?;
    let recursive = recursive.unwrap_or(true);
    let extensions = resolve_extensions(manager, extensions);
    let (paths, files_truncated) = collect_files(
        &resolved.canonical,
        recursive,
        &extensions,
        MAX_DIRECTORY_FILES,
    )?;

    let max_file_size = manager.config().max_file_size_bytes;
    let mut files = Vec::with_capacity(paths.len());
    let mut errors = Vec::new();
    for file_path in paths {
        if !manager.policy().is_allowed(&file_path) {
            errors.push(ScopeError {
                path: display_path(&file_path),
                error_code: "PATH_NOT_ALLOWED".to_string(),
                message: "file resolved outside the configured allowed directories".to_string(),
            });
            continue;
        }
        if let Some(cached) = manager.cached_source_for_path(&file_path) {
            files.push(ScopedFile {
                file_path: cached.path,
                document_id: cached.document_id,
                version: cached.version,
                dirty: Some(cached.dirty),
                source: cached.source,
            });
            continue;
        }
        match read_file_limited(&file_path, max_file_size) {
            Ok(bytes) => files.push(ScopedFile {
                file_path: display_path(&file_path),
                document_id: None,
                version: None,
                dirty: None,
                source: Arc::from(bytes.into_boxed_slice()),
            }),
            Err(error) => errors.push(ScopeError {
                path: display_path(&file_path),
                error_code: error.code.as_str().to_string(),
                message: error.message,
            }),
        }
    }

    Ok(ResolvedScope {
        info: ScopeInfo {
            kind: "directory".to_string(),
            document_id: None,
            path: None,
            directory: Some(resolved.display_path),
            recursive: Some(recursive),
            extensions: Some(extensions),
        },
        files,
        errors,
        files_truncated,
    })
}
