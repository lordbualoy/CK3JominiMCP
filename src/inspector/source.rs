//! Document inspection tools: entry/block inspection, field listing, key
//! search, source ranges and file outlines.

use crate::document::manager::DocumentManager;
use crate::inspector::entries::{
    Container, item_block, item_infos, resolve_block_path, resolve_entry,
};
use crate::inspector::views::{
    EntrySummary, ItemView, OutlineEntry, build_item_view, build_outline,
};
use crate::mcp::errors::AppError;
use crate::parser::decode_bytes;
use crate::parser::diagnostics::{RangeJson, offset_range_json, range_json};
use crate::parser::truncate_preview;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default depth for `inspect_entry` / `get_file_outline`.
pub const DEFAULT_INSPECT_DEPTH: usize = 2;
/// Maximum depth accepted by inspection tools.
pub const MAX_INSPECT_DEPTH: usize = 16;
/// Default maximum children returned per block.
pub const DEFAULT_MAX_ITEMS_PER_BLOCK: usize = 200;
/// Maximum characters returned by `get_source_range` by default.
pub const SOURCE_RANGE_TEXT_CHARS: usize = 20_000;

fn clamp_depth(depth: Option<usize>, default: usize) -> usize {
    depth.unwrap_or(default).min(MAX_INSPECT_DEPTH)
}

fn clamp_max_items(manager: &DocumentManager, value: Option<usize>) -> usize {
    let upper = manager.config().max_result_limit.max(1);
    value.unwrap_or(DEFAULT_MAX_ITEMS_PER_BLOCK).clamp(1, upper)
}

fn clamp_max_results(manager: &DocumentManager, value: Option<usize>, default: usize) -> usize {
    let upper = manager.config().max_result_limit.max(1);
    value.unwrap_or(default).clamp(1, upper)
}

// ----------------------------------------------------------------------
// inspect_entry
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct InspectEntryArgs {
    pub document_id: String,
    pub entry_id: String,
    /// Additional block levels of children to expand (default 2, max 16).
    #[serde(default)]
    pub depth: Option<usize>,
    /// Include exact entry source text (default true).
    #[serde(default)]
    pub include_source: Option<bool>,
    /// Maximum children listed per block (default 200).
    #[serde(default)]
    pub max_items_per_block: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectEntryData {
    pub entry_id: String,
    pub parent_entry_id: String,
    /// Canonical user-facing path segments from the root to this entry.
    pub path: Vec<String>,
    pub range: RangeJson,
    pub item: ItemView,
}

pub fn inspect_entry(
    manager: &DocumentManager,
    args: &InspectEntryArgs,
) -> Result<InspectEntryData, AppError> {
    let depth = clamp_depth(args.depth, DEFAULT_INSPECT_DEPTH);
    let include_source = args.include_source.unwrap_or(true);
    let max_items = clamp_max_items(manager, args.max_items_per_block);
    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        let resolved = resolve_entry(state, &args.entry_id).map_err(|error| {
            error.with_document_meta(&session.document_id, session.version, &session.display_path)
        })?;
        let view = build_item_view(
            state,
            &resolved.item,
            &resolved.info,
            depth,
            max_items,
            include_source,
        );
        Ok(InspectEntryData {
            entry_id: resolved.entry_id,
            parent_entry_id: resolved.parent_entry_id,
            path: resolved.user_path,
            range: resolved.info.range,
            item: view,
        })
    })
}

// ----------------------------------------------------------------------
// inspect_block
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct InspectBlockArgs {
    pub document_id: String,
    /// Decoded block path segments; empty/omitted means the document root.
    #[serde(default)]
    pub block_path: Vec<String>,
    /// Additional block levels of children to expand per item (default 1).
    #[serde(default)]
    pub depth: Option<usize>,
    /// Include exact item source text (default false).
    #[serde(default)]
    pub include_source: Option<bool>,
    /// Maximum direct items listed (default 200).
    #[serde(default)]
    pub max_items_per_block: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectBlockData {
    pub entry_id: String,
    /// Canonical user-facing block path segments.
    pub block_path: Vec<String>,
    pub range: RangeJson,
    pub closed: bool,
    pub is_empty: bool,
    pub item_count: usize,
    pub items_truncated: bool,
    pub items: Vec<ItemView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

fn container_range_json(
    state: &crate::parser::jomini::ParsedState,
    container: &Container<'_, '_>,
) -> RangeJson {
    if container.is_root() {
        offset_range_json(
            state.source.as_ref(),
            &state.line_index,
            0,
            state.source.len(),
        )
    } else {
        range_json(state.source.as_ref(), &state.line_index, container.range())
    }
}

pub fn inspect_block(
    manager: &DocumentManager,
    args: &InspectBlockArgs,
) -> Result<InspectBlockData, AppError> {
    let depth = clamp_depth(args.depth, 1);
    let include_source = args.include_source.unwrap_or(false);
    let max_items = clamp_max_items(manager, args.max_items_per_block);
    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        let resolved = resolve_block_path(state, &args.block_path).map_err(|error| {
            error.with_document_meta(&session.document_id, session.version, &session.display_path)
        })?;
        let block_path = resolved.segments.clone();
        let items = resolved.container.items();
        let infos = item_infos(state, &resolved.container, &resolved.entry_id);
        let take = items.len().min(max_items);
        let mut views = Vec::with_capacity(take);
        for (item, info) in items.iter().zip(infos.iter()).take(take) {
            views.push(build_item_view(
                state,
                item,
                info,
                depth,
                max_items,
                include_source,
            ));
        }
        Ok(InspectBlockData {
            entry_id: resolved.entry_id,
            block_path,
            range: container_range_json(state, &resolved.container),
            closed: resolved.container.is_closed(),
            is_empty: items.is_empty(),
            item_count: items.len(),
            items_truncated: take < items.len(),
            items: views,
            header: resolved.header,
        })
    })
}

// ----------------------------------------------------------------------
// list_fields
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ListFieldsArgs {
    pub document_id: String,
    /// Decoded block path segments; empty/omitted means the document root.
    #[serde(default)]
    pub block_path: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListFieldsData {
    pub entry_id: String,
    pub block_path: Vec<String>,
    pub range: RangeJson,
    pub field_count: usize,
    pub item_count: usize,
    pub fields: Vec<EntrySummary>,
}

pub fn list_fields(
    manager: &DocumentManager,
    args: &ListFieldsArgs,
) -> Result<ListFieldsData, AppError> {
    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        let resolved = resolve_block_path(state, &args.block_path).map_err(|error| {
            error.with_document_meta(&session.document_id, session.version, &session.display_path)
        })?;
        let items = resolved.container.items();
        let infos = item_infos(state, &resolved.container, &resolved.entry_id);
        let fields: Vec<EntrySummary> = infos
            .iter()
            .filter(|info| info.item_kind == "field")
            .map(|info| info.summary())
            .collect();
        Ok(ListFieldsData {
            entry_id: resolved.entry_id,
            block_path: resolved.segments,
            range: container_range_json(state, &resolved.container),
            field_count: fields.len(),
            item_count: items.len(),
            fields,
        })
    })
}

// ----------------------------------------------------------------------
// find_key
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindKeyArgs {
    pub document_id: String,
    pub key: String,
    /// Block to start from (default root).
    #[serde(default)]
    pub block_path: Option<Vec<String>>,
    /// Search nested blocks recursively (default true).
    #[serde(default)]
    pub recursive: Option<bool>,
    /// Treat `key` as a substring pattern rather than an exact key (default false).
    #[serde(default)]
    pub substring: Option<bool>,
    /// Case-sensitive matching (default true).
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    /// Maximum matches returned (default 100).
    #[serde(default)]
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyMatch {
    pub entry_id: String,
    pub parent_entry_id: String,
    pub path: Vec<String>,
    pub key: String,
    pub key_raw: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    pub value_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    pub occurrence: usize,
    pub range: RangeJson,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindKeyData {
    pub entry_id: String,
    pub key: String,
    pub block_path: Vec<String>,
    pub recursive: bool,
    pub substring: bool,
    pub case_sensitive: bool,
    pub max_results: usize,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub matches: Vec<KeyMatch>,
}

fn key_matches(candidate: &str, needle: &str, substring: bool, case_sensitive: bool) -> bool {
    let (candidate_cmp, needle_cmp) = if case_sensitive {
        (candidate.to_string(), needle.to_string())
    } else {
        (candidate.to_ascii_lowercase(), needle.to_ascii_lowercase())
    };
    if substring {
        candidate_cmp.contains(&needle_cmp)
    } else {
        candidate_cmp == needle_cmp
    }
}

struct KeySearch<'s, 'k> {
    state: &'s crate::parser::jomini::ParsedState,
    key: &'k str,
    substring: bool,
    case_sensitive: bool,
    recursive: bool,
    max_results: usize,
    matches: Vec<KeyMatch>,
    match_count: usize,
    truncated: bool,
}

impl<'s, 'k> KeySearch<'s, 'k> {
    fn walk(
        &mut self,
        container: &Container<'_, '_>,
        entry_id: &str,
        segments: &[String],
        depth: usize,
    ) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let infos = item_infos(self.state, container, entry_id);
        let items = container.items();
        for (item, info) in items.iter().zip(infos.iter()) {
            if info.item_kind == "field"
                && let Some(key) = info.key.as_deref()
                && key_matches(key, self.key, self.substring, self.case_sensitive)
            {
                self.match_count += 1;
                if self.matches.len() < self.max_results {
                    let mut path = segments.to_vec();
                    path.push(info.user_segment.clone());
                    self.matches.push(KeyMatch {
                        entry_id: info.entry_id.clone(),
                        parent_entry_id: entry_id.to_string(),
                        path,
                        key: key.to_string(),
                        key_raw: info.key_raw.clone().unwrap_or_default(),
                        operator: info.operator.clone(),
                        value_kind: info.value_kind.clone(),
                        value_preview: info.value_preview.clone(),
                        occurrence: info.occurrence.unwrap_or(0),
                        range: info.range.clone(),
                    });
                } else {
                    self.truncated = true;
                }
            }
            if self.recursive
                && let Some((block, _)) = item_block(item)
            {
                let mut child_segments = segments.to_vec();
                child_segments.push(info.user_segment.clone());
                self.walk(
                    &Container::Block(block),
                    &info.entry_id,
                    &child_segments,
                    depth + 1,
                );
            }
        }
    }
}

pub fn find_key(manager: &DocumentManager, args: &FindKeyArgs) -> Result<FindKeyData, AppError> {
    if args.key.is_empty() {
        return Err(AppError::invalid_params("key must not be empty"));
    }
    let recursive = args.recursive.unwrap_or(true);
    let substring = args.substring.unwrap_or(false);
    let case_sensitive = args.case_sensitive.unwrap_or(true);
    let max_results = clamp_max_results(manager, args.max_results, 100);
    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        let block_path = args.block_path.clone().unwrap_or_default();
        let resolved = resolve_block_path(state, &block_path).map_err(|error| {
            error.with_document_meta(&session.document_id, session.version, &session.display_path)
        })?;
        let mut search = KeySearch {
            state,
            key: &args.key,
            substring,
            case_sensitive,
            recursive,
            max_results,
            matches: Vec::new(),
            match_count: 0,
            truncated: false,
        };
        search.walk(
            &resolved.container,
            &resolved.entry_id,
            &resolved.segments,
            0,
        );
        Ok(FindKeyData {
            entry_id: resolved.entry_id,
            key: args.key.clone(),
            block_path: resolved.segments,
            recursive,
            substring,
            case_sensitive,
            max_results,
            match_count: search.match_count,
            returned: search.matches.len(),
            truncated: search.truncated,
            matches: search.matches,
        })
    })
}

// ----------------------------------------------------------------------
// get_source_range
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetSourceRangeArgs {
    pub document_id: String,
    /// Target entry ID (`root/...`). Mutually exclusive with `block_path`.
    #[serde(default)]
    pub entry_id: Option<String>,
    /// Target block path. Mutually exclusive with `entry_id`.
    #[serde(default)]
    pub block_path: Option<Vec<String>>,
    /// Include the exact source text (default true).
    #[serde(default)]
    pub include_text: Option<bool>,
    /// Exact source range start byte offset (requires `end`).
    #[serde(default)]
    pub start: Option<usize>,
    /// Exact source range end byte offset, exclusive (requires `start`).
    #[serde(default)]
    pub end: Option<usize>,
    /// Select a top-level entry by stable `{key, occurrence}` selector.
    #[serde(default)]
    pub selector: Option<crate::entry_ops::EntrySelector>,
    /// Optional expected version; mismatches return STALE_SOURCE_RANGE.
    #[serde(default)]
    pub version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRangeData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_path: Option<Vec<String>>,
    pub range: RangeJson,
    pub source_length: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_truncated: Option<bool>,
}

pub fn get_source_range(
    manager: &DocumentManager,
    args: &GetSourceRangeArgs,
) -> Result<SourceRangeData, AppError> {
    if args.entry_id.is_some() && args.block_path.is_some() {
        return Err(AppError::invalid_params(
            "specify at most one of entry_id and block_path",
        ));
    }
    let has_exact = args.start.is_some() || args.end.is_some();
    let target_count = usize::from(args.entry_id.is_some())
        + usize::from(args.block_path.is_some())
        + usize::from(args.selector.is_some())
        + usize::from(has_exact);
    if target_count > 1 {
        return Err(AppError::invalid_params(
            "specify only one target: entry_id, block_path, selector or start/end",
        ));
    }
    let include_text = args.include_text.unwrap_or(true);
    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        if let Some(expected) = args.version
            && expected != session.version
        {
            return Err(AppError::new(
                crate::mcp::errors::ErrorCode::StaleSourceRange,
                format!(
                    "document '{}' is at version {} but the request expected version {}",
                    session.document_id, session.version, expected
                ),
            )
            .with_details(serde_json::json!({
                "expected_version": expected,
                "current_version": session.version,
                "document_id": session.document_id,
                "version": session.version,
                "path": session.display_path,
            }))
            .with_document_meta(
                &session.document_id,
                session.version,
                &session.display_path,
            ));
        }
        let (entry_id, block_path, range) = if has_exact {
            let (Some(start), Some(end)) = (args.start, args.end) else {
                return Err(AppError::new(
                    crate::mcp::errors::ErrorCode::InvalidSourceRange,
                    "both start and end are required for an exact source range",
                )
                .with_details(serde_json::json!({
                    "start": args.start,
                    "end": args.end,
                    "source_length": state.source.len(),
                }))
                .with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                ));
            };
            if start > end || end > state.source.len() {
                return Err(AppError::new(
                    crate::mcp::errors::ErrorCode::InvalidSourceRange,
                    format!(
                        "source range {start}..{end} is invalid for document '{}' of length {}",
                        session.document_id,
                        state.source.len()
                    ),
                )
                .with_details(serde_json::json!({
                    "start": start,
                    "end": end,
                    "source_length": state.source.len(),
                }))
                .with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                ));
            }
            let range = offset_range_json(state.source.as_ref(), &state.line_index, start, end);
            (None, None, range)
        } else if let Some(selector) = &args.selector {
            let selected =
                crate::entry_ops::resolve_top_level_selector(state, selector).map_err(|error| {
                    error.with_document_meta(
                        &session.document_id,
                        session.version,
                        &session.display_path,
                    )
                })?;
            (Some(selected.entry_id), None, selected.range)
        } else if let Some(entry_id) = args.entry_id.as_deref() {
            let resolved = resolve_entry(state, entry_id).map_err(|error| {
                error.with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                )
            })?;
            (Some(resolved.entry_id), None, resolved.info.range)
        } else {
            let raw_path = args.block_path.clone().unwrap_or_default();
            let resolved = resolve_block_path(state, &raw_path).map_err(|error| {
                error.with_document_meta(
                    &session.document_id,
                    session.version,
                    &session.display_path,
                )
            })?;
            let range = container_range_json(state, &resolved.container);
            (Some(resolved.entry_id), Some(resolved.segments), range)
        };
        let (text, text_truncated) = if include_text {
            let start = range.start.min(state.source.len());
            let end = range.end.min(state.source.len()).max(start);
            let decoded = decode_bytes(&state.source[start..end]);
            let truncated = decoded.chars().count() > SOURCE_RANGE_TEXT_CHARS;
            let text = if truncated {
                truncate_preview(&decoded, SOURCE_RANGE_TEXT_CHARS)
            } else {
                decoded
            };
            (Some(text), Some(truncated))
        } else {
            (None, None)
        };
        Ok(SourceRangeData {
            entry_id,
            block_path,
            range,
            source_length: state.source.len(),
            version: Some(session.version),
            text,
            text_truncated,
        })
    })
}

// ----------------------------------------------------------------------
// get_file_outline
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetFileOutlineArgs {
    pub document_id: String,
    /// Outline depth (default 2, max 16). 0 lists only top-level entries.
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Maximum outline entries returned (default server max result limit).
    #[serde(default)]
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOutlineData {
    pub max_depth: usize,
    pub max_entries: usize,
    pub entries: Vec<OutlineEntry>,
    pub items_visited: usize,
    pub entries_returned: usize,
    pub truncated: bool,
}

pub fn get_file_outline(
    manager: &DocumentManager,
    args: &GetFileOutlineArgs,
) -> Result<FileOutlineData, AppError> {
    let max_depth = clamp_depth(args.max_depth, DEFAULT_INSPECT_DEPTH);
    let upper = manager.config().max_result_limit.max(1);
    let max_entries = args
        .max_entries
        .unwrap_or(manager.config().max_result_limit)
        .clamp(1, upper);
    manager.with_document_read(&args.document_id, |session| {
        let outline = build_outline(&session.state, max_depth, max_entries);
        Ok(FileOutlineData {
            max_depth,
            max_entries,
            entries: outline.entries,
            items_visited: outline.items_visited,
            entries_returned: outline.entries_returned,
            truncated: outline.truncated,
        })
    })
}
