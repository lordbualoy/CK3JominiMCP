//! Structural and source comparison of two entries, optionally across two
//! documents.

use crate::document::manager::DocumentManager;
use crate::editor::diff::{DEFAULT_MAX_DIFF_CHARS, DiffData, unified_diff};
use crate::inspector::entries::{Container, ResolvedEntry, item_block, item_infos, resolve_entry};
use crate::inspector::views::EntrySummary;
use crate::mcp::errors::AppError;
use crate::parser::jomini::ParsedState;
use crate::parser::{decode_bytes, decode_scalar_value, truncate_preview};
use jomini::text::syntax::{Block, Item, ScalarToken, Value as AstValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_MAX_DIFFERENCES: usize = 50;

/// Arguments for `compare_entries`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CompareEntriesArgs {
    pub document_id: String,
    /// First entry ID (`root/...`).
    pub entry_a: String,
    /// Second entry ID (`root/...`).
    pub entry_b: String,
    /// Optional second document. When omitted (or equal), both entries are
    /// resolved in `document_id`.
    #[serde(default)]
    pub document_id_b: Option<String>,
    /// Maximum structural differences returned (default 50).
    #[serde(default)]
    pub max_differences: Option<usize>,
    /// Include a unified source diff (default true).
    #[serde(default)]
    pub include_diff: Option<bool>,
    /// Context lines for the unified diff (default 3, max 10).
    #[serde(default)]
    pub diff_context: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareLocation {
    pub document_id: String,
    pub version: u64,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopLevelDiff {
    pub only_a: Vec<String>,
    pub only_b: Vec<String>,
    pub changed: Vec<String>,
    pub unchanged: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuralDifference {
    /// Path into the canonical representation, e.g. `value.items[2].key`.
    pub path: String,
    /// `changed`, `only_a`, `only_b` or `type_mismatch` (reported as `changed`).
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareEntriesData {
    /// True when the canonical structural representations are identical.
    pub equal: bool,
    /// True when the raw entry source text is byte-for-byte identical.
    pub source_equal: bool,
    pub location_a: CompareLocation,
    pub location_b: CompareLocation,
    pub entry_a: EntrySummary,
    pub entry_b: EntrySummary,
    pub top_level: TopLevelDiff,
    pub differences: Vec<StructuralDifference>,
    pub differences_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffData>,
}

// ----------------------------------------------------------------------
// Canonical structural representation
// ----------------------------------------------------------------------

fn canonical_scalar(token: &ScalarToken<'_, '_>) -> JsonValue {
    serde_json::json!({
        "kind": "scalar",
        "quoted": token.is_quoted(),
        "value": decode_scalar_value(token),
    })
}

fn raw_value(kind: &str, value: &AstValue<'_, '_>) -> JsonValue {
    serde_json::json!({
        "kind": kind,
        "text": decode_bytes(value.syntax().text()).trim().to_string(),
    })
}

fn raw_item(kind: &str, item: &Item<'_, '_>) -> JsonValue {
    serde_json::json!({
        "kind": kind,
        "text": decode_bytes(item.syntax().text()).trim().to_string(),
    })
}

fn canonical_items(block: &Block<'_, '_>) -> Vec<JsonValue> {
    block.items().map(|item| canonical_item(&item)).collect()
}

fn canonical_value(value: &AstValue<'_, '_>) -> JsonValue {
    match value {
        AstValue::Scalar(token) => canonical_scalar(token),
        AstValue::Operator(token) => serde_json::json!({
            "kind": "operator",
            "value": decode_bytes(token.text()),
        }),
        AstValue::Block(block) => serde_json::json!({
            "kind": "block",
            "closed": block.is_closed_in_source(),
            "items": canonical_items(block),
        }),
        AstValue::HeaderedBlock(headered) => serde_json::json!({
            "kind": "headered_block",
            "header": decode_scalar_value(&headered.header()),
            "closed": headered.block().is_closed_in_source(),
            "items": canonical_items(&headered.block()),
        }),
        AstValue::Parameter(parameter) => serde_json::json!({
            "kind": "parameter",
            "name": parameter.name().map(|name| decode_scalar_value(&name)),
            "closed": parameter.is_closed_in_source(),
            "items": parameter.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        AstValue::UndefinedParameter(parameter) => serde_json::json!({
            "kind": "undefined_parameter",
            "name": parameter.name().map(|name| decode_scalar_value(&name)),
            "closed": parameter.is_closed_in_source(),
            "items": parameter.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        AstValue::Code(code) => serde_json::json!({
            "kind": "code",
            "closed": code.is_closed_in_source(),
            "items": code.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        AstValue::Calc(_) => raw_value("calc", value),
        AstValue::Interpolation(_) => raw_value("interpolation", value),
        AstValue::ReaderDirective(_) => raw_value("reader_directive", value),
        _ => raw_value("other", value),
    }
}

fn canonical_item(item: &Item<'_, '_>) -> JsonValue {
    match item {
        Item::Field(field) => {
            let operator = field.op_token().map(|token| decode_bytes(token.text()));
            let value = field.value().map(|value| canonical_value(&value));
            serde_json::json!({
                "kind": "field",
                "key": decode_scalar_value(&field.key()),
                "key_quoted": field.key().is_quoted(),
                "operator": operator,
                "value": value,
            })
        }
        Item::Value(value) => serde_json::json!({
            "kind": "value",
            "value": canonical_value(value),
        }),
        Item::Parameter(parameter) => serde_json::json!({
            "kind": "parameter",
            "name": parameter.name().map(|name| decode_scalar_value(&name)),
            "closed": parameter.is_closed_in_source(),
            "items": parameter.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        Item::UndefinedParameter(parameter) => serde_json::json!({
            "kind": "undefined_parameter",
            "name": parameter.name().map(|name| decode_scalar_value(&name)),
            "closed": parameter.is_closed_in_source(),
            "items": parameter.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        Item::Code(code) => serde_json::json!({
            "kind": "code",
            "closed": code.is_closed_in_source(),
            "items": code.items().map(|item| canonical_item(&item)).collect::<Vec<_>>(),
        }),
        Item::Interpolation(_) => raw_item("interpolation", item),
        Item::ReaderDirective(_) => raw_item("reader_directive", item),
        _ => raw_item("other", item),
    }
}

// ----------------------------------------------------------------------
// Structural diff and top-level field summary
// ----------------------------------------------------------------------

fn compact(value: &JsonValue) -> String {
    let text = serde_json::to_string(value).unwrap_or_default();
    truncate_preview(&text, 200)
}

fn push_leaf(
    out: &mut Vec<StructuralDifference>,
    path: String,
    kind: &str,
    a: Option<&JsonValue>,
    b: Option<&JsonValue>,
) {
    out.push(StructuralDifference {
        path,
        kind: kind.to_string(),
        a: a.map(compact),
        b: b.map(compact),
    });
}

fn collect_differences(
    a: &JsonValue,
    b: &JsonValue,
    path: &str,
    out: &mut Vec<StructuralDifference>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    match (a, b) {
        (JsonValue::Object(object_a), JsonValue::Object(object_b)) => {
            let keys: BTreeSet<&String> = object_a.keys().chain(object_b.keys()).collect();
            for key in keys {
                if out.len() >= limit {
                    return;
                }
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (object_a.get(key), object_b.get(key)) {
                    (Some(value_a), Some(value_b)) => {
                        collect_differences(value_a, value_b, &child, out, limit)
                    }
                    (Some(value_a), None) => push_leaf(out, child, "only_a", Some(value_a), None),
                    (None, Some(value_b)) => push_leaf(out, child, "only_b", None, Some(value_b)),
                    _ => {}
                }
            }
        }
        (JsonValue::Array(array_a), JsonValue::Array(array_b)) => {
            let max_len = array_a.len().max(array_b.len());
            for index in 0..max_len {
                if out.len() >= limit {
                    return;
                }
                let child = if path.is_empty() {
                    format!("$[{index}]")
                } else {
                    format!("{path}[{index}]")
                };
                match (array_a.get(index), array_b.get(index)) {
                    (Some(value_a), Some(value_b)) => {
                        collect_differences(value_a, value_b, &child, out, limit)
                    }
                    (Some(value_a), None) => push_leaf(out, child, "only_a", Some(value_a), None),
                    (None, Some(value_b)) => push_leaf(out, child, "only_b", None, Some(value_b)),
                    _ => {}
                }
            }
        }
        _ => {
            if a != b {
                let leaf_path = if path.is_empty() {
                    "$".to_string()
                } else {
                    path.to_string()
                };
                push_leaf(out, leaf_path, "changed", Some(a), Some(b));
            }
        }
    }
}

fn ordered_block_items(
    state: &ParsedState,
    resolved: &ResolvedEntry<'_, '_>,
) -> Option<Vec<(String, JsonValue)>> {
    let (block, _) = item_block(&resolved.item)?;
    let infos = item_infos(state, &Container::Block(block), &resolved.entry_id);
    let items: Vec<_> = block.items().collect();
    let mut out = Vec::with_capacity(items.len());
    for (item, info) in items.iter().zip(infos.iter()) {
        let id = if info.item_kind == "field" {
            format!(
                "{}[{}]",
                info.key.clone().unwrap_or_default(),
                info.occurrence.unwrap_or(0)
            )
        } else {
            info.user_segment.clone()
        };
        out.push((id, canonical_item(item)));
    }
    Some(out)
}

fn top_level_diff(
    ordered_a: Option<&[(String, JsonValue)]>,
    ordered_b: Option<&[(String, JsonValue)]>,
) -> TopLevelDiff {
    let mut result = TopLevelDiff {
        only_a: Vec::new(),
        only_b: Vec::new(),
        changed: Vec::new(),
        unchanged: 0,
    };
    let (Some(a), Some(b)) = (ordered_a, ordered_b) else {
        return result;
    };
    let map_a: BTreeMap<&str, &JsonValue> =
        a.iter().map(|(key, value)| (key.as_str(), value)).collect();
    let map_b: BTreeMap<&str, &JsonValue> =
        b.iter().map(|(key, value)| (key.as_str(), value)).collect();
    let keys: BTreeSet<&str> = map_a.keys().chain(map_b.keys()).copied().collect();
    for key in keys {
        match (map_a.get(key), map_b.get(key)) {
            (Some(value_a), Some(value_b)) => {
                if value_a == value_b {
                    result.unchanged += 1;
                } else {
                    result.changed.push(key.to_string());
                }
            }
            (Some(_), None) => result.only_a.push(key.to_string()),
            (None, Some(_)) => result.only_b.push(key.to_string()),
            _ => {}
        }
    }
    result
}

// ----------------------------------------------------------------------
// Entry point
// ----------------------------------------------------------------------

/// Compare two already-parsed entries structurally, returning equality, a
/// bounded list of differences, a truncation flag and the top-level summary.
pub(crate) fn compare_states_entries(
    state_a: &ParsedState,
    state_b: &ParsedState,
    entry_a: &str,
    entry_b: &str,
    max_differences: usize,
) -> Result<(bool, Vec<StructuralDifference>, bool, TopLevelDiff), AppError> {
    let resolved_a = resolve_entry(state_a, entry_a)?;
    let resolved_b = resolve_entry(state_b, entry_b)?;
    let canonical_a = canonical_item(&resolved_a.item);
    let canonical_b = canonical_item(&resolved_b.item);
    let equal = canonical_a == canonical_b;
    let limit = max_differences.saturating_add(1);
    let mut differences = Vec::new();
    collect_differences(&canonical_a, &canonical_b, "", &mut differences, limit);
    let truncated = differences.len() > max_differences;
    if truncated {
        differences.truncate(max_differences);
    }
    let ordered_a = ordered_block_items(state_a, &resolved_a);
    let ordered_b = ordered_block_items(state_b, &resolved_b);
    let top_level = top_level_diff(ordered_a.as_deref(), ordered_b.as_deref());
    Ok((equal, differences, truncated, top_level))
}

#[allow(clippy::too_many_arguments)]
fn build_compare(
    state_a: &ParsedState,
    state_b: &ParsedState,
    args: &CompareEntriesArgs,
    loc_a: &CompareLocation,
    loc_b: &CompareLocation,
    max_differences: usize,
    include_diff: bool,
    diff_context: usize,
) -> Result<CompareEntriesData, AppError> {
    let resolved_a = resolve_entry(state_a, &args.entry_a).map_err(|error| {
        error.with_document_meta(&loc_a.document_id, loc_a.version, &loc_a.path)
    })?;
    let resolved_b = resolve_entry(state_b, &args.entry_b).map_err(|error| {
        error.with_document_meta(&loc_b.document_id, loc_b.version, &loc_b.path)
    })?;

    let source_a = &state_a.source[resolved_a.info.range_start..resolved_a.info.range_end];
    let source_b = &state_b.source[resolved_b.info.range_start..resolved_b.info.range_end];

    let canonical_a = canonical_item(&resolved_a.item);
    let canonical_b = canonical_item(&resolved_b.item);
    let equal = canonical_a == canonical_b;

    let limit = max_differences.saturating_add(1);
    let mut differences = Vec::new();
    collect_differences(&canonical_a, &canonical_b, "", &mut differences, limit);
    let differences_truncated = differences.len() > max_differences;
    if differences_truncated {
        differences.truncate(max_differences);
    }

    let ordered_a = ordered_block_items(state_a, &resolved_a);
    let ordered_b = ordered_block_items(state_b, &resolved_b);
    let top_level = top_level_diff(ordered_a.as_deref(), ordered_b.as_deref());

    let diff = if include_diff {
        let label = format!("{}:{}", loc_a.path, args.entry_a);
        Some(unified_diff(
            source_a,
            source_b,
            &label,
            diff_context,
            DEFAULT_MAX_DIFF_CHARS,
        ))
    } else {
        None
    };

    Ok(CompareEntriesData {
        equal,
        source_equal: source_a == source_b,
        location_a: loc_a.clone(),
        location_b: loc_b.clone(),
        entry_a: resolved_a.info.summary(),
        entry_b: resolved_b.info.summary(),
        top_level,
        differences,
        differences_truncated,
        diff,
    })
}

pub fn compare_entries(
    manager: &DocumentManager,
    args: &CompareEntriesArgs,
) -> Result<CompareEntriesData, AppError> {
    if args.entry_a.trim().is_empty() || args.entry_b.trim().is_empty() {
        return Err(AppError::invalid_params(
            "entry_a and entry_b must not be empty",
        ));
    }
    let upper = manager.config().max_result_limit.max(1);
    let max_differences = args
        .max_differences
        .unwrap_or(DEFAULT_MAX_DIFFERENCES)
        .clamp(1, upper);
    let include_diff = args.include_diff.unwrap_or(true);
    let diff_context = args.diff_context.unwrap_or(3).min(10);

    let same_document = match args.document_id_b.as_deref() {
        None => true,
        Some(other) => other == args.document_id,
    };
    if same_document {
        return manager.with_document_read(&args.document_id, |session| {
            let location = CompareLocation {
                document_id: session.document_id.clone(),
                version: session.version,
                path: session.display_path.clone(),
            };
            build_compare(
                &session.state,
                &session.state,
                args,
                &location,
                &location,
                max_differences,
                include_diff,
                diff_context,
            )
        });
    }

    let source_a = manager.document_source(&args.document_id)?;
    let document_id_b = args.document_id_b.as_deref().unwrap_or_default();
    let source_b = manager.document_source(document_id_b)?;
    let state_a = ParsedState::parse(source_a.source.clone());
    let state_b = ParsedState::parse(source_b.source.clone());
    let location_a = CompareLocation {
        document_id: source_a
            .document_id
            .clone()
            .unwrap_or_else(|| args.document_id.clone()),
        version: source_a.version.unwrap_or(0),
        path: source_a.path.clone(),
    };
    let location_b = CompareLocation {
        document_id: source_b
            .document_id
            .clone()
            .unwrap_or_else(|| document_id_b.to_string()),
        version: source_b.version.unwrap_or(0),
        path: source_b.path.clone(),
    };
    build_compare(
        &state_a,
        &state_b,
        args,
        &location_a,
        &location_b,
        max_differences,
        include_diff,
        diff_context,
    )
}
