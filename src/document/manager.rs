//! The persistent document cache and all document/session workflows.
//!
//! `DocumentManager` is cheap to clone (it wraps an `Arc`). The registry lock
//! is held only for short map operations; parsing and file I/O happen outside
//! registry locks, and each document has its own `RwLock`.

use crate::config::Config;
use crate::document::cache::{CacheStats, DocumentEntry, Registry, now_ms};
use crate::document::session::{
    CachedSource, CloseResult, DirtyDocumentWarning, DiscardResult, DocumentSession,
    DocumentStatus, OpenDocumentResult, ReloadResult, SaveResult,
};
use crate::editor::operations::EditOperation;
use crate::editor::transactions::{ApplyResult, PreparedEditResult, PreviewResult};
use crate::filesystem::paths::{PathPolicy, display_path};
use crate::filesystem::storage::{hash_bytes, read_file_limited};
use crate::log_info;
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::jomini::ParsedState;
use chrono::Utc;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, TryLockError};

/// Default context lines shown by `preview_edit` when none is requested.
pub const DEFAULT_PREVIEW_CONTEXT_LINES: usize = 3;
/// Maximum context lines accepted by `preview_edit`.
pub const MAX_PREVIEW_CONTEXT_LINES: usize = 20;

struct ManagerInner {
    policy: PathPolicy,
    config: Config,
    registry: RwLock<Registry>,
    next_document_seq: AtomicU64,
}

/// Handle to the persistent in-memory document cache.
#[derive(Clone)]
pub struct DocumentManager {
    inner: Arc<ManagerInner>,
}

impl DocumentManager {
    /// Build a manager from configuration. Fails if an allowed directory does
    /// not exist or is not a directory.
    pub fn new(config: Config) -> Result<Self, String> {
        let policy = PathPolicy::from_config(&config)?;
        Ok(Self {
            inner: Arc::new(ManagerInner {
                policy,
                config,
                registry: RwLock::new(Registry::new()),
                next_document_seq: AtomicU64::new(0),
            }),
        })
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    pub fn policy(&self) -> &PathPolicy {
        &self.inner.policy
    }

    fn registry_read(&self) -> std::sync::RwLockReadGuard<'_, Registry> {
        self.inner
            .registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn registry_write(&self) -> std::sync::RwLockWriteGuard<'_, Registry> {
        self.inner
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn get_entry(&self, id: &str) -> Result<Arc<DocumentEntry>, AppError> {
        let registry = self.registry_read();
        registry
            .entries
            .get(id)
            .cloned()
            .ok_or_else(|| AppError::document_not_found(id))
    }

    fn verify_registered(&self, id: &str, entry: &Arc<DocumentEntry>) -> bool {
        let registry = self.registry_read();
        registry
            .entries
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
    }

    /// Run `f` with shared read access to a document. Registers the access for
    /// LRU/idle purposes. The closure must not call back into the manager with
    /// the same document.
    pub fn with_document_read<T>(
        &self,
        id: &str,
        f: impl FnOnce(&DocumentSession) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let entry = self.get_entry(id)?;
        let guard = entry.session.read().unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        entry.touch(now_ms());
        f(&guard)
    }

    /// Run `f` with exclusive write access to a document.
    fn with_document_write<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut DocumentSession) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let entry = self.get_entry(id)?;
        let mut guard = entry
            .session
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        entry.touch(now_ms());
        let result = f(&mut guard);
        entry.set_estimated_bytes(guard.estimated_memory_bytes);
        result
    }

    fn existing_open(
        &self,
        id: &str,
        entry: &Arc<DocumentEntry>,
    ) -> Result<OpenDocumentResult, AppError> {
        let guard = entry.session.read().unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, entry) {
            return Err(AppError::document_not_found(id));
        }
        entry.touch(now_ms());
        Ok(guard.open_result(true))
    }

    /// Try to return an already-open document for `canonical`, retrying if a
    /// concurrent close/reopen raced with the lookup.
    fn open_if_present(&self, canonical: &Path) -> Result<Option<OpenDocumentResult>, AppError> {
        for _ in 0..4 {
            let found = {
                let registry = self.registry_read();
                registry.by_path.get(canonical).and_then(|id| {
                    registry
                        .entries
                        .get(id)
                        .cloned()
                        .map(|entry| (id.clone(), entry))
                })
            };
            let Some((id, entry)) = found else {
                return Ok(None);
            };
            match self.existing_open(&id, &entry) {
                Ok(result) => return Ok(Some(result)),
                Err(error) if error.code == ErrorCode::DocumentNotFound => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    // ------------------------------------------------------------------
    // Opening / closing / reloading / discarding
    // ------------------------------------------------------------------

    /// Open a file into the persistent cache. Opening an already-open path
    /// returns the existing session without resetting its version or edits.
    pub fn open_document(
        &self,
        path: &str,
        read_only: Option<bool>,
    ) -> Result<OpenDocumentResult, AppError> {
        let resolved = self.inner.policy.resolve_file(path)?;
        if let Some(existing) = self.open_if_present(&resolved.canonical)? {
            return Ok(existing);
        }

        // Read and parse outside every lock.
        let bytes = read_file_limited(&resolved.canonical, self.inner.config.max_file_size_bytes)?;
        let state = ParsedState::parse(bytes);
        let new_estimate = state.estimated_memory_bytes();

        let mut registry = self.registry_write();

        // Another thread may have opened the same file while we parsed.
        let raced = {
            let existing = registry.by_path.get(&resolved.canonical).cloned();
            existing.and_then(|id| registry.entries.get(&id).cloned().map(|entry| (id, entry)))
        };
        if let Some((id, entry)) = raced {
            drop(registry);
            return self.existing_open(&id, &entry);
        }

        let max_open = self.inner.config.max_open_documents;
        let max_total = self.inner.config.max_total_cache_bytes;
        let mut evicted_log: Vec<String> = Vec::new();

        if new_estimate > max_total || max_open == 0 {
            let error = self.capacity_error(
                &registry,
                new_estimate,
                max_open,
                max_total,
                &resolved.display_path,
            );
            return Err(error);
        }

        self.evict_for_space(
            &mut registry,
            new_estimate,
            max_open,
            max_total,
            &mut evicted_log,
        );

        if !Self::fits(&registry, new_estimate, max_open, max_total) {
            return Err(self.capacity_error(
                &registry,
                new_estimate,
                max_open,
                max_total,
                &resolved.display_path,
            ));
        }

        let seq = self.inner.next_document_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let document_id = format!("doc-{seq}");
        let requested_read_only = read_only.unwrap_or(false);
        let session = DocumentSession::new(
            document_id.clone(),
            resolved.clone(),
            state,
            requested_read_only,
            Utc::now(),
        );
        let result = session.open_result(false);
        let entry = Arc::new(DocumentEntry::new(session, now_ms()));
        registry.entries.insert(document_id.clone(), entry);
        registry
            .by_path
            .insert(resolved.canonical.clone(), document_id.clone());
        drop(registry);

        for evicted in &evicted_log {
            log_info!("Evicted least-recently-used clean document {evicted} to make room");
        }
        log_info!(
            "Opened document {document_id} at '{}' ({new_estimate} estimated bytes)",
            resolved.display_path
        );
        Ok(result)
    }

    /// Close a document, refusing to discard unsaved changes without explicit
    /// authorization.
    pub fn close_document(&self, id: &str, discard_unsaved: bool) -> Result<CloseResult, AppError> {
        let entry = self.get_entry(id)?;
        let guard = entry
            .session
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        if guard.dirty && !discard_unsaved {
            return Err(AppError::new(
                ErrorCode::DocumentDirty,
                format!(
                    "document '{}' has unsaved changes; pass discard_unsaved=true to close it and lose those changes",
                    guard.document_id
                ),
            )
            .with_details(serde_json::json!({
                "dirty": true,
                "hint": "save the document first, or explicitly pass discard_unsaved=true",
            }))
            .with_document_meta(&guard.document_id, guard.version, &guard.display_path));
        }
        let was_dirty = guard.dirty;
        let result = CloseResult {
            document_id: guard.document_id.clone(),
            path: guard.display_path.clone(),
            version: guard.version,
            was_dirty,
            discarded_unsaved_changes: was_dirty && discard_unsaved,
        };
        let path = guard.path.clone();
        {
            let mut registry = self.registry_write();
            if registry
                .entries
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, &entry))
            {
                registry.entries.remove(id);
                if registry.by_path.get(&path).map(String::as_str) == Some(id) {
                    registry.by_path.remove(&path);
                }
            }
        }
        drop(guard);
        log_info!(
            "Closed document {id} (version {}, was_dirty={was_dirty})",
            result.version
        );
        Ok(result)
    }

    /// Reload a document from disk. Dirty documents require
    /// `discard_unsaved=true`; the version is incremented.
    pub fn reload_document(
        &self,
        id: &str,
        discard_unsaved: bool,
    ) -> Result<ReloadResult, AppError> {
        let entry = self.get_entry(id)?;
        let mut guard = entry
            .session
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        entry.touch(now_ms());
        if guard.dirty && !discard_unsaved {
            return Err(AppError::new(
                ErrorCode::DocumentDirty,
                format!(
                    "document '{}' has unsaved changes; pass discard_unsaved=true to reload from disk and lose those changes",
                    guard.document_id
                ),
            )
            .with_details(serde_json::json!({
                "dirty": true,
                "hint": "save the document first, or explicitly pass discard_unsaved=true",
            }))
            .with_document_meta(&guard.document_id, guard.version, &guard.display_path));
        }
        let max_bytes = self.inner.config.max_file_size_bytes;
        let bytes = read_file_limited(&guard.path, max_bytes).map_err(|error| {
            error.with_document_meta(&guard.document_id, guard.version, &guard.display_path)
        })?;
        let state = ParsedState::parse(bytes);
        let result = guard.reload_with(state, Utc::now());
        entry.set_estimated_bytes(guard.estimated_memory_bytes);
        drop(guard);
        log_info!(
            "Reloaded document {id} from disk at version {}",
            result.version
        );
        Ok(result)
    }

    /// Discard unsaved in-memory edits, reverting to the last synced source.
    /// Requires explicit confirmation and increments the version.
    pub fn discard_changes(&self, id: &str, confirm: bool) -> Result<DiscardResult, AppError> {
        let entry = self.get_entry(id)?;
        let mut guard = entry
            .session
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        entry.touch(now_ms());
        if !confirm {
            return Err(AppError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "discarding unsaved changes for document '{}' requires explicit confirmation (confirm=true)",
                    guard.document_id
                ),
            )
            .with_details(serde_json::json!({
                "requires_confirmation": true,
                "dirty": guard.dirty,
                "hint": "pass confirm=true to discard unsaved changes",
            }))
            .with_document_meta(&guard.document_id, guard.version, &guard.display_path));
        }
        let result = guard.discard_changes().map_err(|error| {
            error.with_document_meta(&guard.document_id, guard.version, &guard.display_path)
        })?;
        entry.set_estimated_bytes(guard.estimated_memory_bytes);
        drop(guard);
        log_info!(
            "Discarded unsaved changes for document {id}; now at version {}",
            result.version
        );
        Ok(result)
    }

    // ------------------------------------------------------------------
    // Status and editing
    // ------------------------------------------------------------------

    pub fn get_document_status(&self, id: &str) -> Result<DocumentStatus, AppError> {
        let entry = self.get_entry(id)?;
        let guard = entry.session.read().unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(id, &entry) {
            return Err(AppError::document_not_found(id));
        }
        let now = now_ms();
        entry.touch(now);
        let cache = self.cache_stats();
        Ok(guard.status(cache, now))
    }

    /// Prepare an edit transaction in memory. Does not modify the document.
    pub fn prepare_edit(
        &self,
        id: &str,
        operations: Vec<EditOperation>,
    ) -> Result<PreparedEditResult, AppError> {
        if operations.is_empty() {
            return Err(AppError::invalid_params(
                "operations must contain at least one edit operation",
            ));
        }
        self.with_document_write(id, |session| {
            if session.read_only {
                return Err(session.read_only_error());
            }
            let tx = session
                .prepare_transaction(operations, Utc::now())
                .map_err(|error| {
                    error.with_document_meta(
                        &session.document_id,
                        session.version,
                        &session.display_path,
                    )
                })?;
            Ok(PreparedEditResult::from(&tx))
        })
    }

    /// Preview a prepared transaction: diff + diagnostics, no mutation.
    pub fn preview_edit(
        &self,
        id: &str,
        transaction_id: &str,
        context_lines: Option<usize>,
    ) -> Result<PreviewResult, AppError> {
        let context = context_lines
            .unwrap_or(DEFAULT_PREVIEW_CONTEXT_LINES)
            .min(MAX_PREVIEW_CONTEXT_LINES);
        self.with_document_read(id, |session| {
            session
                .preview_transaction(transaction_id, context)
                .map_err(|error| {
                    error.with_document_meta(
                        &session.document_id,
                        session.version,
                        &session.display_path,
                    )
                })
        })
    }

    /// Apply a prepared transaction to memory only (never to disk).
    pub fn apply_edit(&self, id: &str, transaction_id: &str) -> Result<ApplyResult, AppError> {
        self.with_document_write(id, |session| {
            if session.read_only {
                return Err(session.read_only_error());
            }
            session
                .apply_transaction(transaction_id, Utc::now())
                .map_err(|error| {
                    error.with_document_meta(
                        &session.document_id,
                        session.version,
                        &session.display_path,
                    )
                })
        })
    }

    /// Save the in-memory document to disk with backup and external-change
    /// detection. Saving a clean document is a successful no-op.
    pub fn save_document(&self, id: &str) -> Result<SaveResult, AppError> {
        let result = self.with_document_write(id, |session| {
            if session.read_only {
                return Err(session.read_only_error());
            }
            session.save(Utc::now()).map_err(|error| {
                error.with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                )
            })
        })?;
        if result.saved {
            log_info!(
                "Saved document {id} ({} bytes, version {})",
                result.bytes_written,
                result.version
            );
        }
        Ok(result)
    }

    // ------------------------------------------------------------------
    // Cache maintenance and source access
    // ------------------------------------------------------------------

    fn fits(registry: &Registry, requested: u64, max_open: usize, max_total: u64) -> bool {
        registry.entries.len() < max_open
            && registry.total_estimated_bytes().saturating_add(requested) <= max_total
    }

    fn evict_for_space(
        &self,
        registry: &mut Registry,
        requested: u64,
        max_open: usize,
        max_total: u64,
        evicted_log: &mut Vec<String>,
    ) {
        if Self::fits(registry, requested, max_open, max_total) {
            return;
        }
        let mut candidates: Vec<(u64, String, Arc<DocumentEntry>)> = registry
            .entries
            .iter()
            .map(|(id, entry)| (entry.last_accessed_ms(), id.clone(), entry.clone()))
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, id, entry) in candidates {
            if Self::fits(registry, requested, max_open, max_total) {
                break;
            }
            let guard = match entry.session.try_write() {
                Ok(guard) => guard,
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            };
            let matches = registry
                .entries
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &entry));
            if !matches || guard.dirty {
                continue;
            }
            let path = guard.path.clone();
            let version = guard.version;
            registry.entries.remove(&id);
            if registry.by_path.get(&path) == Some(&id) {
                registry.by_path.remove(&path);
            }
            evicted_log.push(format!("{id} (version {version}, {})", display_path(&path)));
        }
    }

    fn capacity_error(
        &self,
        registry: &Registry,
        requested: u64,
        max_open: usize,
        max_total: u64,
        requested_path: &str,
    ) -> AppError {
        let current_total = registry.total_estimated_bytes();
        let mut blocking = Vec::new();
        let mut ids: Vec<&String> = registry.entries.keys().collect();
        ids.sort();
        for id in ids {
            let entry = &registry.entries[id];
            let (path, version, dirty, mut reason) = match entry.session.try_read() {
                Ok(session) => (
                    Some(session.display_path.clone()),
                    Some(session.version),
                    Some(session.dirty),
                    None,
                ),
                Err(TryLockError::WouldBlock) => (None, None, None, Some("in_use")),
                Err(TryLockError::Poisoned(poisoned)) => {
                    let session = poisoned.into_inner();
                    (
                        Some(session.display_path.clone()),
                        Some(session.version),
                        Some(session.dirty),
                        None,
                    )
                }
            };
            if reason.is_none() {
                reason = Some(if dirty == Some(true) {
                    "dirty"
                } else {
                    "in_use"
                });
            }
            let mut object = serde_json::Map::new();
            object.insert("document_id".to_string(), serde_json::json!(id));
            if let Some(path) = path {
                object.insert("path".to_string(), serde_json::json!(path));
            }
            if let Some(version) = version {
                object.insert("version".to_string(), serde_json::json!(version));
            }
            if let Some(dirty) = dirty {
                object.insert("dirty".to_string(), serde_json::json!(dirty));
            }
            object.insert(
                "estimated_bytes".to_string(),
                serde_json::json!(entry.estimated_bytes()),
            );
            if let Some(reason) = reason {
                object.insert("reason".to_string(), serde_json::json!(reason));
            }
            blocking.push(serde_json::Value::Object(object));
        }

        let reason = if requested > max_total {
            "file_exceeds_cache_budget"
        } else if registry.entries.len() >= max_open {
            "max_open_documents"
        } else {
            "max_total_cache_bytes"
        };
        let message = if requested > max_total {
            format!(
                "file '{requested_path}' needs about {requested} bytes, which exceeds the total cache budget of {max_total} bytes"
            )
        } else {
            format!(
                "document cache capacity exceeded while opening '{requested_path}': {} of {max_open} document slots used, {current_total} of {max_total} estimated bytes used, and no more clean, unlocked documents can be evicted",
                registry.entries.len()
            )
        };
        AppError::new(ErrorCode::CacheCapacityExceeded, message).with_details(serde_json::json!({
            "reason": reason,
            "requested_path": requested_path,
            "requested_bytes": requested,
            "current_estimated_bytes": current_total,
            "max_total_cache_bytes": max_total,
            "max_open_documents": max_open,
            "open_documents": registry.entries.len(),
            "blocking_documents": blocking,
            "hint": "save and close dirty documents, close documents that are no longer needed, or raise the cache limits in the server configuration",
        }))
    }

    /// Remove clean, unlocked documents that have been idle longer than the
    /// configured expiration. Returns the number of evicted documents.
    pub fn purge_idle(&self) -> usize {
        let idle_secs = self.inner.config.idle_expiration_secs;
        if idle_secs == 0 {
            return 0;
        }
        let threshold = idle_secs.saturating_mul(1000);
        let now = now_ms();
        let candidates: Vec<(String, Arc<DocumentEntry>)> = {
            let registry = self.registry_read();
            registry
                .entries
                .iter()
                .filter(|(_, entry)| now.saturating_sub(entry.last_accessed_ms()) >= threshold)
                .map(|(id, entry)| (id.clone(), entry.clone()))
                .collect()
        };
        let mut removed = 0usize;
        for (id, entry) in candidates {
            if now.saturating_sub(entry.last_accessed_ms()) < threshold {
                continue;
            }
            let guard = match entry.session.try_write() {
                Ok(guard) => guard,
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            };
            if guard.dirty || now.saturating_sub(entry.last_accessed_ms()) < threshold {
                continue;
            }
            let path = guard.path.clone();
            let version = guard.version;
            let removed_now = {
                let mut registry = self.registry_write();
                let matches = registry
                    .entries
                    .get(&id)
                    .is_some_and(|current| Arc::ptr_eq(current, &entry));
                if matches {
                    registry.entries.remove(&id);
                    if registry.by_path.get(&path) == Some(&id) {
                        registry.by_path.remove(&path);
                    }
                }
                matches
            };
            drop(guard);
            if removed_now {
                removed += 1;
                log_info!(
                    "Expired idle clean document {id} (version {version}, {}, idle > {idle_secs}s)",
                    display_path(&path)
                );
            }
        }
        removed
    }

    /// Alias for [`DocumentManager::purge_idle`].
    pub fn purge_idle_now(&self) -> usize {
        self.purge_idle()
    }

    pub fn cache_stats(&self) -> CacheStats {
        let registry = self.registry_read();
        CacheStats {
            open_documents: registry.entries.len(),
            max_open_documents: self.inner.config.max_open_documents,
            estimated_memory_bytes: registry.total_estimated_bytes(),
            max_total_cache_bytes: self.inner.config.max_total_cache_bytes,
            idle_expiration_secs: self.inner.config.idle_expiration_secs,
            max_file_size_bytes: self.inner.config.max_file_size_bytes,
            max_result_limit: self.inner.config.max_result_limit,
        }
    }

    pub fn open_document_ids(&self) -> Vec<String> {
        let registry = self.registry_read();
        let mut ids: Vec<String> = registry.entries.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn is_open(&self, id: &str) -> bool {
        self.registry_read().entries.contains_key(id)
    }

    /// Snapshot of every dirty document, used for shutdown warnings.
    pub fn dirty_documents(&self) -> Vec<DirtyDocumentWarning> {
        let snapshot: Vec<(String, Arc<DocumentEntry>)> = {
            let registry = self.registry_read();
            let mut items: Vec<(String, Arc<DocumentEntry>)> = registry
                .entries
                .iter()
                .map(|(id, entry)| (id.clone(), entry.clone()))
                .collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            items
        };
        let mut dirty = Vec::new();
        for (id, entry) in snapshot {
            let guard = entry.session.read().unwrap_or_else(PoisonError::into_inner);
            if guard.dirty {
                dirty.push(DirtyDocumentWarning {
                    document_id: id,
                    path: guard.display_path.clone(),
                    version: guard.version,
                    dirty: true,
                    estimated_bytes: entry.estimated_bytes(),
                });
            }
        }
        dirty
    }

    /// Source bytes and metadata for an open document.
    pub fn document_source(&self, id: &str) -> Result<CachedSource, AppError> {
        self.with_document_read(id, |session| {
            Ok(CachedSource {
                document_id: Some(session.document_id.clone()),
                version: Some(session.version),
                path: session.display_path.clone(),
                source: session.state.source.clone(),
                dirty: session.dirty,
            })
        })
    }

    /// Look up the cached in-memory source for a canonical path, if open.
    pub fn cached_source_for_path(&self, canonical: &Path) -> Option<CachedSource> {
        let (id, entry) = {
            let registry = self.registry_read();
            let id = registry.by_path.get(canonical)?.clone();
            let entry = registry.entries.get(&id)?.clone();
            (id, entry)
        };
        let guard = entry.session.read().unwrap_or_else(PoisonError::into_inner);
        if !self.verify_registered(&id, &entry) {
            return None;
        }
        entry.touch(now_ms());
        Some(CachedSource {
            document_id: Some(id),
            version: Some(guard.version),
            path: guard.display_path.clone(),
            source: guard.state.source.clone(),
            dirty: guard.dirty,
        })
    }
}

/// Hash helper exposed for callers that need the hex digest of bytes.
pub fn hash_hex_of(bytes: &[u8]) -> String {
    crate::filesystem::storage::hash_hex(&hash_bytes(bytes))
}
