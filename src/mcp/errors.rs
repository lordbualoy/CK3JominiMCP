//! Structured error and error-code definitions shared by all modules and MCP tools.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Stable machine-readable error codes returned in tool responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    DocumentNotFound,
    DocumentNotOpen,
    DocumentAlreadyOpen,
    DocumentDirty,
    DocumentNotDirty,
    DocumentStale,
    DocumentVersionConflict,
    ExternalModification,
    RootNotFound,
    RootReadOnly,
    PathOutsideRoot,
    FileAlreadyExists,
    ParseError,
    InvalidSourceRange,
    StaleSourceRange,
    EntryAmbiguous,
    DuplicateEntry,
    DestinationEntryNotFound,
    WriteFailed,
    ValidationFailed,
    UnsupportedFileType,
    StitchFailed,
    TransactionNotFound,
    TransactionStale,
    SyntaxError,
    PathNotAllowed,
    ReadOnlyPath,
    FileNotFound,
    CacheCapacityExceeded,
    FileTooLarge,
    InvalidParams,
    InvalidOperation,
    InvalidKey,
    EntryNotFound,
    FieldNotFound,
    PathNotFound,
    BlockNotFound,
    ConfirmationRequired,
    IoError,
    InternalError,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::DocumentNotFound => "DOCUMENT_NOT_FOUND",
            ErrorCode::DocumentNotOpen => "DOCUMENT_NOT_OPEN",
            ErrorCode::DocumentAlreadyOpen => "DOCUMENT_ALREADY_OPEN",
            ErrorCode::DocumentDirty => "DOCUMENT_DIRTY",
            ErrorCode::DocumentNotDirty => "DOCUMENT_NOT_DIRTY",
            ErrorCode::DocumentStale => "DOCUMENT_STALE",
            ErrorCode::DocumentVersionConflict => "DOCUMENT_VERSION_CONFLICT",
            ErrorCode::ExternalModification => "EXTERNAL_MODIFICATION",
            ErrorCode::RootNotFound => "ROOT_NOT_FOUND",
            ErrorCode::RootReadOnly => "ROOT_READ_ONLY",
            ErrorCode::PathOutsideRoot => "PATH_OUTSIDE_ROOT",
            ErrorCode::FileAlreadyExists => "FILE_ALREADY_EXISTS",
            ErrorCode::ParseError => "PARSE_ERROR",
            ErrorCode::InvalidSourceRange => "INVALID_SOURCE_RANGE",
            ErrorCode::StaleSourceRange => "STALE_SOURCE_RANGE",
            ErrorCode::EntryAmbiguous => "ENTRY_AMBIGUOUS",
            ErrorCode::DuplicateEntry => "DUPLICATE_ENTRY",
            ErrorCode::DestinationEntryNotFound => "DESTINATION_ENTRY_NOT_FOUND",
            ErrorCode::WriteFailed => "WRITE_FAILED",
            ErrorCode::ValidationFailed => "VALIDATION_FAILED",
            ErrorCode::UnsupportedFileType => "UNSUPPORTED_FILE_TYPE",
            ErrorCode::StitchFailed => "STITCH_FAILED",
            ErrorCode::TransactionNotFound => "TRANSACTION_NOT_FOUND",
            ErrorCode::TransactionStale => "TRANSACTION_STALE",
            ErrorCode::SyntaxError => "SYNTAX_ERROR",
            ErrorCode::PathNotAllowed => "PATH_NOT_ALLOWED",
            ErrorCode::ReadOnlyPath => "READ_ONLY_PATH",
            ErrorCode::FileNotFound => "FILE_NOT_FOUND",
            ErrorCode::CacheCapacityExceeded => "CACHE_CAPACITY_EXCEEDED",
            ErrorCode::FileTooLarge => "FILE_TOO_LARGE",
            ErrorCode::InvalidParams => "INVALID_PARAMS",
            ErrorCode::InvalidOperation => "INVALID_OPERATION",
            ErrorCode::InvalidKey => "INVALID_KEY",
            ErrorCode::EntryNotFound => "ENTRY_NOT_FOUND",
            ErrorCode::FieldNotFound => "FIELD_NOT_FOUND",
            ErrorCode::PathNotFound => "PATH_NOT_FOUND",
            ErrorCode::BlockNotFound => "BLOCK_NOT_FOUND",
            ErrorCode::ConfirmationRequired => "CONFIRMATION_REQUIRED",
            ErrorCode::IoError => "IO_ERROR",
            ErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A structured application error carried through the core modules and turned
/// into a predictable JSON payload by the MCP layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    /// Merge `document_id`, `version` and `path` into the error details so the
    /// MCP response envelope can surface them as top-level fields. Existing
    /// keys (and non-object details) are left untouched.
    pub fn with_document_meta(mut self, document_id: &str, version: u64, path: &str) -> Self {
        let mut details = self
            .details
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        if let Some(object) = details.as_object_mut() {
            object
                .entry("document_id".to_string())
                .or_insert_with(|| serde_json::Value::String(document_id.to_string()));
            object
                .entry("version".to_string())
                .or_insert_with(|| serde_json::json!(version));
            object
                .entry("path".to_string())
                .or_insert_with(|| serde_json::Value::String(path.to_string()));
        }
        self.details = Some(details);
        self
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::IoError, message)
    }

    pub fn document_not_found(id: &str) -> Self {
        Self::new(
            ErrorCode::DocumentNotFound,
            format!("document '{id}' is not open in the document cache"),
        )
        .with_details(serde_json::json!({ "document_id": id }))
    }

    /// Re-label a legacy `DOCUMENT_NOT_FOUND` as the specification's
    /// `DOCUMENT_NOT_OPEN` for newer tools while leaving every other error
    /// untouched.
    pub fn map_document_not_open(mut self) -> Self {
        if self.code == ErrorCode::DocumentNotFound {
            self.code = ErrorCode::DocumentNotOpen;
        }
        self
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}
