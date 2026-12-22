//! Serializable inspection views built from entry metadata.

use crate::inspector::entries::{Container, ItemInfo, item_block, item_infos};
use crate::parser::diagnostics::RangeJson;
use crate::parser::jomini::ParsedState;
use crate::parser::{decode_bytes, truncate_preview};
use jomini::text::syntax::Item;
use serde::{Deserialize, Serialize};

/// Maximum characters of entry source included in `inspect_entry`.
pub const SOURCE_PREVIEW_CHARS: usize = 4000;

/// Compact description of one container item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntrySummary {
    pub entry_id: String,
    /// `field`, `value`, `parameter`, `undefined_parameter`, `code`,
    /// `interpolation`, `reader_directive` or `other`.
    pub item_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// `scalar`, `block`, `headered_block`, `calc`, `parameter`, `code`,
    /// `interpolation`, `reader_directive`, `operator`, `none` or `other`.
    pub value_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    pub range: RangeJson,
    pub child_count: usize,
    pub has_children: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<usize>,
}

/// One node of the hierarchical file outline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutlineEntry {
    #[serde(flatten)]
    pub summary: EntrySummary,
    /// Included child entries; empty when the entry is a leaf, when `max_depth`
    /// cut the traversal, or when `max_entries` was reached.
    pub children: Vec<OutlineEntry>,
    /// True when the entry has children that are not included below.
    pub children_truncated: bool,
}

/// Detailed view of one item. Blocks include their children when the
/// requested depth allows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemView {
    pub entry_id: String,
    pub item_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_quoted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    pub value_kind: String,
    /// Decoded scalar value when the value is a scalar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Raw scalar token (including quotes for quoted strings) when scalar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    /// Header of a headered block / name of a parameter, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<usize>,
    pub range: RangeJson,
    /// Exact source text, present when `include_source` was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_truncated: Option<bool>,
    /// Whether a block value has a physical closing brace in the source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
    pub child_count: usize,
    /// Included children (only for block-like values and when depth allows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<ItemView>>,
    /// True when children exist but are not fully listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children_truncated: Option<bool>,
}

/// Build the detailed view for `item` using its precomputed metadata.
/// `depth` is the number of additional block levels to expand (0 = no
/// children arrays); at most `max_items` children are included per block.
pub fn build_item_view(
    state: &ParsedState,
    item: &Item<'_, '_>,
    info: &ItemInfo,
    depth: usize,
    max_items: usize,
    include_source: bool,
) -> ItemView {
    let source = state.source.as_ref();
    let end = info.range_end.min(source.len());
    let start = info.range_start.min(end);
    let (source_text, source_truncated) = if include_source {
        let text = decode_bytes(&source[start..end]);
        let truncated = text.chars().count() > SOURCE_PREVIEW_CHARS;
        let text = if truncated {
            truncate_preview(&text, SOURCE_PREVIEW_CHARS)
        } else {
            text
        };
        (Some(text), Some(truncated))
    } else {
        (None, None)
    };

    let mut view = ItemView {
        entry_id: info.entry_id.clone(),
        item_kind: info.item_kind.clone(),
        key: info.key.clone(),
        key_raw: info.key_raw.clone(),
        key_quoted: info.key.as_ref().map(|_| info.key_quoted),
        operator: info.operator.clone(),
        value_kind: info.value_kind.clone(),
        value: info.value.clone(),
        value_raw: info.value_raw.clone(),
        value_preview: info.value_preview.clone(),
        header: info.header.clone(),
        occurrence: info.occurrence,
        range: info.range.clone(),
        source: source_text,
        source_truncated,
        closed: info.closed,
        child_count: info.child_count,
        children: None,
        children_truncated: None,
    };

    if let Some((block, _)) = item_block(item) {
        if depth > 0 {
            let child_container = Container::Block(block);
            let child_items = child_container.items();
            let child_infos = item_infos(state, &child_container, &info.entry_id);
            let take = max_items.min(child_items.len());
            let mut children = Vec::with_capacity(take);
            for (child, child_info) in child_items.iter().zip(child_infos.iter()).take(take) {
                children.push(build_item_view(
                    state,
                    child,
                    child_info,
                    depth - 1,
                    max_items,
                    include_source,
                ));
            }
            let truncated = take < child_items.len();
            view.children = Some(children);
            view.children_truncated = Some(truncated);
        } else if info.child_count > 0 {
            view.children_truncated = Some(true);
        }
    }
    view
}

/// Partial outline with entry budget accounting.
pub struct OutlineData {
    pub entries: Vec<OutlineEntry>,
    pub items_visited: usize,
    pub entries_returned: usize,
    pub truncated: bool,
}

struct OutlineCollector {
    max_entries: usize,
    returned: usize,
    visited: usize,
    truncated: bool,
}

impl OutlineCollector {
    /// Returns `(entries, budget_exhausted)`.
    fn level(
        &mut self,
        state: &ParsedState,
        container: &Container<'_, '_>,
        prefix: &str,
        depth_left: usize,
    ) -> (Vec<OutlineEntry>, bool) {
        let items = container.items();
        let infos = item_infos(state, container, prefix);
        let mut out = Vec::new();
        for (item, info) in items.iter().zip(infos.iter()) {
            self.visited += 1;
            if self.returned >= self.max_entries {
                self.truncated = true;
                return (out, true);
            }
            self.returned += 1;
            let mut entry = OutlineEntry {
                summary: info.summary(),
                children: Vec::new(),
                children_truncated: false,
            };
            if info.has_children {
                if depth_left == 0 {
                    entry.children_truncated = true;
                } else if let Some((block, _)) = item_block(item) {
                    let child_container = Container::Block(block);
                    let (children, exhausted) =
                        self.level(state, &child_container, &info.entry_id, depth_left - 1);
                    let missing = children.len() < info.child_count;
                    entry.children = children;
                    entry.children_truncated = missing || exhausted;
                    out.push(entry);
                    if exhausted {
                        return (out, true);
                    }
                    continue;
                }
            }
            out.push(entry);
        }
        (out, false)
    }
}

/// Build the hierarchical outline from the document root.
pub fn build_outline(state: &ParsedState, max_depth: usize, max_entries: usize) -> OutlineData {
    let tree = state.tree();
    let root = Container::from_tree(tree);
    let mut collector = OutlineCollector {
        max_entries,
        returned: 0,
        visited: 0,
        truncated: false,
    };
    let (entries, _exhausted) = collector.level(state, &root, "root", max_depth);
    let entries_returned = collector.returned;
    let items_visited = collector.visited;
    let truncated = collector.truncated;
    OutlineData {
        entries,
        items_visited,
        entries_returned,
        truncated,
    }
}
