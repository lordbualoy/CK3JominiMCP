//! Shared helpers for the integration test crates.
#![allow(dead_code)]

use ck3_jomini_mcp::config::Config;
use ck3_jomini_mcp::document::manager::DocumentManager;
use ck3_jomini_mcp::inspector::{
    GetSourceRangeArgs, InspectBlockArgs, InspectEntryArgs, ListFieldsArgs,
};
use ck3_jomini_mcp::mcp::ToolResponse;
use ck3_jomini_mcp::mcp::tools::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Absolute path to the `fixtures/` directory shipped with the repository.
pub fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// Absolute path string for a fixture, given a `/`-separated relative path.
pub fn fixture(rel: &str) -> String {
    fixtures_root()
        .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
        .to_string_lossy()
        .into_owned()
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory unique per test invocation.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "ck3-jomini-mcp-test-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, rel: &str) -> PathBuf {
        self.path
            .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    pub fn display(&self, rel: &str) -> String {
        self.join(rel).to_string_lossy().into_owned()
    }

    pub fn write(&self, rel: &str, content: &str) -> String {
        self.write_bytes(rel, content.as_bytes())
    }

    pub fn write_bytes(&self, rel: &str, content: &[u8]) -> String {
        let path = self.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    pub fn read_bytes(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.join(rel)).unwrap()
    }

    pub fn read(&self, rel: &str) -> String {
        String::from_utf8_lossy(&self.read_bytes(rel)).into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Manager over the shipped `fixtures/` root (writable).
pub fn fixtures_manager() -> DocumentManager {
    manager_for(&fixtures_root(), true)
}

pub fn manager_for(root: &Path, writable: bool) -> DocumentManager {
    DocumentManager::new(Config::for_root(root, writable)).expect("manager should initialize")
}

pub fn manager_with(config: Config) -> DocumentManager {
    DocumentManager::new(config).expect("manager should initialize")
}

/// Copy a fixture into `dir/rel` and return the destination path string.
pub fn copy_fixture(dir: &TempDir, fixture_rel: &str, dest_rel: &str) -> String {
    let bytes = std::fs::read(fixture(fixture_rel)).unwrap();
    dir.write_bytes(dest_rel, &bytes)
}

// ----------------------------------------------------------------------
// Tool invocation helpers
// ----------------------------------------------------------------------

pub fn call_open(manager: &DocumentManager, path: &str) -> ToolResponse {
    open_document(
        manager,
        &OpenDocumentArgs {
            path: path.to_string(),
            root: None,
            read_only: None,
        },
    )
}

pub fn call_open_ro(manager: &DocumentManager, path: &str, read_only: bool) -> ToolResponse {
    open_document(
        manager,
        &OpenDocumentArgs {
            path: path.to_string(),
            root: None,
            read_only: Some(read_only),
        },
    )
}

/// Open a file and return the assigned document id, asserting success.
pub fn open_ok(manager: &DocumentManager, path: &str) -> String {
    let response = call_open(manager, path);
    let data = ok(&response);
    data["document_id"]
        .as_str()
        .expect("document_id should be present")
        .to_string()
}

pub fn call_inspect_entry(
    manager: &DocumentManager,
    document_id: &str,
    entry_id: &str,
) -> ToolResponse {
    inspect_entry(
        manager,
        &InspectEntryArgs {
            document_id: document_id.to_string(),
            entry_id: entry_id.to_string(),
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    )
}

pub fn call_inspect_block(
    manager: &DocumentManager,
    document_id: &str,
    block_path: &[&str],
) -> ToolResponse {
    inspect_block(
        manager,
        &InspectBlockArgs {
            document_id: document_id.to_string(),
            block_path: block_path.iter().map(|s| s.to_string()).collect(),
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    )
}

pub fn call_list_fields(
    manager: &DocumentManager,
    document_id: &str,
    block_path: &[&str],
) -> ToolResponse {
    list_fields(
        manager,
        &ListFieldsArgs {
            document_id: document_id.to_string(),
            block_path: block_path.iter().map(|s| s.to_string()).collect(),
        },
    )
}

pub fn call_source_range_entry(
    manager: &DocumentManager,
    document_id: &str,
    entry_id: &str,
) -> ToolResponse {
    get_source_range(
        manager,
        &GetSourceRangeArgs {
            document_id: document_id.to_string(),
            entry_id: Some(entry_id.to_string()),
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    )
}

pub fn call_status(manager: &DocumentManager, document_id: &str) -> ToolResponse {
    get_document_status(
        manager,
        &GetDocumentStatusArgs {
            document_id: document_id.to_string(),
        },
    )
}

pub fn call_prepare(
    manager: &DocumentManager,
    document_id: &str,
    operations: Vec<ck3_jomini_mcp::editor::operations::EditOperation>,
) -> ToolResponse {
    prepare_edit(
        manager,
        &PrepareEditArgs {
            document_id: document_id.to_string(),
            operations,
        },
    )
}

pub fn call_preview(
    manager: &DocumentManager,
    document_id: &str,
    transaction_id: &str,
) -> ToolResponse {
    preview_edit(
        manager,
        &PreviewEditArgs {
            document_id: document_id.to_string(),
            transaction_id: transaction_id.to_string(),
            context_lines: None,
        },
    )
}

pub fn call_apply(
    manager: &DocumentManager,
    document_id: &str,
    transaction_id: &str,
) -> ToolResponse {
    apply_edit(
        manager,
        &ApplyEditArgs {
            document_id: document_id.to_string(),
            transaction_id: transaction_id.to_string(),
        },
    )
}

pub fn call_save(manager: &DocumentManager, document_id: &str) -> ToolResponse {
    save_document(
        manager,
        &SaveDocumentArgs {
            document_id: document_id.to_string(),
        },
    )
}

pub fn call_discard(manager: &DocumentManager, document_id: &str, confirm: bool) -> ToolResponse {
    discard_changes(
        manager,
        &DiscardChangesArgs {
            document_id: document_id.to_string(),
            confirm: Some(confirm),
        },
    )
}

pub fn call_close(manager: &DocumentManager, document_id: &str, discard: bool) -> ToolResponse {
    close_document(
        manager,
        &CloseDocumentArgs {
            document_id: document_id.to_string(),
            discard_unsaved: Some(discard),
        },
    )
}

pub fn call_reload(manager: &DocumentManager, document_id: &str, discard: bool) -> ToolResponse {
    reload_document(
        manager,
        &ReloadDocumentArgs {
            document_id: document_id.to_string(),
            discard_unsaved: Some(discard),
        },
    )
}

// ----------------------------------------------------------------------
// Response assertions
// ----------------------------------------------------------------------

#[track_caller]
pub fn ok(response: &ToolResponse) -> &Value {
    assert!(
        response.success,
        "expected success but got error: {}",
        serde_json::to_string_pretty(response).unwrap_or_default()
    );
    assert!(response.error_code.is_none());
    assert!(response.error.is_none());
    assert!(
        response.data.is_some(),
        "successful response must carry data: {}",
        serde_json::to_string_pretty(response).unwrap_or_default()
    );
    response.data.as_ref().unwrap()
}

/// Assert a failed response has the expected error code, no data, a matching
/// structured error, and return the error details object (or null when absent).
#[track_caller]
pub fn fail<'a>(response: &'a ToolResponse, expected_code: &str) -> &'a Value {
    assert!(
        !response.success,
        "expected failure {expected_code} but got success: {}",
        serde_json::to_string_pretty(response).unwrap_or_default()
    );
    assert_eq!(
        response.error_code.map(|code| code.as_str()),
        Some(expected_code),
        "unexpected error code in response: {}",
        serde_json::to_string_pretty(response).unwrap_or_default()
    );
    assert!(response.data.is_none(), "failure must not carry data");
    let error = response
        .error
        .as_ref()
        .expect("failure must carry a structured error");
    assert_eq!(error.code.as_str(), expected_code);
    assert_eq!(error.message, response.message);
    error.details.as_ref().unwrap_or(&Value::Null)
}

/// Read a file with a matching regex-free check that a backup file exists in
/// the directory, returning the sorted backup paths.
pub fn backup_files(dir: &Path, file_name: &str) -> Vec<PathBuf> {
    let prefix = format!("{file_name}.bak-");
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().starts_with(&prefix))
                .unwrap_or(false)
        })
        .collect();
    found.sort();
    found
}
