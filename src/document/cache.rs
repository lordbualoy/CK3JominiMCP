//! In-memory document registry: per-document locks, LRU timestamps and cache
//! statistics.

use crate::document::session::DocumentSession;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// One cached document together with its access metadata.
///
/// The `RwLock` around the session provides shared read access and exclusive
/// write access per document. Global registry locks are never held while
/// parsing or doing file I/O; only brief `try_write` probes are made while
/// evicting under the registry lock.
pub struct DocumentEntry {
    pub session: RwLock<DocumentSession>,
    pub last_accessed_ms: AtomicU64,
    pub estimated_bytes: AtomicU64,
}

impl DocumentEntry {
    pub fn new(session: DocumentSession, now_ms: u64) -> Self {
        let estimated = session.estimated_memory_bytes;
        Self {
            session: RwLock::new(session),
            last_accessed_ms: AtomicU64::new(now_ms),
            estimated_bytes: AtomicU64::new(estimated),
        }
    }

    pub fn touch(&self, now_ms: u64) {
        self.last_accessed_ms.store(now_ms, Ordering::Relaxed);
    }

    pub fn last_accessed_ms(&self) -> u64 {
        self.last_accessed_ms.load(Ordering::Relaxed)
    }

    pub fn estimated_bytes(&self) -> u64 {
        self.estimated_bytes.load(Ordering::Relaxed)
    }

    pub fn set_estimated_bytes(&self, bytes: u64) {
        self.estimated_bytes.store(bytes, Ordering::Relaxed);
    }
}

/// Locked lookup tables from document ID and canonical path to entries.
#[derive(Default)]
pub struct Registry {
    pub entries: HashMap<String, Arc<DocumentEntry>>,
    pub by_path: HashMap<PathBuf, String>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_estimated_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(|entry| entry.estimated_bytes())
            .fold(0u64, |acc, bytes| acc.saturating_add(bytes))
    }
}

/// Current wall clock in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Render epoch milliseconds as an ISO-8601 UTC timestamp.
pub fn ms_to_iso(ms: u64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms as i64)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

/// Cache configuration and usage counters exposed in document status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub open_documents: usize,
    pub max_open_documents: usize,
    pub estimated_memory_bytes: u64,
    pub max_total_cache_bytes: u64,
    pub idle_expiration_secs: u64,
    pub max_file_size_bytes: u64,
    pub max_result_limit: usize,
}
