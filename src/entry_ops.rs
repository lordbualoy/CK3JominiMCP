//! Stable top-level entry selectors, exact source extraction, and generic
//! entry copy/replace operations across roots and documents.

use crate::document::manager::{DocumentManager, SourceBytesResult};
use crate::filesystem::paths::display_path;
use crate::inspector::entries::{Container, item_infos, resolve_entry};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::decode_bytes;
use crate::parser::diagnostics::RangeJson;
use crate::parser::jomini::ParsedState;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Selector for a top-level entry. `key` + `occurrence` is the preferred
/// stable form; `entry_id` and `index` are accepted for completeness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntrySelector {
    /// Top-level entry key (field name).
    #[serde(default)]
    pub key: Option<String>,
    /// 0-based occurrence among entries with the same key. Required when the
    /// document contains duplicate keys.
    #[serde(default)]
    pub occurrence: Option<usize>,
    /// Existing entry id (`root/...`).
    #[serde(default)]
    pub entry_id: Option<String>,
    /// 0-based positional index among all top-level items.
    #[serde(default)]
    pub index: Option<usize>,
}

impl EntrySelector {
    pub fn key(key: impl Into<String>, occurrence: usize) -> Self {
        Self {
            key: Some(key.into()),
            occurrence: Some(occurrence),
            ..Self::default()
        }
    }
}

/// Resolved top-level entry with exact current-version source geometry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectedEntry {
    pub index: usize,
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_raw: Option<String>,
    pub occurrence: usize,
    pub occurrence_count: usize,
    pub item_kind: String,
    pub value_kind: String,
    pub is_block: bool,
    pub range: RangeJson,
    pub start: usize,
    pub end: usize,
}

impl SelectedEntry {
    pub fn selector(&self) -> EntrySelector {
        EntrySelector {
            key: self.key.clone(),
            occurrence: Some(self.occurrence),
            entry_id: Some(self.entry_id.clone()),
            index: None,
        }
    }
}

fn entry_from_info(
    index: usize,
    info: &crate::inspector::entries::ItemInfo,
    occurrence_count: usize,
) -> SelectedEntry {
    let is_block = matches!(info.value_kind.as_str(), "block" | "headered_block");
    SelectedEntry {
        index,
        entry_id: info.entry_id.clone(),
        key: info.key.clone(),
        key_raw: info.key_raw.clone(),
        occurrence: info.occurrence.unwrap_or(index),
        occurrence_count,
        item_kind: info.item_kind.clone(),
        value_kind: info.value_kind.clone(),
        is_block,
        range: info.range.clone(),
        start: info.range_start,
        end: info.range_end,
    }
}

/// List every top-level item of a parsed document as a selected-entry record.
pub fn list_top_level_entries(state: &ParsedState) -> Vec<SelectedEntry> {
    let tree = state.tree();
    let container = Container::from_tree(tree);
    let infos = item_infos(state, &container, "root");
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for info in &infos {
        if info.item_kind == "field"
            && let Some(key) = &info.key
        {
            *counts.entry(key.clone()).or_insert(0) += 1;
        }
    }
    infos
        .iter()
        .enumerate()
        .map(|(index, info)| {
            let count = info
                .key
                .as_ref()
                .and_then(|key| counts.get(key).copied())
                .unwrap_or(1);
            entry_from_info(index, info, count)
        })
        .collect()
}

/// Find all top-level entries whose key equals `key`.
pub fn top_level_by_key(state: &ParsedState, key: &str) -> Vec<SelectedEntry> {
    list_top_level_entries(state)
        .into_iter()
        .filter(|entry| entry.key.as_deref() == Some(key))
        .collect()
}

fn candidate_json(entry: &SelectedEntry) -> serde_json::Value {
    serde_json::json!({
        "entry_id": entry.entry_id,
        "key": entry.key,
        "occurrence": entry.occurrence,
        "item_kind": entry.item_kind,
        "value_kind": entry.value_kind,
        "range": entry.range,
    })
}

/// Resolve a top-level entry selector without ever silently choosing the first
/// of several duplicate keys.
pub fn resolve_top_level_selector(
    state: &ParsedState,
    selector: &EntrySelector,
) -> Result<SelectedEntry, AppError> {
    let entries = list_top_level_entries(state);
    if let Some(entry_id) = selector
        .entry_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    {
        let entry_id = entry_id.trim();
        if entry_id != "root" && !entry_id.starts_with("root/") {
            return Err(AppError::invalid_params(format!(
                "invalid entry_id '{entry_id}': expected 'root/...'"
            )));
        }
        // Only top-level entries are valid here; nested paths are rejected.
        let resolved = resolve_entry(state, entry_id)?;
        if resolved.parent_entry_id != "root" {
            return Err(AppError::invalid_params(format!(
                "entry '{entry_id}' is not a top-level entry"
            )));
        }
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.entry_id == resolved.entry_id)
        {
            return Ok(entry.clone());
        }
        return Err(AppError::new(
            ErrorCode::EntryNotFound,
            format!("top-level entry '{entry_id}' was not found"),
        )
        .with_details(serde_json::json!({ "entry_id": entry_id })));
    }

    if let Some(index) = selector.index {
        return entries.get(index).cloned().ok_or_else(|| {
            AppError::new(
                ErrorCode::EntryNotFound,
                format!(
                    "top-level item index {index} is out of range (document has {} top-level items)",
                    entries.len()
                ),
            )
            .with_details(serde_json::json!({
                "index": index,
                "top_level_entry_count": entries.len(),
            }))
        });
    }

    let Some(key) = selector.key.as_deref() else {
        return Err(AppError::invalid_params(
            "entry selector must specify key (optionally occurrence), entry_id, or index",
        ));
    };
    let matches: Vec<SelectedEntry> = entries
        .into_iter()
        .filter(|entry| entry.key.as_deref() == Some(key))
        .collect();
    if matches.is_empty() {
        return Err(AppError::new(
            ErrorCode::EntryNotFound,
            format!("no top-level entry with key '{key}' was found"),
        )
        .with_details(serde_json::json!({ "key": key })));
    }
    match selector.occurrence {
        Some(occurrence) => {
            if occurrence >= matches.len() {
                return Err(AppError::new(
                    ErrorCode::EntryNotFound,
                    format!(
                        "top-level entry '{key}' occurrence {occurrence} was not found ({} occurrence(s) available)",
                        matches.len()
                    ),
                )
                .with_details(serde_json::json!({
                    "key": key,
                    "occurrence": occurrence,
                    "occurrence_count": matches.len(),
                    "candidates": matches.iter().map(candidate_json).collect::<Vec<_>>(),
                })));
            }
            Ok(matches[occurrence].clone())
        }
        None => {
            if matches.len() > 1 {
                return Err(AppError::new(
                    ErrorCode::EntryAmbiguous,
                    format!(
                        "top-level key '{key}' is duplicated {} times; specify occurrence to select one",
                        matches.len()
                    ),
                )
                .with_details(serde_json::json!({
                    "key": key,
                    "duplicate_count": matches.len(),
                    "candidates": matches.iter().map(candidate_json).collect::<Vec<_>>(),
                    "hint": "pass occurrence (0-based) or an explicit entry_id",
                })));
            }
            Ok(matches[0].clone())
        }
    }
}

/// Exact source bytes of a selected entry in the current document version.
pub fn entry_source_bytes<'a>(state: &'a ParsedState, entry: &SelectedEntry) -> &'a [u8] {
    let len = state.source.len();
    let start = entry.start.min(len);
    let end = entry.end.min(len).max(start);
    &state.source[start..end]
}

/// Append an entry's exact source bytes to a destination buffer, adding only
/// separator newlines. Returns the new buffer and the entry's byte range.
pub fn append_entry(destination: &[u8], entry: &[u8]) -> (Vec<u8>, usize, usize) {
    let crlf = destination
        .windows(2)
        .rev()
        .take(4096.min(destination.len()))
        .any(|pair| pair == b"\r\n");
    let newline: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut out = Vec::with_capacity(destination.len() + entry.len() + 4);
    out.extend_from_slice(destination);
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(newline);
    }
    let start = out.len();
    out.extend_from_slice(entry);
    let end = out.len();
    if !out.ends_with(b"\n") {
        out.extend_from_slice(newline);
    }
    (out, start, end)
}

// ----------------------------------------------------------------------
// Copy / replace entry API
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct CopyEntryArgs {
    /// Source root name (`vanilla`, `mod`, `modded_vanilla`).
    #[serde(default, alias = "from_root")]
    pub source_root: Option<String>,
    /// Source path relative to `source_root`.
    #[serde(default, alias = "from_path")]
    pub source_path: Option<String>,
    /// Alternatively, an open source document id.
    #[serde(default, alias = "source_doc_id")]
    pub source_document_id: Option<String>,
    /// Selector for the source top-level entry.
    pub source_selector: EntrySelector,
    /// Destination root name.
    #[serde(default, alias = "to_root")]
    pub destination_root: Option<String>,
    /// Destination path relative to `destination_root`.
    #[serde(default, alias = "to_path")]
    pub destination_path: Option<String>,
    /// Alternatively, an open destination document id.
    #[serde(default, alias = "destination_doc_id")]
    pub destination_document_id: Option<String>,
    /// Selector for the destination entry when replacing.
    #[serde(default)]
    pub destination_selector: Option<EntrySelector>,
    /// `append` (default), `replace`, or `fail_if_exists`.
    #[serde(default, alias = "behavior", alias = "mode", alias = "on_conflict")]
    pub destination_behavior: Option<String>,
    /// Explicitly allow creating a missing destination file.
    #[serde(
        default,
        alias = "create_if_missing",
        alias = "allow_create",
        alias = "create"
    )]
    pub create_destination: Option<bool>,
    /// Optional initial replacement bytes for a newly created destination file.
    #[serde(default, alias = "destination_content")]
    pub destination_initial_content: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ReplaceEntryArgs {
    #[serde(default, alias = "from_root")]
    pub source_root: Option<String>,
    #[serde(default, alias = "from_path")]
    pub source_path: Option<String>,
    #[serde(default, alias = "source_doc_id")]
    pub source_document_id: Option<String>,
    pub source_selector: EntrySelector,
    #[serde(default, alias = "to_root")]
    pub destination_root: Option<String>,
    #[serde(default, alias = "to_path")]
    pub destination_path: Option<String>,
    #[serde(default, alias = "destination_doc_id")]
    pub destination_document_id: Option<String>,
    pub destination_selector: EntrySelector,
    #[serde(
        default,
        alias = "create_if_missing",
        alias = "allow_create",
        alias = "create"
    )]
    pub create_destination: Option<bool>,
    /// Optional expected destination document version.
    #[serde(default)]
    pub destination_version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryLocation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub occurrence: usize,
    pub occurrence_count: usize,
    pub item_kind: String,
    pub value_kind: String,
    pub range: RangeJson,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryOpResult {
    pub operation: String,
    pub source: EntryLocation,
    pub destination: EntryLocation,
    pub destination_behavior: String,
    pub created_destination_file: bool,
    pub changed: bool,
    pub entry_length: usize,
    pub entry_source: String,
    pub source_root: Option<String>,
    pub source_path: Option<String>,
    pub destination_root: Option<String>,
    pub destination_path: Option<String>,
    pub destination_selector: Option<EntrySelector>,
    pub destination_range: RangeJson,
    pub destination_entry_id: String,
    pub destination_duplicate_count: usize,
    pub document_id: String,
    pub previous_version: u64,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicates_reported: Option<serde_json::Value>,
}

struct LoadedSource {
    location: EntryLocation,
    source_root: Option<String>,
    source_path: Option<String>,
    source_bytes: Vec<u8>,
    key: Option<String>,
}

fn location_from_session(
    session: &crate::document::session::DocumentSession,
    entry: &SelectedEntry,
) -> EntryLocation {
    EntryLocation {
        root: session.root_name.clone(),
        relative_path: session.relative_path.clone(),
        document_id: Some(session.document_id.clone()),
        version: Some(session.version),
        entry_id: entry.entry_id.clone(),
        key: entry.key.clone(),
        occurrence: entry.occurrence,
        occurrence_count: entry.occurrence_count,
        item_kind: entry.item_kind.clone(),
        value_kind: entry.value_kind.clone(),
        range: entry.range.clone(),
    }
}

fn require_root<'a>(root: Option<&'a str>, field: &str) -> Result<&'a str, AppError> {
    root.filter(|root| !root.trim().is_empty())
        .map(str::trim)
        .ok_or_else(|| AppError::invalid_params(format!("{field} is required")))
}

fn load_source(
    manager: &DocumentManager,
    document_id: Option<&str>,
    root: Option<&str>,
    path: Option<&str>,
    selector: &EntrySelector,
) -> Result<LoadedSource, AppError> {
    let document_id = if let Some(id) = document_id.filter(|id| !id.trim().is_empty()) {
        id.to_string()
    } else {
        let root = require_root(root, "source_root")?;
        let path = path
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| AppError::invalid_params("source_path is required"))?;
        manager.open_document_in_root(root, path, None)?.document_id
    };
    manager
        .with_document_read(&document_id, |session| {
            let entry = resolve_top_level_selector(&session.state, selector).map_err(|error| {
                error.with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                )
            })?;
            let bytes = entry_source_bytes(&session.state, &entry).to_vec();
            let root_name = session.root_name.clone();
            let rel = session.relative_path.clone();
            Ok(LoadedSource {
                location: location_from_session(session, &entry),
                source_root: root_name,
                source_path: rel,
                source_bytes: bytes,
                key: entry.key.clone(),
            })
        })
        .map_err(AppError::map_document_not_open)
}

struct Destination {
    document_id: String,
    root: Option<String>,
    relative_path: Option<String>,
    created: bool,
}

fn resolve_destination(
    manager: &DocumentManager,
    document_id: Option<&str>,
    root: Option<&str>,
    path: Option<&str>,
    allow_create: bool,
    initial_content: Option<&[u8]>,
) -> Result<Destination, AppError> {
    if let Some(id) = document_id.filter(|id| !id.trim().is_empty()) {
        let status = manager
            .get_document_status(id)
            .map_err(AppError::map_document_not_open)?;
        if status.read_only || !status.writable {
            return Err(AppError::new(
                ErrorCode::RootReadOnly,
                format!("document '{id}' belongs to a read-only root"),
            )
            .with_details(serde_json::json!({
                "document_id": id,
                "root": status.root_name,
            })));
        }
        return Ok(Destination {
            document_id: id.to_string(),
            root: status.root_name,
            relative_path: status.relative_path,
            created: false,
        });
    }
    let root = require_root(root, "destination_root")?;
    let path = path
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| AppError::invalid_params("destination_path is required"))?;
    let root_cfg = manager.policy().root_by_name(root)?;
    if !root_cfg.writable {
        return Err(AppError::new(
            ErrorCode::RootReadOnly,
            format!("root '{root}' is read-only; writes are not allowed"),
        )
        .with_details(serde_json::json!({ "root": root })));
    }
    let resolved = manager.policy().resolve_new_in_root(root, path, false)?;
    let created = !resolved.canonical.exists();
    if created && !allow_create {
        return Err(AppError::new(
            ErrorCode::PathNotFound,
            format!(
                "'{}' does not exist in root '{}'; pass create_if_missing=true to create it",
                resolved.relative_path.as_deref().unwrap_or(path),
                root
            ),
        )
        .with_details(serde_json::json!({
            "root": root,
            "relative_path": resolved.relative_path,
            "path": resolved.relative_path,
        })));
    }
    let document_id = manager.open_or_create_in_root(root, path, allow_create, initial_content)?;
    Ok(Destination {
        document_id,
        root: Some(root.to_string()),
        relative_path: resolved.relative_path,
        created,
    })
}

fn duplicates_json(state: &ParsedState, key: &str) -> serde_json::Value {
    let matches = top_level_by_key(state, key);
    serde_json::json!({
        "key": key,
        "duplicate_count": matches.len(),
        "occurrences": matches.iter().map(|entry| serde_json::json!({
            "occurrence": entry.occurrence,
            "entry_id": entry.entry_id,
            "range": entry.range,
        })).collect::<Vec<_>>(),
    })
}

fn perform_entry_operation(
    manager: &DocumentManager,
    operation: &str,
    source: LoadedSource,
    dest: Destination,
    behavior: &str,
    destination_selector: Option<&EntrySelector>,
    expected_version: Option<u64>,
) -> Result<EntryOpResult, AppError> {
    let source_key = source.key.clone();
    // Compute the edit plan against a consistent snapshot of the destination.
    let plan = manager.with_document_read(&dest.document_id, |session| {
        let state = &session.state;
        let version = session.version;
        let len = state.source.len();
        let duplicates_before = source_key
            .as_deref()
            .map(|key| top_level_by_key(state, key).len())
            .unwrap_or(0);
        let duplicates_report = source_key
            .as_deref()
            .filter(|_| duplicates_before > 1)
            .map(|key| duplicates_json(state, key));

        match behavior {
            "append" => {
                let (new_bytes, _, _) =
                    append_entry(state.source.as_ref(), &source.source_bytes);
                Ok(Plan {
                    version,
                    start: len,
                    end: len,
                    replacement: new_bytes[len..].to_vec(),
                    result_entry_key: source_key.clone(),
                    result_occurrence: duplicates_before,
                    duplicates_report,
                    no_op: false,
                })
            }
            "fail_if_exists" => {
                if let Some(key) = source_key.as_deref() {
                    let existing = top_level_by_key(state, key);
                    if !existing.is_empty() {
                        return Err(AppError::new(
                            ErrorCode::DuplicateEntry,
                            format!(
                                "destination already contains {} top-level entry(ies) with key '{key}'",
                                existing.len()
                            ),
                        )
                        .with_details(serde_json::json!({
                            "key": key,
                            "duplicate_count": existing.len(),
                            "candidates": existing.iter().map(|entry| serde_json::json!({
                                "entry_id": entry.entry_id,
                                "occurrence": entry.occurrence,
                                "range": entry.range,
                            })).collect::<Vec<_>>(),
                        })));
                    }
                }
                let (new_bytes, _, _) = append_entry(state.source.as_ref(), &source.source_bytes);
                Ok(Plan {
                    version,
                    start: len,
                    end: len,
                    replacement: new_bytes[len..].to_vec(),
                    result_entry_key: source_key.clone(),
                    result_occurrence: duplicates_before,
                    duplicates_report,
                    no_op: false,
                })
            }
            "replace" => {
                let chosen = if let Some(selector) = destination_selector {
                    match resolve_top_level_selector(state, selector) {
                        Ok(chosen) => chosen,
                        // A brand-new destination file has no entries yet;
                        // create_destination turns the replace into an initial
                        // append of the source entry.
                        Err(error)
                            if dest.created && error.code == ErrorCode::EntryNotFound =>
                        {
                            let (new_bytes, _, _) =
                                append_entry(state.source.as_ref(), &source.source_bytes);
                            return Ok(Plan {
                                version,
                                start: len,
                                end: len,
                                replacement: new_bytes[len..].to_vec(),
                                result_entry_key: source_key.clone(),
                                result_occurrence: duplicates_before,
                                duplicates_report,
                                no_op: false,
                            });
                        }
                        Err(error) if error.code == ErrorCode::EntryNotFound => {
                            return Err(AppError::new(
                                ErrorCode::DestinationEntryNotFound,
                                error.message,
                            )
                            .with_details(error.details.unwrap_or_else(|| serde_json::json!({}))));
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    let Some(key) = source_key.as_deref() else {
                        return Err(AppError::new(
                            ErrorCode::DestinationEntryNotFound,
                            "source entry has no key; a destination_selector is required to replace",
                        ));
                    };
                    let matches = top_level_by_key(state, key);
                    match matches.len() {
                        0 => {
                            return Err(AppError::new(
                                ErrorCode::DestinationEntryNotFound,
                                format!("destination has no top-level entry with key '{key}'"),
                            )
                            .with_details(serde_json::json!({
                                "key": key,
                                "relative_path": dest.relative_path,
                            })));
                        }
                        1 => matches.into_iter().next().unwrap(),
                        _ => {
                            return Err(AppError::new(
                                ErrorCode::EntryAmbiguous,
                                format!(
                                    "destination has {} top-level entries with key '{key}'; specify destination_selector.occurrence",
                                    matches.len()
                                ),
                            )
                            .with_details(serde_json::json!({
                                "key": key,
                                "duplicate_count": matches.len(),
                                "candidates": matches.iter().map(|entry| serde_json::json!({
                                    "entry_id": entry.entry_id,
                                    "occurrence": entry.occurrence,
                                    "range": entry.range,
                                })).collect::<Vec<_>>(),
                            })));
                        }
                    }
                };
                let old = &state.source[chosen.start..chosen.end];
                let no_op = old == source.source_bytes.as_slice();
                let occ = chosen.occurrence;
                Ok(Plan {
                    version,
                    start: chosen.start,
                    end: chosen.end,
                    replacement: if no_op {
                        Vec::new()
                    } else {
                        source.source_bytes.clone()
                    },
                    result_entry_key: chosen.key.clone().or(source_key.clone()),
                    result_occurrence: occ,
                    duplicates_report,
                    no_op,
                })
            }
            other => Err(AppError::invalid_params(format!(
                "unsupported destination_behavior '{other}'; expected append, replace or fail_if_exists"
            ))),
        }
    })
    .map_err(AppError::map_document_not_open)?;

    let mut previous_version = plan.version;
    let mut changed = false;
    if !plan.no_op {
        let edit = manager.apply_source_edit(
            &dest.document_id,
            plan.start,
            plan.end,
            &plan.replacement,
            expected_version.or(Some(plan.version)),
        )?;
        previous_version = edit.previous_version;
        changed = edit.changed;
    }

    // Read the resulting entry geometry from the current in-memory version.
    let (destination_location, duplicate_count, selector) = manager
        .with_document_read(&dest.document_id, |session| {
            let state = &session.state;
            let selected = if let Some(key) = plan.result_entry_key.as_deref() {
                let matches = top_level_by_key(state, key);
                matches
                    .get(plan.result_occurrence)
                    .cloned()
                    .or_else(|| matches.last().cloned())
            } else {
                None
            };
            match selected {
                Some(entry) => {
                    let duplicate_count = entry.occurrence_count;
                    let loc = location_from_session(session, &entry);
                    let selector = EntrySelector {
                        key: entry.key.clone(),
                        occurrence: Some(entry.occurrence),
                        entry_id: Some(entry.entry_id.clone()),
                        index: None,
                    };
                    Ok((loc, duplicate_count, Some(selector)))
                }
                None => Ok((
                    EntryLocation {
                        root: session.root_name.clone(),
                        relative_path: session.relative_path.clone(),
                        document_id: Some(session.document_id.clone()),
                        version: Some(session.version),
                        entry_id: "root".to_string(),
                        key: None,
                        occurrence: 0,
                        occurrence_count: 0,
                        item_kind: "none".to_string(),
                        value_kind: "none".to_string(),
                        range: crate::parser::diagnostics::offset_range_json(
                            state.source.as_ref(),
                            &state.line_index,
                            state.source.len(),
                            state.source.len(),
                        ),
                    },
                    0,
                    None,
                )),
            }
        })
        .map_err(AppError::map_document_not_open)?;

    let version = manager
        .with_document_read(&dest.document_id, |session| Ok(session.version))
        .map_err(AppError::map_document_not_open)?;
    Ok(EntryOpResult {
        operation: operation.to_string(),
        source: source.location,
        destination: destination_location.clone(),
        destination_behavior: behavior.to_string(),
        created_destination_file: dest.created,
        changed,
        entry_length: source.source_bytes.len(),
        entry_source: decode_bytes(&source.source_bytes),
        source_root: source.source_root,
        source_path: source.source_path,
        destination_root: dest.root,
        destination_path: dest.relative_path,
        destination_selector: selector,
        destination_range: destination_location.range.clone(),
        destination_entry_id: destination_location.entry_id.clone(),
        destination_duplicate_count: duplicate_count,
        document_id: dest.document_id,
        previous_version,
        version,
        duplicates_reported: plan.duplicates_report,
    })
}

struct Plan {
    version: u64,
    start: usize,
    end: usize,
    replacement: Vec<u8>,
    result_entry_key: Option<String>,
    result_occurrence: usize,
    duplicates_report: Option<serde_json::Value>,
    no_op: bool,
}

pub fn copy_entry(
    manager: &DocumentManager,
    args: &CopyEntryArgs,
) -> Result<EntryOpResult, AppError> {
    let behavior = args
        .destination_behavior
        .as_deref()
        .unwrap_or("append")
        .trim()
        .to_ascii_lowercase();
    if !matches!(behavior.as_str(), "append" | "replace" | "fail_if_exists") {
        return Err(AppError::invalid_params(format!(
            "unsupported destination_behavior '{}'; expected append, replace or fail_if_exists",
            behavior
        )));
    }
    let source = load_source(
        manager,
        args.source_document_id.as_deref(),
        args.source_root.as_deref(),
        args.source_path.as_deref(),
        &args.source_selector,
    )?;
    let allow_create = args.create_destination.unwrap_or(false);
    let initial = args
        .destination_initial_content
        .as_deref()
        .map(str::as_bytes);
    let dest = resolve_destination(
        manager,
        args.destination_document_id.as_deref(),
        args.destination_root.as_deref(),
        args.destination_path.as_deref(),
        allow_create,
        initial,
    )?;
    perform_entry_operation(
        manager,
        "copy_entry",
        source,
        dest,
        &behavior,
        args.destination_selector.as_ref(),
        None,
    )
}

pub fn replace_entry(
    manager: &DocumentManager,
    args: &ReplaceEntryArgs,
) -> Result<EntryOpResult, AppError> {
    let source = load_source(
        manager,
        args.source_document_id.as_deref(),
        args.source_root.as_deref(),
        args.source_path.as_deref(),
        &args.source_selector,
    )?;
    let dest = resolve_destination(
        manager,
        args.destination_document_id.as_deref(),
        args.destination_root.as_deref(),
        args.destination_path.as_deref(),
        args.create_destination.unwrap_or(false),
        None,
    )?;
    if args.destination_version.is_some() {
        let current = manager
            .with_document_read(&dest.document_id, |session| Ok(session.version))
            .map_err(AppError::map_document_not_open)?;
        if let Some(expected) = args.destination_version
            && expected != current
        {
            return Err(AppError::new(
                ErrorCode::StaleSourceRange,
                format!(
                    "destination document is at version {current} but the operation expected version {expected}"
                ),
            )
            .with_details(serde_json::json!({
                "expected_version": expected,
                "current_version": current,
            })));
        }
    }
    perform_entry_operation(
        manager,
        "replace_entry",
        source,
        dest,
        "replace",
        Some(&args.destination_selector),
        args.destination_version,
    )
}

/// Source bytes for a root-relative (or open document) file, reusing the
/// in-memory cache when the file is open.
pub fn read_source_for_location(
    manager: &DocumentManager,
    root: &str,
    relative_path: &str,
) -> Result<SourceBytesResult, AppError> {
    let resolved = manager.policy().resolve_file_in_root(root, relative_path)?;
    let (bytes, doc_id, version, _) = manager.source_bytes_for_canonical(&resolved.canonical)?;
    Ok((bytes, doc_id, version, resolved.display_path.clone()))
}

/// Display helper for absolute paths in results without leaking them in
/// error details.
pub fn display_canonical(path: &std::path::Path) -> String {
    display_path(path)
}
