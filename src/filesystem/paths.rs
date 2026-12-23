//! Allowed-root path validation and directory enumeration.

use crate::config::Config;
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
    /// Name of the configured root that contains the path, if it is named.
    pub root_name: Option<String>,
    /// Forward-slash relative path inside `root`.
    pub relative_path: Option<String>,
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
        for dir in &config.allowed_dirs {
            let canonical = std::fs::canonicalize(&dir.path).map_err(|e| {
                format!(
                    "allowed directory '{}' cannot be resolved: {e}",
                    dir.path.display()
                )
            })?;
            let meta = std::fs::metadata(&canonical).map_err(|e| {
                format!(
                    "allowed directory '{}' cannot be inspected: {e}",
                    dir.path.display()
                )
            })?;
            if !meta.is_dir() {
                return Err(format!(
                    "allowed path '{}' is not a directory",
                    dir.path.display()
                ));
            }
            roots.push(ResolvedRoot {
                original: dir.path.clone(),
                canonical,
                writable: dir.is_writable(),
                label: dir.label.clone(),
            });
        }
        Ok(Self { roots })
    }

    pub fn roots(&self) -> &[ResolvedRoot] {
        &self.roots
    }

    /// Look up a named root (`vanilla`, `mod`, `modded_vanilla`, ...).
    pub fn root_by_name(&self, name: &str) -> Result<&ResolvedRoot, AppError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(
                AppError::new(ErrorCode::RootNotFound, "root name must not be empty").with_details(
                    serde_json::json!({
                        "root": name,
                        "available_roots": self.root_names(),
                    }),
                ),
            );
        }
        self.roots
            .iter()
            .find(|root| root.label.as_deref() == Some(name))
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::RootNotFound,
                    format!("root '{name}' is not configured"),
                )
                .with_details(serde_json::json!({
                    "root": name,
                    "available_roots": self.root_names(),
                }))
            })
    }

    pub fn root_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .roots
            .iter()
            .filter_map(|root| root.label.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    fn relative_of(root: &Path, canonical: &Path) -> Option<String> {
        let rel = canonical.strip_prefix(root).ok()?;
        let parts: Vec<String> = rel
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        Some(parts.join("/"))
    }

    /// Resolve a root-relative path that must already exist as a file.
    pub fn resolve_file_in_root(
        &self,
        root_name: &str,
        relative: &str,
    ) -> Result<ResolvedPath, AppError> {
        self.resolve_in_root(root_name, relative, PathExpectation::File, false)
    }

    /// Resolve a root-relative path that must already exist as a directory.
    pub fn resolve_dir_in_root(
        &self,
        root_name: &str,
        relative: &str,
    ) -> Result<ResolvedPath, AppError> {
        self.resolve_in_root(root_name, relative, PathExpectation::Directory, false)
    }

    /// Resolve a root-relative path for creation (the target itself may not
    /// exist yet, but every existing ancestor must stay inside the root and
    /// must not be a symbolic link).
    pub fn resolve_new_in_root(
        &self,
        root_name: &str,
        relative: &str,
        directory: bool,
    ) -> Result<ResolvedPath, AppError> {
        let expectation = if directory {
            PathExpectation::Directory
        } else {
            PathExpectation::File
        };
        self.resolve_in_root(root_name, relative, expectation, true)
    }

    fn resolve_in_root(
        &self,
        root_name: &str,
        relative: &str,
        expectation: PathExpectation,
        for_create: bool,
    ) -> Result<ResolvedPath, AppError> {
        let root = self.root_by_name(root_name)?;
        let rel = normalize_relative_path(relative)?;
        if rel.is_empty() && matches!(expectation, PathExpectation::File) {
            return Err(AppError::new(
                ErrorCode::PathOutsideRoot,
                "file path inside a root must not be empty",
            )
            .with_details(serde_json::json!({ "root": root_name })));
        }
        let mut joined = root.canonical.clone();
        for segment in rel.split('/').filter(|s| !s.is_empty()) {
            joined.push(segment);
        }
        let exists = std::fs::symlink_metadata(&joined).is_ok();
        if exists {
            let symlink_meta = std::fs::symlink_metadata(&joined).map_err(|e| {
                AppError::new(
                    ErrorCode::IoError,
                    format!("cannot inspect '{relative}' in root '{root_name}': {e}"),
                )
            })?;
            if symlink_meta.file_type().is_symlink() {
                return Err(escape_error(
                    root_name,
                    relative,
                    "target is a symbolic link",
                ));
            }
            let canonical = std::fs::canonicalize(&joined).map_err(|e| {
                AppError::new(
                    ErrorCode::IoError,
                    format!("cannot resolve '{relative}' in root '{root_name}': {e}"),
                )
            })?;
            if !canonical.starts_with(&root.canonical) {
                return Err(escape_error(root_name, relative, "resolves outside root"));
            }
            let meta = std::fs::metadata(&canonical).map_err(|e| {
                AppError::new(
                    ErrorCode::IoError,
                    format!("cannot inspect '{relative}' in root '{root_name}': {e}"),
                )
            })?;
            match expectation {
                PathExpectation::File if !meta.is_file() => {
                    return Err(AppError::new(
                        ErrorCode::InvalidParams,
                        format!("'{relative}' in root '{root_name}' is not a regular file"),
                    )
                    .with_details(serde_json::json!({
                        "root": root_name,
                        "relative_path": rel,
                    })));
                }
                PathExpectation::Directory if !meta.is_dir() => {
                    return Err(AppError::new(
                        ErrorCode::InvalidParams,
                        format!("'{relative}' in root '{root_name}' is not a directory"),
                    )
                    .with_details(serde_json::json!({
                        "root": root_name,
                        "relative_path": rel,
                    })));
                }
                _ => {}
            }
            let rel_canonical =
                Self::relative_of(&root.canonical, &canonical).unwrap_or_else(|| rel.clone());
            return Ok(ResolvedPath {
                display_path: display_path(&canonical),
                canonical,
                writable: root.writable,
                label: root.label.clone(),
                root: root.canonical.clone(),
                root_name: root.label.clone(),
                relative_path: Some(rel_canonical),
            });
        }

        if !for_create {
            return Err(AppError::new(
                ErrorCode::PathNotFound,
                format!("'{rel}' does not exist in root '{root_name}'"),
            )
            .with_details(serde_json::json!({
                "root": root_name,
                "relative_path": rel,
                "path": rel,
            })));
        }

        // Validate every existing ancestor: no symlinks, no escapes.
        let mut current = root.canonical.clone();
        for segment in rel.split('/').filter(|s| !s.is_empty()) {
            current.push(segment);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(escape_error(
                            root_name,
                            relative,
                            "path contains a symbolic link",
                        ));
                    }
                    let canonical = std::fs::canonicalize(&current).map_err(|e| {
                        AppError::new(
                            ErrorCode::IoError,
                            format!("cannot resolve '{relative}' in root '{root_name}': {e}"),
                        )
                    })?;
                    if !canonical.starts_with(&root.canonical) {
                        return Err(escape_error(root_name, relative, "resolves outside root"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => {
                    return Err(AppError::new(
                        ErrorCode::IoError,
                        format!("cannot inspect '{relative}' in root '{root_name}': {e}"),
                    ));
                }
            }
        }

        Ok(ResolvedPath {
            display_path: display_path(&joined),
            canonical: joined,
            writable: root.writable,
            label: root.label.clone(),
            root: root.canonical.clone(),
            root_name: root.label.clone(),
            relative_path: Some(rel),
        })
    }

    /// Relative path (forward slashes) of a canonical path inside its most
    /// specific named root.
    pub fn relative_for_canonical(&self, canonical: &Path) -> Option<(String, String)> {
        let root = self
            .roots
            .iter()
            .filter(|root| canonical.starts_with(&root.canonical))
            .max_by_key(|root| root.canonical.as_os_str().len())?;
        let rel = Self::relative_of(&root.canonical, canonical)?;
        Some((root.label.clone().unwrap_or_default(), rel))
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
        // writable when any matching root grants write access. The `vanilla`
        // root is always read-only, even if another root contains it.
        matching.sort_by_key(|r| std::cmp::Reverse(r.canonical.as_os_str().len()));
        let writable = if matching[0].label.as_deref() == Some("vanilla") {
            false
        } else {
            matching.iter().any(|r| r.writable)
        };
        let label = matching
            .iter()
            .find(|r| r.writable)
            .or_else(|| matching.first())
            .and_then(|r| r.label.clone());
        let root = matching[0].canonical.clone();
        let root_name = matching[0].label.clone();
        let relative_path = Self::relative_of(&root, &canonical);

        Ok(ResolvedPath {
            display_path: display_path(&canonical),
            canonical,
            writable,
            label,
            root,
            root_name,
            relative_path,
        })
    }

    pub fn is_allowed(&self, canonical: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| canonical.starts_with(&root.canonical))
    }

    pub fn is_writable(&self, canonical: &Path) -> bool {
        let mut matching: Vec<&ResolvedRoot> = self
            .roots
            .iter()
            .filter(|root| canonical.starts_with(&root.canonical))
            .collect();
        matching.sort_by_key(|r| std::cmp::Reverse(r.canonical.as_os_str().len()));
        if matching.first().and_then(|r| r.label.as_deref()) == Some("vanilla") {
            return false;
        }
        matching.iter().any(|root| root.writable)
    }
}

enum PathExpectation {
    File,
    Directory,
}

fn escape_error(root_name: &str, relative: &str, reason: &str) -> AppError {
    AppError::new(
        ErrorCode::PathOutsideRoot,
        format!("path '{relative}' in root '{root_name}' is rejected: {reason}"),
    )
    .with_details(serde_json::json!({
        "root": root_name,
        "relative_path": relative,
        "reason": reason,
    }))
}

/// Validate and normalize a root-relative path. Backslashes are accepted as
/// separators, `.` and empty components are ignored, and `..`, absolute paths
/// and drive/root prefixes are rejected.
pub fn normalize_relative_path(input: &str) -> Result<String, AppError> {
    let trimmed = input.trim();
    if trimmed.contains('\0') {
        return Err(AppError::new(
            ErrorCode::PathOutsideRoot,
            "path must not contain NUL bytes",
        ));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(AppError::new(
            ErrorCode::PathOutsideRoot,
            format!("path '{input}' must be relative to a root"),
        )
        .with_details(serde_json::json!({ "reason": "absolute_path" })));
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in trimmed.split(['/', '\\']) {
        match segment {
            "" | "." => continue,
            ".." => {
                return Err(AppError::new(
                    ErrorCode::PathOutsideRoot,
                    format!("path '{input}' contains a parent-directory traversal ('..')"),
                )
                .with_details(serde_json::json!({ "reason": "path_traversal" })));
            }
            other => {
                if other.contains(':') {
                    return Err(AppError::new(
                        ErrorCode::PathOutsideRoot,
                        format!("path '{input}' contains a drive or stream prefix"),
                    )
                    .with_details(serde_json::json!({ "reason": "drive_prefix" })));
                }
                segments.push(other);
            }
        }
    }
    Ok(segments.join("/"))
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
