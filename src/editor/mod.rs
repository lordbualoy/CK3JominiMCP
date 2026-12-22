//! Source-preserving structured editing, transactions and previews.

pub mod diff;
pub mod operations;
pub mod serializer;
pub mod transactions;

pub use diff::{DEFAULT_DIFF_CONTEXT, DEFAULT_MAX_DIFF_CHARS, DiffData, unified_diff};
pub use operations::{EditOperation, apply_operation, apply_operations};
pub use transactions::{
    ApplyResult, MAX_PENDING_TRANSACTIONS, PreparedEditResult, PreparedTransaction, PreviewResult,
    TransactionInfo, build_transaction, format_timestamp,
};
