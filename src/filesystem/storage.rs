//! File reading, hashing, backup creation and atomic writes.

use crate::filesystem::paths::display_path;
use crate::mcp::errors::{AppError, ErrorCode};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A BLAKE3 content hash.
pub type ContentHash = [u8; 32];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn hash_bytes(bytes: &[u8]) -> ContentHash {
    *blake3::hash(bytes).as_bytes()
}

pub fn hash_hex(hash: &ContentHash) -> String {
    let mut out = String::with_capacity(64);
    for byte in hash {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Read a file enforcing the maximum allowed file size.
pub fn read_file_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>, AppError> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::new(
                ErrorCode::FileNotFound,
                format!("file '{}' does not exist", display_path(path)),
            )
            .with_details(serde_json::json!({ "path": display_path(path) })));
        }
        Err(e) => {
            return Err(AppError::io(format!(
                "cannot inspect '{}': {e}",
                display_path(path)
            )));
        }
    };
    if !meta.is_file() {
        return Err(AppError::invalid_params(format!(
            "'{}' is not a regular file",
            display_path(path)
        )));
    }
    if meta.len() > max_bytes {
        return Err(AppError::new(
            ErrorCode::FileTooLarge,
            format!(
                "file '{}' is {} bytes which exceeds the configured limit of {} bytes",
                display_path(path),
                meta.len(),
                max_bytes
            ),
        )
        .with_details(serde_json::json!({
            "path": display_path(path),
            "size": meta.len(),
            "limit": max_bytes,
        })));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| AppError::io(format!("failed to read '{}': {e}", display_path(path))))?;
    if bytes.len() as u64 > max_bytes {
        return Err(AppError::new(
            ErrorCode::FileTooLarge,
            format!(
                "file '{}' exceeds the configured limit of {} bytes",
                display_path(path),
                max_bytes
            ),
        )
        .with_details(serde_json::json!({
            "path": display_path(path),
            "size": bytes.len(),
            "limit": max_bytes,
        })));
    }
    Ok(bytes)
}

/// Create a timestamped backup copy of an existing file in the same directory.
/// Returns `None` when the destination does not exist yet.
pub fn backup_file(path: &Path) -> Result<Option<PathBuf>, AppError> {
    if !path.exists() {
        return Ok(None);
    }
    let parent = path.parent().ok_or_else(|| {
        AppError::io(format!(
            "file '{}' has no parent directory",
            display_path(path)
        ))
    })?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());
    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let mut attempt = 0u32;
    let backup_path = loop {
        let suffix = if attempt == 0 {
            format!("{file_name}.bak-{timestamp}")
        } else {
            format!("{file_name}.bak-{timestamp}-{attempt}")
        };
        let candidate = parent.join(suffix);
        if !candidate.exists() {
            break candidate;
        }
        attempt += 1;
    };
    std::fs::copy(path, &backup_path).map_err(|e| {
        AppError::io(format!(
            "failed to create backup '{}': {e}",
            display_path(&backup_path)
        ))
    })?;
    // Best effort: flush the backup to disk before modifying the original.
    if let Ok(file) = File::open(&backup_path) {
        let _ = file.sync_all();
    }
    Ok(Some(backup_path))
}

/// Write `bytes` to a temporary file in the same directory, flush it, and
/// atomically rename it over `path`. On failure the temporary file is removed
/// and the original file is left untouched.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    atomic_write_guarded(path, bytes, None)
}

/// Like [`atomic_write`], but immediately before the rename the existing file
/// at `path` is read again and its hash compared with `expected_disk_hash`. If
/// the file disappeared or changed in the meantime the temporary file is
/// removed, the original file is left untouched, and
/// `EXTERNAL_MODIFICATION` is returned.
pub fn atomic_write_guarded(
    path: &Path,
    bytes: &[u8],
    expected_disk_hash: Option<&ContentHash>,
) -> Result<(), AppError> {
    let parent = path.parent().ok_or_else(|| {
        AppError::io(format!(
            "file '{}' has no parent directory",
            display_path(path)
        ))
    })?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());

    let (tmp_path, mut file) = loop {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(AppError::io(format!(
                    "failed to create temporary file '{}': {e}",
                    display_path(&candidate)
                )));
            }
        }
    };

    let result = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AppError::io(format!(
            "failed to write temporary file '{}': {e}",
            display_path(&tmp_path)
        )));
    }

    if let Some(expected) = expected_disk_hash {
        let current = match std::fs::read(path) {
            Ok(existing) => Some(hash_bytes(&existing)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(AppError::io(format!(
                    "failed to re-check '{}' before saving: {e}",
                    display_path(path)
                )));
            }
        };
        if current.as_ref() != Some(expected) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(AppError::new(
                ErrorCode::ExternalModification,
                format!(
                    "file '{}' changed on disk while saving; the write was aborted",
                    display_path(path)
                ),
            )
            .with_details(serde_json::json!({
                "path": display_path(path),
                "expected_hash": hash_hex(expected),
                "actual_disk_hash": current.as_ref().map(hash_hex),
            })));
        }
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AppError::io(format!(
            "failed to atomically replace '{}': {e}",
            display_path(path)
        )));
    }

    #[cfg(unix)]
    {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }

    Ok(())
}
