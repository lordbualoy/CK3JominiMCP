//! Source and structural diffs between documents and top-level entries.

use crate::document::manager::DocumentManager;
use crate::entry_ops::{EntrySelector, list_top_level_entries, resolve_top_level_selector};
use crate::filesystem::storage::{hash_bytes, hash_hex};
use crate::inspector::compare::{StructuralDifference, TopLevelDiff, compare_states_entries};
use crate::mcp::errors::AppError;
use crate::parser::diagnostics::{RangeJson, offset_range_json};
use crate::parser::jomini::ParsedState;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct DiffDocumentsArgs {
    #[serde(default)]
    pub left_root: Option<String>,
    #[serde(default)]
    pub left_path: Option<String>,
    #[serde(default)]
    pub left_document_id: Option<String>,
    #[serde(default)]
    pub right_root: Option<String>,
    #[serde(default)]
    pub right_path: Option<String>,
    #[serde(default)]
    pub right_document_id: Option<String>,
    /// Context lines around each unified-diff hunk.
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Maximum number of changed regions returned.
    #[serde(default)]
    pub max_regions: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct DiffEntriesArgs {
    #[serde(default)]
    pub left_root: Option<String>,
    #[serde(default)]
    pub left_path: Option<String>,
    #[serde(default)]
    pub left_document_id: Option<String>,
    pub left_selector: EntrySelector,
    #[serde(default)]
    pub right_root: Option<String>,
    #[serde(default)]
    pub right_path: Option<String>,
    #[serde(default)]
    pub right_document_id: Option<String>,
    pub right_selector: EntrySelector,
    /// Context lines around each unified-diff hunk.
    #[serde(default)]
    pub context_lines: Option<usize>,
    #[serde(default)]
    pub max_differences: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SideInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub content_hash: String,
    pub line_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedRegion {
    pub left_start: usize,
    pub left_end: usize,
    pub right_start: usize,
    pub right_end: usize,
    pub left_range: RangeJson,
    pub right_range: RangeJson,
    pub left_text: String,
    pub right_text: String,
    pub left_top_level_keys: Vec<String>,
    pub right_top_level_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffDocumentsResult {
    pub left: SideInfo,
    pub right: SideInfo,
    pub identical: bool,
    pub unified_diff: String,
    pub additions: usize,
    pub deletions: usize,
    pub changed_regions: Vec<ChangedRegion>,
    pub regions_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffEntriesResult {
    pub left: SideInfo,
    pub right: SideInfo,
    pub left_entry_id: String,
    pub right_entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_key: Option<String>,
    pub identical_source: bool,
    pub identical_structure: bool,
    pub top_level: TopLevelDiff,
    pub structural_differences: Vec<StructuralDifference>,
    pub structural_differences_truncated: bool,
    pub left_source: String,
    pub right_source: String,
    pub unified_diff: String,
    pub additions: usize,
    pub deletions: usize,
}

struct LoadedSide {
    info: SideInfo,
    source: Arc<[u8]>,
    state: ParsedState,
}

fn load_side(
    manager: &DocumentManager,
    document_id: Option<&str>,
    root: Option<&str>,
    path: Option<&str>,
    role: &str,
) -> Result<LoadedSide, AppError> {
    let (document_id, root_name, relative_path, version, source) =
        if let Some(id) = document_id.filter(|id| !id.trim().is_empty()) {
            let status = manager
                .get_document_status(id)
                .map_err(AppError::map_document_not_open)?;
            let source = manager
                .document_source(id)
                .map_err(AppError::map_document_not_open)?
                .source;
            (
                Some(status.document_id),
                status.root_name,
                status.relative_path,
                Some(status.version),
                source,
            )
        } else {
            let root = root
                .filter(|root| !root.trim().is_empty())
                .ok_or_else(|| AppError::invalid_params(format!("{role}_root is required")))?;
            let path = path
                .filter(|path| !path.trim().is_empty())
                .ok_or_else(|| AppError::invalid_params(format!("{role}_path is required")))?;
            let resolved = manager.policy().resolve_file_in_root(root, path)?;
            let (source, open_id, version, _) =
                manager.source_bytes_for_canonical(&resolved.canonical)?;
            (
                open_id,
                Some(root.to_string()),
                resolved.relative_path,
                version,
                source,
            )
        };
    let state = ParsedState::parse(source.clone());
    let info = SideInfo {
        root: root_name,
        relative_path,
        document_id,
        version,
        content_hash: hash_hex(&hash_bytes(source.as_ref())),
        line_count: state.line_index.line_count() as usize,
    };
    Ok(LoadedSide {
        info,
        source,
        state,
    })
}

fn keys_in_range(loaded: &LoadedSide, start: usize, end: usize) -> Vec<String> {
    let entries = list_top_level_entries(&loaded.state);
    let mut keys = Vec::new();
    for entry in entries {
        let overlaps = if start == end {
            entry.start <= start && start <= entry.end
        } else {
            entry.end > start && entry.start < end
        };
        if overlaps {
            keys.push(entry.key.unwrap_or_else(|| format!("#{}", entry.index)));
        }
    }
    keys
}

fn line_start_offsets(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

fn offset_for_line(starts: &[usize], line: usize) -> usize {
    if line >= starts.len() {
        *starts.last().unwrap_or(&0)
    } else {
        starts[line]
    }
}

fn changed_regions(
    left: &LoadedSide,
    right: &LoadedSide,
    max_regions: usize,
) -> (Vec<ChangedRegion>, bool) {
    let left_text = String::from_utf8_lossy(left.source.as_ref());
    let right_text = String::from_utf8_lossy(right.source.as_ref());
    let left_str = left_text.as_ref();
    let right_str = right_text.as_ref();
    let diff = similar::TextDiff::from_lines(left_str, right_str);
    let left_starts = line_start_offsets(left_str);
    let right_starts = line_start_offsets(right_str);
    let mut regions = Vec::new();
    let mut truncated = false;
    for group in diff.grouped_ops(0) {
        if regions.len() >= max_regions {
            truncated = true;
            break;
        }
        let mut left_start_line = usize::MAX;
        let mut left_end_line = 0usize;
        let mut right_start_line = usize::MAX;
        let mut right_end_line = 0usize;
        for op in &group {
            let (ls, le) = (op.old_range().start, op.old_range().end);
            let (rs, re) = (op.new_range().start, op.new_range().end);
            left_start_line = left_start_line.min(ls);
            left_end_line = left_end_line.max(le);
            right_start_line = right_start_line.min(rs);
            right_end_line = right_end_line.max(re);
        }
        if left_start_line == usize::MAX {
            left_start_line = 0;
        }
        if right_start_line == usize::MAX {
            right_start_line = 0;
        }
        let left_start = offset_for_line(&left_starts, left_start_line);
        let left_end = offset_for_line(&left_starts, left_end_line);
        let right_start = offset_for_line(&right_starts, right_start_line);
        let right_end = offset_for_line(&right_starts, right_end_line);
        regions.push(ChangedRegion {
            left_start,
            left_end,
            right_start,
            right_end,
            left_range: offset_range_json(
                left.source.as_ref(),
                &left.state.line_index,
                left_start,
                left_end,
            ),
            right_range: offset_range_json(
                right.source.as_ref(),
                &right.state.line_index,
                right_start,
                right_end,
            ),
            left_text: left_str[left_start..left_end].to_string(),
            right_text: right_str[right_start..right_end].to_string(),
            left_top_level_keys: keys_in_range(left, left_start, left_end),
            right_top_level_keys: keys_in_range(right, right_start, right_end),
        });
    }
    (regions, truncated)
}

pub fn diff_documents(
    manager: &DocumentManager,
    args: &DiffDocumentsArgs,
) -> Result<DiffDocumentsResult, AppError> {
    let left = load_side(
        manager,
        args.left_document_id.as_deref(),
        args.left_root.as_deref(),
        args.left_path.as_deref(),
        "left",
    )?;
    let right = load_side(
        manager,
        args.right_document_id.as_deref(),
        args.right_root.as_deref(),
        args.right_path.as_deref(),
        "right",
    )?;
    let context = args.context_lines.unwrap_or(3).min(20);
    let max_regions = args.max_regions.unwrap_or(200).clamp(1, 5000);
    let identical = left.source.as_ref() == right.source.as_ref();
    let diff = crate::editor::diff::unified_diff(
        left.source.as_ref(),
        right.source.as_ref(),
        "document",
        context,
        crate::editor::diff::DEFAULT_MAX_DIFF_CHARS,
    );
    let (changed_regions, regions_truncated) = if identical {
        (Vec::new(), false)
    } else {
        changed_regions(&left, &right, max_regions)
    };
    Ok(DiffDocumentsResult {
        left: left.info,
        right: right.info,
        identical,
        unified_diff: diff.unified,
        additions: diff.additions,
        deletions: diff.deletions,
        changed_regions,
        regions_truncated,
    })
}

pub fn diff_entries(
    manager: &DocumentManager,
    args: &DiffEntriesArgs,
) -> Result<DiffEntriesResult, AppError> {
    let left = load_side(
        manager,
        args.left_document_id.as_deref(),
        args.left_root.as_deref(),
        args.left_path.as_deref(),
        "left",
    )?;
    let right = load_side(
        manager,
        args.right_document_id.as_deref(),
        args.right_root.as_deref(),
        args.right_path.as_deref(),
        "right",
    )?;
    let left_entry = resolve_top_level_selector(&left.state, &args.left_selector)?;
    let right_entry = resolve_top_level_selector(&right.state, &args.right_selector)?;
    let left_bytes = &left.source[left_entry.start..left_entry.end];
    let right_bytes = &right.source[right_entry.start..right_entry.end];
    let identical_source = left_bytes == right_bytes;
    let context = args.context_lines.unwrap_or(3).min(20);
    let upper = manager.config().max_result_limit.max(1);
    let max_differences = args.max_differences.unwrap_or(200).clamp(1, upper);
    let (identical_structure, structural_differences, structural_differences_truncated, top_level) =
        compare_states_entries(
            &left.state,
            &right.state,
            &left_entry.entry_id,
            &right_entry.entry_id,
            max_differences,
        )?;
    let diff = crate::editor::diff::unified_diff(
        left_bytes,
        right_bytes,
        &format!(
            "{}:{}",
            left.info.relative_path.as_deref().unwrap_or("left"),
            left_entry.entry_id
        ),
        context,
        crate::editor::diff::DEFAULT_MAX_DIFF_CHARS,
    );
    Ok(DiffEntriesResult {
        left: left.info,
        right: right.info,
        left_entry_id: left_entry.entry_id,
        right_entry_id: right_entry.entry_id,
        left_key: left_entry.key,
        right_key: right_entry.key,
        identical_source,
        identical_structure,
        top_level,
        structural_differences,
        structural_differences_truncated,
        left_source: crate::parser::decode_bytes(left_bytes),
        right_source: crate::parser::decode_bytes(right_bytes),
        unified_diff: diff.unified,
        additions: diff.additions,
        deletions: diff.deletions,
    })
}
