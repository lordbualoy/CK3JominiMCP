//! Entry context: ancestors, siblings, exact source and surrounding lines.

use crate::document::manager::DocumentManager;
use crate::inspector::entries::{Container, item_infos, resolve_block_path, resolve_entry};
use crate::inspector::source::SOURCE_RANGE_TEXT_CHARS;
use crate::inspector::views::{EntrySummary, ItemView, SOURCE_PREVIEW_CHARS, build_item_view};
use crate::mcp::errors::AppError;
use crate::parser::decode_bytes;
use crate::parser::diagnostics::RangeJson;
use crate::parser::truncate_preview;
use crate::search::text::lines_range_text;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetEntryContextArgs {
    pub document_id: String,
    pub entry_id: String,
    /// Lines of source shown before and after the entry (default 3, max 20).
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Maximum siblings listed before/after the entry (default 5, max 50).
    #[serde(default)]
    pub sibling_limit: Option<usize>,
    /// Include exact entry source text (default true).
    #[serde(default)]
    pub include_source: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AncestorInfo {
    pub entry_id: String,
    /// `root`, `field` or `value`.
    pub item_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub child_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiblingContext {
    pub before: Vec<EntrySummary>,
    pub after: Vec<EntrySummary>,
    pub before_truncated: bool,
    pub after_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceContext {
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryContextData {
    pub entry_id: String,
    pub parent_entry_id: String,
    pub path: Vec<String>,
    pub range: RangeJson,
    pub entry: ItemView,
    pub ancestors: Vec<AncestorInfo>,
    pub siblings: SiblingContext,
    pub index_in_parent: usize,
    pub sibling_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_truncated: Option<bool>,
    pub context: SourceContext,
}

pub fn get_entry_context(
    manager: &DocumentManager,
    args: &GetEntryContextArgs,
) -> Result<EntryContextData, AppError> {
    let context_lines = args.context_lines.unwrap_or(3).min(20);
    let sibling_limit = args.sibling_limit.unwrap_or(5).min(50);
    let include_source = args.include_source.unwrap_or(true);

    manager.with_document_read(&args.document_id, |session| {
        let state = &session.state;
        let source = state.source.as_ref();
        let attach = |error: AppError| {
            error.with_document_meta(&session.document_id, session.version, &session.display_path)
        };
        let resolved = resolve_entry(state, &args.entry_id).map_err(attach)?;
        let info = &resolved.info;
        let range = info.range.clone();

        // The entry itself without nested children; source is returned at the
        // top level below.
        let entry_view = build_item_view(state, &resolved.item, info, 0, 0, false);

        // Ancestors from the root down to the immediate parent.
        let mut ancestors = Vec::new();
        let root_container = Container::from_tree(state.tree());
        ancestors.push(AncestorInfo {
            entry_id: "root".to_string(),
            item_kind: "root".to_string(),
            key: None,
            operator: None,
            header: None,
            child_count: root_container.items().len(),
        });
        for depth in 1..=resolved.parent_segments.len() {
            let block =
                resolve_block_path(state, &resolved.parent_segments[..depth]).map_err(attach)?;
            let child_count = block.container.items().len();
            let (item_kind, key, operator) = match block.field {
                Some(field) => (
                    "field".to_string(),
                    Some(crate::parser::decode_scalar_value(&field.key())),
                    field
                        .op_token()
                        .map(|token| decode_bytes(token.text()).trim().to_string()),
                ),
                None => ("value".to_string(), None, None),
            };
            ancestors.push(AncestorInfo {
                entry_id: block.entry_id,
                item_kind,
                key,
                operator,
                header: block.header,
                child_count,
            });
        }

        // Siblings in the resolved parent container.
        let parent = resolve_block_path(state, &resolved.parent_segments).map_err(attach)?;
        let parent_infos = item_infos(state, &parent.container, &parent.entry_id);
        let index = info.index.min(parent_infos.len().saturating_sub(1));
        let sibling_count = parent_infos.len();
        let before_start = index.saturating_sub(sibling_limit);
        let before: Vec<EntrySummary> = parent_infos[before_start..index]
            .iter()
            .map(|sibling| sibling.summary())
            .collect();
        let after_end = index
            .saturating_add(1)
            .saturating_add(sibling_limit)
            .min(parent_infos.len());
        let after: Vec<EntrySummary> = if index < after_end {
            parent_infos[index + 1..after_end]
                .iter()
                .map(|sibling| sibling.summary())
                .collect()
        } else {
            Vec::new()
        };
        let siblings = SiblingContext {
            before,
            after,
            before_truncated: before_start > 0,
            after_truncated: after_end < parent_infos.len(),
        };

        // Exact entry source (capped).
        let (source_text, source_truncated) = if include_source {
            let start = info.range_start.min(source.len());
            let end = info.range_end.min(source.len()).max(start);
            let decoded = decode_bytes(&source[start..end]);
            let truncated = decoded.chars().count() > SOURCE_PREVIEW_CHARS;
            let text = if truncated {
                truncate_preview(&decoded, SOURCE_PREVIEW_CHARS)
            } else {
                decoded
            };
            (Some(text), Some(truncated))
        } else {
            (None, None)
        };

        // Surrounding source lines.
        let total_lines = crate::document::session::count_lines(source).max(1);
        let start_line = range.start_line.saturating_sub(context_lines).max(1);
        let end_line = range
            .end_line
            .saturating_add(context_lines)
            .min(total_lines);
        let full_text = lines_range_text(source, &state.line_index, start_line, end_line);
        let (context_text_value, context_truncated) =
            if full_text.chars().count() > SOURCE_RANGE_TEXT_CHARS {
                (truncate_preview(&full_text, SOURCE_RANGE_TEXT_CHARS), true)
            } else {
                (full_text, false)
            };

        Ok(EntryContextData {
            entry_id: resolved.entry_id,
            parent_entry_id: resolved.parent_entry_id,
            path: resolved.user_path,
            range,
            entry: entry_view,
            ancestors,
            siblings,
            index_in_parent: info.index,
            sibling_count,
            source: source_text,
            source_truncated,
            context: SourceContext {
                start_line,
                end_line,
                text: context_text_value,
                truncated: context_truncated,
            },
        })
    })
}
