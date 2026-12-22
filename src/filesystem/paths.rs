//! Allowed-root path validation and directory enumeration.

use crate::config::{AllowedDirConfig, Config};
use crate::mcp::errors::{AppError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// A canonicalized allowed root.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedRoot {
    pub original: PathBuf,
    pub canonical: PathBuf,
    pub writable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// The result of resolving an input path against the allowed roots.
#[derive(Debug, Clone)]
pub struct ResolvedPath {
    pub canonical: PathBuf,
    pub display_path: String,
    pub writable: bool,
    pub label: Option<String>,
    pub root: PathBuf,
}

/// Set of canonical allowed directories with read/write policy.
#[derive(Debug, Clone, Default)]
pub struct PathPolicy {
    roots: Vec<ResolvedRoot>,
}

impl PathPolicy {
    /// Canonicalize every allowed directory. Returns an error if a configured
    /// root does not exist or is not a directory.
    pub fn from_config(config: &Config) -> Result<Self, String> {
        if config.allowed_dirs.is_empty() {
            return Err("no allowed directories configured".to_string());
        }
        let mut roots = Vec::new();
        for AllowedDirConfig {
            path,
            writable,
            label,
        } in &config.allowed_dirs
        {
            let canonical = std::fs::canonicalize(path).map_err(|e| {
                format!(
                    "allowed directory '{}' cannot be resolved: {e}",
                    path.display()
                )
            })?;
            let meta = std::fs::metadata(&canonical).map_err(|e| {
                format!(
                    "allowed directory '{}' cannot be inspected: {e}",
                    path.display()
                )
            })?;
            if !meta.is_dir() {
                return Err(format!(
                    "allowed path '{}' is not a directory",
                    path.display()
                ));
            }
            roots.push(ResolvedRoot {
                original: path.clone(),
                canonical,
                writable: *writable,
                label: label.clone(),
            });
        }
        Ok(Self { roots })
    }

    pub fn roots(&self) -> &[ResolvedRoot] {
        &self.roots
    }

    pub fn root_strings(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|r| display_path(&r.canonical))
            .collect()
    }

    /// Resolve a path that must point to an existing regular file.
    pub fn resolve_file(&self, input: &str) -> Result<ResolvedPath, AppError> {
        self.resolve_existing(input, PathExpectation::File)
    }

    /// Resolve a path that must point to an existing directory.
    pub fn resolve_directory(&self, input: &str) -> Result<ResolvedPath, AppError> {
        self.resolve_existing(input, PathExpectation::Directory)
    }

    fn resolve_existing(
        &self,
        input: &str,
        expectation: PathExpectation,
    ) -> Result<ResolvedPath, AppError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(AppError::invalid_params("path must not be empty"));
        }
        let raw = PathBuf::from(input);
        if raw.components().any(|c| matches!(c, Component::Prefix(_))) && !raw.is_absolute() {
            return Err(AppError::new(
                ErrorCode::PathNotAllowed,
                format!("path '{input}' is not an absolute path"),
            ));
        }
        let absolute = if raw.is_absolute() {
            raw
        } else {
            std::env::current_dir()
                .map_err(|e| AppError::io(format!("cannot determine working directory: {e}")))?
                .join(raw)
        };
        let canonical = match std::fs::canonicalize(&absolute) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::new(
                    ErrorCode::FileNotFound,
                    format!(
                        "file or directory '{}' does not exist",
                        display_path(&absolute)
                    ),
                )
                .with_details(serde_json::json!({
                    "path": display_path(&absolute),
                })));
            }
            Err(e) => {
                return Err(AppError::io(format!(
                    "cannot resolve path '{}': {e}",
                    display_path(&absolute)
                )));
            }
        };
        let meta = std::fs::metadata(&canonical).map_err(|e| {
            AppError::io(format!(
                "cannot inspect '{}': {e}",
                display_path(&canonical)
            ))
        })?;
        match expectation {
            PathExpectation::File if !meta.is_file() => {
                return Err(AppError::invalid_params(format!(
                    "'{}' is not a regular file",
                    display_path(&canonical)
                )));
            }
            PathExpectation::Directory if !meta.is_dir() => {
                return Err(AppError::invalid_params(format!(
                    "'{}' is not a directory",
                    display_path(&canonical)
                )));
            }
            _ => {}
        }

        let mut matching: Vec<&ResolvedRoot> = self
            .roots
            .iter()
            .filter(|root| canonical.starts_with(&root.canonical))
            .collect();
        if matching.is_empty() {
            return Err(AppError::new(
                ErrorCode::PathNotAllowed,
                format!(
                    "path '{}' is outside the configured allowed directories",
                    display_path(&canonical)
                ),
            )
            .with_details(serde_json::json!({
                "path": display_path(&canonical),
                "allowed_roots": self.root_strings(),
            })));
        }
        // Use the most specific matching root for label purposes, but a path is
        // writable when any matching root grants write access.
        matching.sort_by_key(|r| std::cmp::Reverse(r.canonical.as_os_str().len()));
        let writable = matching.iter().any(|r| r.writable);
        let label = matching
            .iter()
            .find(|r| r.writable)
            .or_else(|| matching.first())
            .and_then(|r| r.label.clone());
        let root = matching[0].canonical.clone();

        Ok(ResolvedPath {
            display_path: display_path(&canonical),
            canonical,
            writable,
            label,
            root,
        })
    }

    pub fn is_allowed(&self, canonical: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| canonical.starts_with(&root.canonical))
    }

    pub fn is_writable(&self, canonical: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| root.writable && canonical.starts_with(&root.canonical))
    }
}

enum PathExpectation {
    File,
    Directory,
}

/// Remove the Windows verbatim path prefix for readable JSON output.
pub fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// Recursively collect files from `dir` matching `extensions` (case-insensitive,
/// without a leading dot). Hidden entries and symbolic links are skipped.
/// Returns `(files, truncated)` where `truncated` is true when `max_files` was
/// reached before the walk completed.
pub fn collect_files(
    dir: &Path,
    recursive: bool,
    extensions: &[String],
    max_files: usize,
) -> Result<(Vec<PathBuf>, bool), AppError> {
    let normalized_ext: Vec<String> = extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .collect();
    let mut files = Vec::new();
    let mut truncated = false;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&current)
            .map_err(|e| {
                AppError::io(format!(
                    "failed to read directory '{}': {e}",
                    display_path(&current)
                ))
            })?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if recursive {
                    subdirs.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !normalized_ext.is_empty() && !normalized_ext.iter().any(|e| e == &ext) {
                continue;
            }
            if files.len() >= max_files {
                truncated = true;
                break;
            }
            files.push(path);
        }
        if truncated {
            break;
        }
        // Push subdirectories in reverse so traversal order stays sorted.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    files.sort();
    Ok((files, truncated))
}
