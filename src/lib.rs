//! CK3 Jomini MCP server library.
//!
//! The crate is split into independent modules:
//!
//! - [`config`]: configuration and allowed filesystem roots.
//! - [`filesystem`]: path validation, hashing, backups and atomic writes.
//! - [`parser`]: Jomini lossless syntax parsing and diagnostics.
//! - [`document`]: persistent document sessions, versions, dirty state and LRU cache.
//! - [`inspector`]: ordered syntax inspection and structural comparison.
//! - [`editor`]: source-preserving structured edits, transactions and diffs.
//! - [`search`]: syntax-aware search across documents, files and directories.
//! - [`validator`]: syntax validation for documents and mod directories.
//! - [`mcp`]: MCP stdio server and tool handlers.

pub mod config;
pub mod diff_ops;
pub mod document;
pub mod editor;
pub mod entry_ops;
pub mod filesystem;
pub mod inspector;
pub mod logging;
pub mod mcp;
pub mod parser;
pub mod search;
pub mod source_edit;
pub mod stitch;
pub mod validator;

pub use document::manager::DocumentManager;
