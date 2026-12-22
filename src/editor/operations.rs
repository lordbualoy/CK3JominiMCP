//! Structured source-preserving edit operations.
//!
//! Every operation resolves its targets against a fresh parse of the current
//! source, computes minimal `TextEdit`s, and applies them with
//! `jomini::text::syntax::apply_edits`. Operations are applied one at a time
//! in sequence so later operations see the result of earlier ones.

use crate::editor::serializer::{
    Placement, apply_single_edit, dedent_lines, detect_indent_unit, detect_newline, indent_more,
    indent_of_line, is_horizontal_ws, join_indented, line_start, make_edit, moved_field_snippet,
    normalize_placement, plan_insert, plan_removal, text_range,
};
use crate::inspector::entries::{
    Container, ContainerGeometry, ItemInfo, item_block, item_infos, resolve_block_path,
};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::decode_scalar_value;
use crate::parser::jomini::ParsedState;
use jomini::text::syntax::{AstNode, TextEdit, Value};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A single structured edit operation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOperation {
    /// Insert a new `key <operator> value` field into the block at `block_path`
    /// (the document root when `block_path` is empty / omitted). By default
    /// the field is appended at the end of the block; use `before_key` or
    /// `after_key` to position it relative to an existing field.
    InsertField {
        /// Path of decoded block key segments, e.g. `["options"]`. Empty means root.
        #[serde(default)]
        block_path: Vec<String>,
        /// New field key (quoted automatically when required).
        key: String,
        /// Value source text, e.g. `"10"`, `yes`, `"a string"`, `{ a = 1 }`.
        value: String,
        /// Field operator, default `"="`.
        #[serde(default)]
        operator: Option<String>,
        /// Insert before the first field with this key.
        #[serde(default)]
        before_key: Option<String>,
        /// Insert after the last field with this key.
        #[serde(default)]
        after_key: Option<String>,
    },
    /// Remove a field (including its value and, when it occupies its own
    /// line(s), the whole line).
    RemoveField {
        #[serde(default)]
        block_path: Vec<String>,
        key: String,
        /// 0-based occurrence among fields with the same key; default 0.
        #[serde(default)]
        occurrence: Option<usize>,
    },
    /// Replace the value of an existing field, keeping its key, operator and
    /// surrounding layout. For a field without an operator (`key { ... }`) the
    /// replacement value must be a block.
    ReplaceValue {
        #[serde(default)]
        block_path: Vec<String>,
        key: String,
        #[serde(default)]
        occurrence: Option<usize>,
        /// New value source text.
        value: String,
    },
    /// Insert a new block-valued field `key <operator> { ... }`. `body` is the
    /// block's inner script text; it is re-indented to the destination and
    /// must itself be valid Jomini syntax. An empty body creates `key = { }`.
    InsertBlock {
        #[serde(default)]
        block_path: Vec<String>,
        key: String,
        /// Inner script text of the new block (without the outer braces).
        #[serde(default)]
        body: String,
        /// Block field operator, default `"="`.
        #[serde(default)]
        operator: Option<String>,
        #[serde(default)]
        before_key: Option<String>,
        #[serde(default)]
        after_key: Option<String>,
    },
    /// Replace the complete contents between the braces of an existing block
    /// field, keeping the field key, operator and braces. If the block is
    /// unclosed at end of file, the replacement also adds the closing brace.
    ReplaceBlock {
        #[serde(default)]
        block_path: Vec<String>,
        key: String,
        #[serde(default)]
        occurrence: Option<usize>,
        /// New inner script text (without the outer braces).
        body: String,
    },
    /// Move an existing field (with its exact source text, re-indented) from
    /// `from_block_path` to `to_block_path`. Default destination position is
    /// the end of the target block; use `before_key` / `after_key` to place it
    /// relative to an existing field there. A field cannot be moved into
    /// itself or one of its descendants.
    MoveField {
        #[serde(default)]
        from_block_path: Vec<String>,
        key: String,
        #[serde(default)]
        occurrence: Option<usize>,
        #[serde(default)]
        to_block_path: Vec<String>,
        #[serde(default)]
        before_key: Option<String>,
        #[serde(default)]
        after_key: Option<String>,
    },
}

impl EditOperation {
    /// Short operation name as used in JSON (`insert_field`, ...).
    pub fn name(&self) -> &'static str {
        match self {
            EditOperation::InsertField { .. } => "insert_field",
            EditOperation::RemoveField { .. } => "remove_field",
            EditOperation::ReplaceValue { .. } => "replace_value",
            EditOperation::InsertBlock { .. } => "insert_block",
            EditOperation::ReplaceBlock { .. } => "replace_block",
            EditOperation::MoveField { .. } => "move_field",
        }
    }
}

fn annotate_error(mut error: AppError, index: usize, op: &EditOperation) -> AppError {
    let details = error.details.get_or_insert_with(|| serde_json::json!({}));
    if let Some(object) = details.as_object_mut() {
        object
            .entry("operation_index")
            .or_insert_with(|| serde_json::json!(index));
        object
            .entry("operation")
            .or_insert_with(|| serde_json::json!(op.name()));
    }
    error
}

fn with_block_path(mut error: AppError, block_path: &[String]) -> AppError {
    let details = error.details.get_or_insert_with(|| serde_json::json!({}));
    if let Some(object) = details.as_object_mut() {
        object
            .entry("block_path")
            .or_insert_with(|| serde_json::json!(block_path));
    }
    error
}

fn occurrence_or_default(occurrence: Option<usize>) -> usize {
    occurrence.unwrap_or(0)
}

/// Find metadata for the `occurrence`-th field named `key` in a container.
fn find_field<'a>(
    infos: &'a [ItemInfo],
    key: &str,
    occurrence: usize,
    container_entry_id: &str,
) -> Result<&'a ItemInfo, AppError> {
    let mut matches = 0usize;
    for info in infos {
        if info.key.as_deref() == Some(key) && info.item_kind == "field" {
            if info.occurrence == Some(occurrence) {
                return Ok(info);
            }
            matches += 1;
        }
    }
    let (message, available) = if matches == 0 {
        (
            format!("field '{key}' was not found in block '{container_entry_id}'"),
            0usize,
        )
    } else {
        (
            format!(
                "field '{key}' occurrence {occurrence} was not found in block '{container_entry_id}' ({matches} occurrence(s) available)",
            ),
            matches,
        )
    };
    Err(
        AppError::new(ErrorCode::FieldNotFound, message).with_details(serde_json::json!({
            "key": key,
            "occurrence": occurrence,
            "entry_id": container_entry_id,
            "available_occurrences": available,
        })),
    )
}

fn allowed_operator(operator: &str) -> Result<String, AppError> {
    let trimmed = operator.trim();
    match trimmed {
        "=" | "==" | "?=" | "!=" | "<" | "<=" | ">" | ">=" => Ok(trimmed.to_string()),
        other => Err(AppError::invalid_params(format!(
            "unsupported operator '{other}'; expected one of =, ==, ?=, !=, <, <=, >, >="
        ))),
    }
}

fn default_operator(operator: Option<&str>) -> Result<String, AppError> {
    match operator {
        Some(op) => allowed_operator(op),
        None => Ok("=".to_string()),
    }
}

fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Whether `key` parses as a plain unquoted field key with the same decoded text.
fn key_is_plain(key: &str) -> bool {
    let probe = format!("{key} = 1");
    let state = ParsedState::parse(probe.into_bytes());
    if !state.errors().is_empty() {
        return false;
    }
    let tree = state.tree();
    let mut items = tree.ast().items();
    let Some(first) = items.next() else {
        return false;
    };
    if items.next().is_some() {
        return false;
    }
    match first.as_field() {
        Some(field) => decode_scalar_value(&field.key()) == key,
        None => false,
    }
}

fn format_key(key: &str) -> Result<String, AppError> {
    if key.is_empty() {
        return Err(AppError::invalid_params("key must not be empty"));
    }
    if key.contains('\n') || key.contains('\r') {
        return Err(AppError::invalid_params("key must not contain line breaks"));
    }
    if key_is_plain(key) {
        Ok(key.to_string())
    } else {
        Ok(quote_string(key))
    }
}

/// Validate that `value` is a single Jomini value for `operator` (`None`
/// means the field has no operator and therefore needs a block value).
fn validate_value(operator: Option<&str>, value: &str) -> Result<(), AppError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::invalid_params("value must not be empty"));
    }
    let probe = match operator {
        Some(op) => format!("__mcp_probe__ {op} {value}"),
        None => format!("__mcp_probe__ {value}"),
    };
    let state = ParsedState::parse(probe.into_bytes());
    if let Some(error) = state.errors().first() {
        return Err(AppError::invalid_params(format!(
            "value is not valid Jomini syntax: {}",
            error.message()
        ))
        .with_details(serde_json::json!({ "reason": error.message() })));
    }
    let tree = state.tree();
    let mut items = tree.ast().items();
    let Some(first) = items.next() else {
        return Err(AppError::invalid_params(
            "value did not parse as a Jomini value",
        ));
    };
    if items.next().is_some() {
        return Err(AppError::invalid_params(
            "value must be a single Jomini value, not multiple items",
        ));
    }
    let Some(field) = first.as_field() else {
        return Err(AppError::invalid_params(
            "value did not parse as a Jomini value",
        ));
    };
    match operator {
        Some(_) => {
            if field.op_token().is_none() || field.value().is_none() {
                return Err(AppError::invalid_params(
                    "value did not parse as a Jomini value",
                ));
            }
        }
        None => {
            if field.op_token().is_some() {
                return Err(AppError::invalid_params(
                    "a field without an operator requires a block value such as '{ ... }'",
                ));
            }
            match field.value() {
                Some(Value::Block(_)) | Some(Value::HeaderedBlock(_)) => {}
                _ => {
                    return Err(AppError::invalid_params(
                        "a field without an operator requires a block value such as '{ ... }'",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Validate that `body` is a well-formed inner block body.
fn validate_block_body(body: &str) -> Result<(), AppError> {
    let probe = format!("__mcp_probe__ = {{\n{body}\n}}");
    let state = ParsedState::parse(probe.into_bytes());
    if let Some(error) = state.errors().first() {
        return Err(AppError::invalid_params(format!(
            "block body is not valid Jomini syntax: {}",
            error.message()
        ))
        .with_details(serde_json::json!({ "reason": error.message() })));
    }
    let tree = state.tree();
    let mut items = tree.ast().items();
    let Some(first) = items.next() else {
        return Err(AppError::invalid_params("block body could not be parsed"));
    };
    if items.next().is_some() {
        return Err(AppError::invalid_params(
            "block body contains unexpected closing or extra content",
        ));
    }
    let closed = first
        .as_field()
        .and_then(|field| field.value())
        .and_then(|value| value.as_block())
        .map(|block| block.is_closed_in_source())
        .unwrap_or(false);
    if !closed {
        return Err(AppError::invalid_params(
            "block body is not valid Jomini syntax inside a block",
        ));
    }
    Ok(())
}

/// Format a (possibly multi-line) replacement value relative to the field's
/// line indentation.
fn format_replacement_value(source: &[u8], field_start: usize, value: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.contains('\n') {
        return trimmed.to_string();
    }
    let nl = detect_newline(source);
    let indent = indent_of_line(source, field_start);
    let lines = dedent_lines(trimmed);
    join_indented(&lines, &indent, nl)
}

fn op_insert_field(
    state: &ParsedState,
    block_path: &[String],
    key: &str,
    value: &str,
    operator: Option<&str>,
    before_key: Option<&str>,
    after_key: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let resolved = resolve_block_path(state, block_path)
        .map_err(|error| with_block_path(error, block_path))?;
    let op = default_operator(operator)?;
    validate_value(Some(&op), value)?;
    let key_text = format_key(key)?;
    let snippet = format!("{key_text} {op} {}", value.trim());
    let placement = normalize_placement(before_key, after_key)?;
    let geometry = ContainerGeometry::of(&resolved.container);
    let infos = item_infos(state, &resolved.container, &resolved.entry_id);
    let (range, text) = plan_insert(
        source,
        &geometry,
        &infos,
        &resolved.entry_id,
        placement,
        &snippet,
    )
    .map_err(|error| with_block_path(error, block_path))?;
    let edit = TextEdit::new(range, text);
    apply_single_edit(source, &edit)
}

fn op_remove_field(
    state: &ParsedState,
    block_path: &[String],
    key: &str,
    occurrence: Option<usize>,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let resolved = resolve_block_path(state, block_path)
        .map_err(|error| with_block_path(error, block_path))?;
    let infos = item_infos(state, &resolved.container, &resolved.entry_id);
    let info = find_field(
        &infos,
        key,
        occurrence_or_default(occurrence),
        &resolved.entry_id,
    )
    .map_err(|error| with_block_path(error, block_path))?;
    let (range, text) = plan_removal(source, info.range_start, info.range_end);
    let edit = TextEdit::new(range, text);
    apply_single_edit(source, &edit)
}

fn op_replace_value(
    state: &ParsedState,
    block_path: &[String],
    key: &str,
    occurrence: Option<usize>,
    value: &str,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let resolved = resolve_block_path(state, block_path)
        .map_err(|error| with_block_path(error, block_path))?;
    let infos = item_infos(state, &resolved.container, &resolved.entry_id);
    let info = find_field(
        &infos,
        key,
        occurrence_or_default(occurrence),
        &resolved.entry_id,
    )
    .map_err(|error| with_block_path(error, block_path))?;
    let (Some(value_start), Some(value_end)) = (info.value_start, info.value_end) else {
        return Err(AppError::new(
            ErrorCode::InvalidOperation,
            format!("field '{key}' has no value that could be replaced"),
        )
        .with_details(serde_json::json!({
            "entry_id": info.entry_id,
            "key": key,
            "occurrence": occurrence_or_default(occurrence),
        })));
    };
    if info.operator.is_none() {
        validate_value(None, value)?;
    } else {
        validate_value(info.operator.as_deref(), value)?;
    }
    let replacement = format_replacement_value(source, info.range_start, value);
    let edit = make_edit(value_start, value_end, replacement.into_bytes());
    apply_single_edit(source, &edit)
}

fn op_insert_block(
    state: &ParsedState,
    block_path: &[String],
    key: &str,
    body: &str,
    operator: Option<&str>,
    before_key: Option<&str>,
    after_key: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let resolved = resolve_block_path(state, block_path)
        .map_err(|error| with_block_path(error, block_path))?;
    let op = default_operator(operator)?;
    validate_block_body(body)?;
    let key_text = format_key(key)?;
    let placement = normalize_placement(before_key, after_key)?;
    let lines = dedent_lines(body);
    let snippet = if lines.is_empty() {
        format!("{key_text} {op} {{ }}")
    } else {
        let unit = detect_indent_unit(source);
        let inner = indent_more(&lines, &unit);
        format!("{key_text} {op} {{\n{}\n}}", inner.join("\n"))
    };
    let geometry = ContainerGeometry::of(&resolved.container);
    let infos = item_infos(state, &resolved.container, &resolved.entry_id);
    let (range, text) = plan_insert(
        source,
        &geometry,
        &infos,
        &resolved.entry_id,
        placement,
        &snippet,
    )
    .map_err(|error| with_block_path(error, block_path))?;
    let edit = TextEdit::new(range, text);
    apply_single_edit(source, &edit)
}

fn op_replace_block(
    state: &ParsedState,
    block_path: &[String],
    key: &str,
    occurrence: Option<usize>,
    body: &str,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let resolved = resolve_block_path(state, block_path)
        .map_err(|error| with_block_path(error, block_path))?;
    let items = resolved.container.items();
    let infos = item_infos(state, &resolved.container, &resolved.entry_id);
    let info = find_field(
        &infos,
        key,
        occurrence_or_default(occurrence),
        &resolved.entry_id,
    )
    .map_err(|error| with_block_path(error, block_path))?;
    let Some(item) = items.get(info.index) else {
        return Err(AppError::internal("field item missing from container"));
    };
    let Some((block, _header)) = item_block(item) else {
        return Err(AppError::new(
            ErrorCode::InvalidOperation,
            format!("field '{key}' does not have a block value to replace"),
        )
        .with_details(serde_json::json!({
            "entry_id": info.entry_id,
            "key": key,
            "occurrence": occurrence_or_default(occurrence),
            "value_kind": info.value_kind,
        })));
    };
    validate_block_body(body)?;

    let geometry = ContainerGeometry::of(&Container::Block(block));
    let nl = detect_newline(source);
    let unit = detect_indent_unit(source);
    let block_range = block.syntax().text_range().to_range();
    let open_end = geometry.open_brace_end.min(source.len());
    let close_start = geometry.close_brace_start;
    let (inner_end, close_indent, add_closing_brace) = match close_start {
        Some(close_start) => {
            let close_line_start = line_start(source, close_start);
            let prefix = &source[close_line_start..close_start];
            let indent = if is_horizontal_ws(prefix) {
                String::from_utf8_lossy(prefix).into_owned()
            } else {
                indent_of_line(source, block_range.start)
            };
            (close_start, indent, false)
        }
        None => {
            let indent = indent_of_line(source, block_range.start);
            (block_range.end.min(source.len()), indent, true)
        }
    };
    let child_indent = format!("{close_indent}{unit}");
    let lines = dedent_lines(body);
    let replacement = if lines.is_empty() {
        if add_closing_brace {
            format!("{nl}{close_indent}}}")
        } else {
            " ".to_string()
        }
    } else {
        let mut text = format!(
            "{nl}{}{nl}{close_indent}",
            join_indented(&lines, &child_indent, nl)
        );
        if add_closing_brace {
            text.push('}');
        }
        text
    };
    let edit = TextEdit::new(text_range(open_end, inner_end), replacement.into_bytes());
    apply_single_edit(source, &edit)
}

fn op_move_field(
    state: &ParsedState,
    from_block_path: &[String],
    key: &str,
    occurrence: Option<usize>,
    to_block_path: &[String],
    before_key: Option<&str>,
    after_key: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let source = state.source.as_ref();
    let from = resolve_block_path(state, from_block_path)
        .map_err(|error| with_block_path(error, from_block_path))?;
    let infos = item_infos(state, &from.container, &from.entry_id);
    let info = find_field(
        &infos,
        key,
        occurrence_or_default(occurrence),
        &from.entry_id,
    )
    .map_err(|error| with_block_path(error, from_block_path))?;
    let source_entry_id = info.entry_id.clone();
    let source_range_start = info.range_start;
    let source_range_end = info.range_end;

    let destination_before = resolve_block_path(state, to_block_path)
        .map_err(|error| with_block_path(error, to_block_path))?;
    if destination_before.entry_id == source_entry_id
        || destination_before
            .entry_id
            .starts_with(&format!("{source_entry_id}/"))
    {
        return Err(AppError::new(
            ErrorCode::InvalidOperation,
            format!("cannot move field '{key}' into itself or one of its descendants"),
        )
        .with_details(serde_json::json!({
            "entry_id": source_entry_id,
            "to_entry_id": destination_before.entry_id,
        })));
    }
    let placement = normalize_placement(before_key, after_key)?;
    if from.entry_id == destination_before.entry_id
        && let Placement::Before(anchor_key) | Placement::After(anchor_key) = placement
        && let Some(anchor) = infos
            .iter()
            .find(|candidate| candidate.key.as_deref() == Some(anchor_key))
        && anchor.entry_id == source_entry_id
    {
        return Err(AppError::new(
            ErrorCode::InvalidOperation,
            format!("anchor key '{anchor_key}' refers to the field being moved"),
        )
        .with_details(serde_json::json!({
            "entry_id": source_entry_id,
            "anchor_key": anchor_key,
        })));
    }

    let snippet = moved_field_snippet(source, source_range_start, source_range_end);
    let (removal_range, removal_text) = plan_removal(source, source_range_start, source_range_end);
    let intermediate = apply_single_edit(source, &TextEdit::new(removal_range, removal_text))?;

    let mid_state = ParsedState::parse(intermediate);
    let destination = resolve_block_path(&mid_state, to_block_path)
        .map_err(|error| with_block_path(error, to_block_path))?;
    let geometry = ContainerGeometry::of(&destination.container);
    let dest_infos = item_infos(&mid_state, &destination.container, &destination.entry_id);
    let mid_source = mid_state.source.as_ref();
    let (range, text) = plan_insert(
        mid_source,
        &geometry,
        &dest_infos,
        &destination.entry_id,
        placement,
        &snippet,
    )
    .map_err(|error| with_block_path(error, to_block_path))?;
    let edit = TextEdit::new(range, text);
    apply_single_edit(mid_source, &edit)
}

/// Apply one operation to `source`, returning the new source.
pub fn apply_operation(source: &[u8], operation: &EditOperation) -> Result<Vec<u8>, AppError> {
    let state = ParsedState::parse(source.to_vec());
    match operation {
        EditOperation::InsertField {
            block_path,
            key,
            value,
            operator,
            before_key,
            after_key,
        } => op_insert_field(
            &state,
            block_path,
            key,
            value,
            operator.as_deref(),
            before_key.as_deref(),
            after_key.as_deref(),
        ),
        EditOperation::RemoveField {
            block_path,
            key,
            occurrence,
        } => op_remove_field(&state, block_path, key, *occurrence),
        EditOperation::ReplaceValue {
            block_path,
            key,
            occurrence,
            value,
        } => op_replace_value(&state, block_path, key, *occurrence, value),
        EditOperation::InsertBlock {
            block_path,
            key,
            body,
            operator,
            before_key,
            after_key,
        } => op_insert_block(
            &state,
            block_path,
            key,
            body,
            operator.as_deref(),
            before_key.as_deref(),
            after_key.as_deref(),
        ),
        EditOperation::ReplaceBlock {
            block_path,
            key,
            occurrence,
            body,
        } => op_replace_block(&state, block_path, key, *occurrence, body),
        EditOperation::MoveField {
            from_block_path,
            key,
            occurrence,
            to_block_path,
            before_key,
            after_key,
        } => op_move_field(
            &state,
            from_block_path,
            key,
            *occurrence,
            to_block_path,
            before_key.as_deref(),
            after_key.as_deref(),
        ),
    }
}

/// Apply a sequence of operations. Each operation is resolved against the
/// source produced by the previous one. Errors carry `operation_index`.
pub fn apply_operations(source: &[u8], operations: &[EditOperation]) -> Result<Vec<u8>, AppError> {
    let mut current = source.to_vec();
    for (index, operation) in operations.iter().enumerate() {
        current = apply_operation(&current, operation)
            .map_err(|error| annotate_error(error, index, operation))?;
    }
    Ok(current)
}
