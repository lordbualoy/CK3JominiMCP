//! Persistent document sessions, cache management and editing workflows.

pub mod cache;
pub mod manager;
pub mod session;

pub use manager::DocumentManager;
pub use session::{
    CachedSource, CloseResult, DirtyDocumentWarning, DiscardResult, DocumentSession,
    DocumentStatus, OpenDocumentResult, ReloadResult, SaveResult,
};
