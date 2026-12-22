//! Entry identifiers, block-path resolution and entry metadata.
//!
//! Entry IDs are hierarchical strings rooted at `root`. Keys are
//! percent-encoded so `/`, `#`, `[` and `]` have structural meaning only:
//!
//! - `root/options/base_tax` - field `base_tax` inside block `options`.
//! - `root/options[1]` - second field named `options` (0-based occurrence).
//! - `root/list/#2` - third item (0-based) of the container, used for
//!   duplicate-free identification of bare values or array elements.
//!
//! `block_path` arguments use the decoded form of the same segments, e.g.
//! `["options", "base_tax"]` or `["list", "#2"]`.

use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::diagnostics::{RangeJson, range_json};
use crate::parser::jomini::ParsedState;
use crate::parser::{decode_bytes, decode_scalar_raw, decode_scalar_value, truncate_preview};
use jomini::text::syntax::{
    AstNode, Block, Field, Item, Root, SyntaxElement, SyntaxKind, SyntaxTree, TextRange, Value,
};
use std::collections::HashMap;

pub const VALUE_PREVIEW_CHARS: usize = 120;

/// Percent-encode a decoded key into a single entry-id segment component.
/// Empty keys become `~empty`; `~` and `%` themselves are encoded, so the
/// mapping is injective.
pub fn encode_segment(key: &str) -> String {
    if key.is_empty() {
        return "~empty".to_string();
    }
    let mut out = String::with_capacity(key.len());
    for &b in key.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

/// Decode a single entry-id segment's key part. A trailing `[N]` occurrence
/// suffix and a leading `#` index marker are structural and kept intact.
pub fn decode_entry_segment(segment: &str) -> String {
    if let Some(rest) = segment.strip_prefix('#') {
        return format!("#{rest}");
    }
    let (base, suffix) = split_occurrence_suffix(segment);
    let decoded_base = if base == "~empty" {
        String::new()
    } else {
        percent_decode(base)
    };
    format!("{decoded_base}{suffix}")
}

/// Split a trailing `[digits]` occurrence suffix from a segment.
fn split_occurrence_suffix(segment: &str) -> (&str, &str) {
    if let Some(open) = segment.rfind('[')
        && segment.ends_with(']')
    {
        let digits = &segment[open + 1..segment.len() - 1];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return (&segment[..open], &segment[open..]);
        }
    }
    (segment, "")
}

/// Convert an entry ID (`root`, `root/a/b[1]`) into decoded block-path
/// segments (`["a", "b[1]"]`).
pub fn entry_id_to_segments(entry_id: &str) -> Result<Vec<String>, AppError> {
    let entry_id = entry_id.trim();
    if entry_id == "root" {
        return Ok(Vec::new());
    }
    let Some(rest) = entry_id.strip_prefix("root/") else {
        return Err(AppError::invalid_params(format!(
            "invalid entry_id '{entry_id}': expected 'root' or an id starting with 'root/'"
        )));
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    Ok(rest.split('/').map(decode_entry_segment).collect())
}

/// Parsed form of a user-supplied block-path / entry-path segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentSpec {
    Key { key: String, occurrence: usize },
    Index(usize),
}

pub fn parse_segment(segment: &str) -> Result<SegmentSpec, AppError> {
    if segment.is_empty() {
        return Err(AppError::invalid_params("path segment must not be empty"));
    }
    if let Some(rest) = segment.strip_prefix('#') {
        let idx = rest.parse::<usize>().map_err(|_| {
            AppError::invalid_params(format!(
                "invalid item index segment '{segment}': expected '#<number>'"
            ))
        })?;
        return Ok(SegmentSpec::Index(idx));
    }
    let (base, suffix) = split_occurrence_suffix(segment);
    if base.is_empty() {
        return Err(AppError::invalid_params(format!(
            "invalid path segment '{segment}': missing key before occurrence index"
        )));
    }
    let occurrence = if suffix.is_empty() {
        0
    } else {
        suffix[1..suffix.len() - 1].parse::<usize>().unwrap_or(0)
    };
    Ok(SegmentSpec::Key {
        key: base.to_string(),
        occurrence,
    })
}

/// User-facing canonical segment for a field key and occurrence.
pub fn canonical_user_segment(key: &str, occurrence: usize) -> String {
    if occurrence == 0 {
        key.to_string()
    } else {
        format!("{key}[{occurrence}]")
    }
}

/// Entry-id segment for a field key and occurrence.
pub fn canonical_entry_segment(key: &str, occurrence: usize) -> String {
    let encoded = encode_segment(key);
    if occurrence == 0 {
        encoded
    } else {
        format!("{encoded}[{occurrence}]")
    }
}

/// A block-like container: the document root or a `{ ... }` block.
#[derive(Clone, Copy)]
pub enum Container<'t, 'a> {
    Root(Root<'t, 'a>),
    Block(Block<'t, 'a>),
}

impl<'t, 'a> Container<'t, 'a> {
    pub fn from_tree(tree: SyntaxTree<'t, 'a>) -> Self {
        Container::Root(tree.ast())
    }

    pub fn items(&self) -> Vec<Item<'t, 'a>> {
        match self {
            Container::Root(root) => root.items().collect(),
            Container::Block(block) => block.items().collect(),
        }
    }

    pub fn syntax(&self) -> SyntaxElement<'t, 'a> {
        match self {
            Container::Root(root) => SyntaxElement::Node(root.syntax()),
            Container::Block(block) => SyntaxElement::Node(block.syntax()),
        }
    }

    pub fn range(&self) -> TextRange {
        self.syntax().text_range()
    }

    pub fn is_root(&self) -> bool {
        matches!(self, Container::Root(_))
    }

    /// Byte offset of the physical closing brace, if any.
    pub fn close_brace_start(&self) -> Option<usize> {
        match self {
            Container::Root(_) => None,
            Container::Block(block) => block
                .close_brace()
                .map(|token| token.text_range().start().to_usize()),
        }
    }

    /// Byte offset just after the opening brace.
    pub fn open_brace_end(&self) -> usize {
        match self {
            Container::Root(_) => 0,
            Container::Block(block) => block
                .syntax()
                .significant_child_tokens()
                .find(|token| token.kind() == SyntaxKind::OpenBrace)
                .map(|token| token.text_range().end().to_usize())
                .unwrap_or_else(|| block.syntax().text_range().start().to_usize() + 1),
        }
    }

    pub fn is_closed(&self) -> bool {
        match self {
            Container::Root(_) => true,
            Container::Block(block) => block.is_closed_in_source(),
        }
    }

    pub fn close_brace(&self) -> Option<jomini::text::syntax::SyntaxToken<'t, 'a>> {
        match self {
            Container::Root(_) => None,
            Container::Block(block) => block.close_brace(),
        }
    }
}

/// Owned geometry of a container, used by the formatting code.
#[derive(Debug, Clone)]
pub struct ContainerGeometry {
    pub is_root: bool,
    pub range_start: usize,
    pub range_end: usize,
    pub open_brace_end: usize,
    pub close_brace_start: Option<usize>,
    pub closed: bool,
}

impl ContainerGeometry {
    pub fn of(container: &Container<'_, '_>) -> Self {
        let range = container.range();
        Self {
            is_root: container.is_root(),
            range_start: range.start().to_usize(),
            range_end: range.end().to_usize(),
            open_brace_end: container.open_brace_end(),
            close_brace_start: container.close_brace_start(),
            closed: container.is_closed(),
        }
    }
}

/// Kind label for an item as exposed in JSON.
pub fn item_kind(item: &Item<'_, '_>) -> &'static str {
    match item {
        Item::Field(_) => "field",
        Item::Value(_) => "value",
        Item::Parameter(_) => "parameter",
        Item::UndefinedParameter(_) => "undefined_parameter",
        Item::Code(_) => "code",
        Item::Interpolation(_) => "interpolation",
        Item::ReaderDirective(_) => "reader_directive",
        Item::Other(_) => "other",
        _ => "other",
    }
}

/// Kind label for a value as exposed in JSON.
pub fn value_kind(value: &Value<'_, '_>) -> &'static str {
    match value {
        Value::Scalar(_) => "scalar",
        Value::Operator(_) => "operator",
        Value::Block(_) => "block",
        Value::HeaderedBlock(_) => "headered_block",
        Value::Calc(_) => "calc",
        Value::Parameter(_) => "parameter",
        Value::UndefinedParameter(_) => "undefined_parameter",
        Value::Code(_) => "code",
        Value::Interpolation(_) => "interpolation",
        Value::ReaderDirective(_) => "reader_directive",
        _ => "other",
    }
}

/// The block behind a value, with the headered-block header if present.
pub fn value_block<'t, 'a>(value: &Value<'t, 'a>) -> Option<(Block<'t, 'a>, Option<String>)> {
    match value {
        Value::Block(block) => Some((*block, None)),
        Value::HeaderedBlock(headered) => Some((
            headered.block(),
            Some(decode_scalar_value(&headered.header())),
        )),
        _ => None,
    }
}

/// The block behind an item (a block-valued field or a bare block value).
pub fn item_block<'t, 'a>(item: &Item<'t, 'a>) -> Option<(Block<'t, 'a>, Option<String>)> {
    match item {
        Item::Field(field) => field.value().and_then(|value| value_block(&value)),
        Item::Value(value) => value_block(value),
        _ => None,
    }
}

/// Compact single-line preview of a value.
pub fn value_preview(value: &Value<'_, '_>) -> Option<String> {
    let flat =
        |text: &str| truncate_preview(&text.replace(['\n', '\r', '\t'], " "), VALUE_PREVIEW_CHARS);
    match value {
        Value::Scalar(token) => Some(flat(&decode_scalar_value(token))),
        Value::Operator(token) => Some(flat(&decode_bytes(token.text()))),
        Value::Block(_) => Some("{ ... }".to_string()),
        Value::HeaderedBlock(headered) => Some(format!(
            "{} {{ ... }}",
            flat(&decode_scalar_value(&headered.header()))
        )),
        other => {
            let slice = other.syntax().text();
            Some(flat(&decode_bytes(slice)))
        }
    }
}

/// Metadata about one direct item of a container.
#[derive(Debug, Clone)]
pub struct ItemInfo {
    pub index: usize,
    /// Decoded user-facing segment: `key`, `key[1]` or `#i`.
    pub user_segment: String,
    /// Canonical entry ID including the parent prefix.
    pub entry_id: String,
    pub item_kind: String,
    pub key: Option<String>,
    pub key_raw: Option<String>,
    pub key_quoted: bool,
    pub operator: Option<String>,
    pub occurrence: Option<usize>,
    pub value_kind: String,
    pub value: Option<String>,
    pub value_raw: Option<String>,
    pub value_preview: Option<String>,
    pub value_start: Option<usize>,
    pub value_end: Option<usize>,
    pub range_start: usize,
    pub range_end: usize,
    pub range: RangeJson,
    pub child_count: usize,
    pub has_children: bool,
    pub closed: Option<bool>,
    pub header: Option<String>,
}

impl ItemInfo {
    pub fn summary(&self) -> crate::inspector::views::EntrySummary {
        crate::inspector::views::EntrySummary {
            entry_id: self.entry_id.clone(),
            item_kind: self.item_kind.clone(),
            key: self.key.clone(),
            operator: self.operator.clone(),
            value_kind: self.value_kind.clone(),
            value_preview: self.value_preview.clone(),
            range: self.range.clone(),
            child_count: self.child_count,
            has_children: self.has_children,
            occurrence: self.occurrence,
        }
    }
}

/// Build metadata for every direct item of `container`.
pub fn item_infos(
    state: &ParsedState,
    container: &Container<'_, '_>,
    entry_id_prefix: &str,
) -> Vec<ItemInfo> {
    let source = state.source.as_ref();
    let line_index = &state.line_index;
    let items = container.items();
    let mut occurrence_counts: HashMap<String, usize> = HashMap::new();
    let mut infos = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let range = item.text_range();
        let range_start = range.start().to_usize();
        let range_end = range.end().to_usize();
        let base = ItemInfo {
            index,
            user_segment: format!("#{index}"),
            entry_id: format!("{entry_id_prefix}/#{index}"),
            item_kind: item_kind(item).to_string(),
            key: None,
            key_raw: None,
            key_quoted: false,
            operator: None,
            occurrence: None,
            value_kind: "none".to_string(),
            value: None,
            value_raw: None,
            value_preview: None,
            value_start: None,
            value_end: None,
            range_start,
            range_end,
            range: range_json(source, line_index, range),
            child_count: 0,
            has_children: false,
            closed: None,
            header: None,
        };
        let info = if let Some(field) = item.as_field() {
            let key_token = field.key();
            let key = decode_scalar_value(&key_token);
            let key_raw = decode_scalar_raw(&key_token);
            let count = occurrence_counts.entry(key.clone()).or_insert(0);
            let occurrence = *count;
            *count += 1;
            let user_segment = canonical_user_segment(&key, occurrence);
            let entry_id = format!(
                "{entry_id_prefix}/{}",
                canonical_entry_segment(&key, occurrence)
            );
            let value = field.value();
            let (
                value_kind_str,
                value_decoded,
                value_raw,
                preview,
                vstart,
                vend,
                child_count,
                closed,
                header,
            ) = match value {
                Some(value) => describe_value(state, &value),
                None => (
                    "none".to_string(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    0,
                    None,
                    None,
                ),
            };
            ItemInfo {
                user_segment,
                entry_id,
                item_kind: "field".to_string(),
                key: Some(key),
                key_raw: Some(key_raw),
                key_quoted: key_token.is_quoted(),
                operator: field.op_token().map(|token| decode_bytes(token.text())),
                occurrence: Some(occurrence),
                value_kind: value_kind_str,
                value: value_decoded,
                value_raw,
                value_preview: preview,
                value_start: vstart,
                value_end: vend,
                child_count,
                has_children: child_count > 0,
                closed,
                header,
                ..base
            }
        } else {
            // Non-field item.
            let raw_item_text = decode_bytes(&state.source[range.to_range()]);
            let raw_preview = truncate_preview(
                &raw_item_text.replace(['\n', '\r', '\t'], " "),
                VALUE_PREVIEW_CHARS,
            );
            let (value_kind_str, value_decoded, value_raw, preview, child_count, closed, header) =
                match item {
                    Item::Value(value) => {
                        let (vk, vd, vr, vp, _vs, _ve, cc, cl, hd) = describe_value(state, value);
                        (vk, vd, vr, vp, cc, cl, hd)
                    }
                    Item::Parameter(parameter) => {
                        let children = parameter.items().count();
                        (
                            "parameter".to_string(),
                            None,
                            None,
                            Some(raw_preview.clone()),
                            children,
                            Some(parameter.is_closed_in_source()),
                            parameter.name().map(|n| decode_scalar_value(&n)),
                        )
                    }
                    Item::UndefinedParameter(parameter) => {
                        let children = parameter.items().count();
                        (
                            "undefined_parameter".to_string(),
                            None,
                            None,
                            Some(raw_preview.clone()),
                            children,
                            Some(parameter.is_closed_in_source()),
                            parameter.name().map(|n| decode_scalar_value(&n)),
                        )
                    }
                    Item::Code(code) => {
                        let children = code.items().count();
                        (
                            "code".to_string(),
                            None,
                            None,
                            Some(raw_preview.clone()),
                            children,
                            Some(code.is_closed_in_source()),
                            None,
                        )
                    }
                    Item::Interpolation(interpolation) => (
                        "interpolation".to_string(),
                        None,
                        None,
                        Some(raw_preview.clone()),
                        0,
                        Some(interpolation.is_closed_in_source()),
                        None,
                    ),
                    Item::ReaderDirective(directive) => (
                        "reader_directive".to_string(),
                        None,
                        None,
                        Some(raw_preview.clone()),
                        0,
                        None,
                        Some(format!("{:?}", directive.kind()).to_lowercase()),
                    ),
                    _ => (
                        "other".to_string(),
                        None,
                        None,
                        Some(raw_preview.clone()),
                        0,
                        None,
                        None,
                    ),
                };
            ItemInfo {
                value_kind: value_kind_str,
                value: value_decoded,
                value_raw,
                value_preview: preview,
                value_start: Some(range_start),
                value_end: Some(range_end),
                child_count,
                has_children: child_count > 0,
                closed,
                header,
                ..base
            }
        };
        infos.push(info);
    }
    infos
}

/// Describe a value: (value_kind, decoded scalar, raw scalar, preview,
/// value_start, value_end, child_count, closed, header).
#[allow(clippy::type_complexity)]
fn describe_value(
    state: &ParsedState,
    value: &Value<'_, '_>,
) -> (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<usize>,
    Option<usize>,
    usize,
    Option<bool>,
    Option<String>,
) {
    let range = value.syntax().text_range();
    let start = range.start().to_usize();
    let end = range.end().to_usize();
    let preview = value_preview(value);
    match value {
        Value::Scalar(token) => (
            "scalar".to_string(),
            Some(decode_scalar_value(token)),
            Some(decode_scalar_raw(token)),
            preview,
            Some(start),
            Some(end),
            0,
            None,
            None,
        ),
        Value::Operator(token) => (
            "operator".to_string(),
            Some(decode_bytes(token.text())),
            Some(decode_bytes(token.text())),
            preview,
            Some(start),
            Some(end),
            0,
            None,
            None,
        ),
        Value::Block(block) => (
            "block".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            block.items().count(),
            Some(block.is_closed_in_source()),
            None,
        ),
        Value::HeaderedBlock(headered) => (
            "headered_block".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            headered.block().items().count(),
            Some(headered.block().is_closed_in_source()),
            Some(decode_scalar_value(&headered.header())),
        ),
        Value::Parameter(parameter) => (
            "parameter".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            parameter.items().count(),
            Some(parameter.is_closed_in_source()),
            parameter.name().map(|n| decode_scalar_value(&n)),
        ),
        Value::UndefinedParameter(parameter) => (
            "undefined_parameter".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            parameter.items().count(),
            Some(parameter.is_closed_in_source()),
            parameter.name().map(|n| decode_scalar_value(&n)),
        ),
        Value::Code(code) => (
            "code".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            code.items().count(),
            Some(code.is_closed_in_source()),
            None,
        ),
        Value::Interpolation(interpolation) => (
            "interpolation".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            0,
            Some(interpolation.is_closed_in_source()),
            None,
        ),
        Value::Calc(_) => (
            "calc".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            0,
            None,
            None,
        ),
        Value::ReaderDirective(directive) => (
            "reader_directive".to_string(),
            None,
            None,
            preview,
            Some(start),
            Some(end),
            0,
            None,
            Some(format!("{:?}", directive.kind()).to_lowercase()),
        ),
        _ => {
            let _ = state;
            (
                "other".to_string(),
                None,
                None,
                preview,
                Some(start),
                Some(end),
                0,
                None,
                None,
            )
        }
    }
}

/// A block reached by walking a block path.
pub struct ResolvedBlock<'t, 'a> {
    /// Canonical entry ID of the block (`root` for the document root).
    pub entry_id: String,
    /// Decoded canonical segments from the root to this block.
    pub segments: Vec<String>,
    pub container: Container<'t, 'a>,
    /// The field that owns this block, if the block was reached through one.
    pub field: Option<Field<'t, 'a>>,
    /// Header of a headered block, if the block was reached through one.
    pub header: Option<String>,
}

fn path_not_found(entry_id: &str, depth: usize, raw: &str, message: String) -> AppError {
    AppError::new(ErrorCode::PathNotFound, message).with_details(serde_json::json!({
        "entry_id": entry_id,
        "segment": raw,
        "depth": depth,
    }))
}

fn block_not_found(entry_id: &str, raw: &str, kind: &str, message: String) -> AppError {
    AppError::new(ErrorCode::BlockNotFound, message).with_details(serde_json::json!({
        "entry_id": entry_id,
        "segment": raw,
        "value_kind": kind,
    }))
}

/// Resolve decoded block-path segments from the document root.
pub fn resolve_block_path<'s>(
    state: &'s ParsedState,
    segments: &[String],
) -> Result<ResolvedBlock<'s, 's>, AppError> {
    let tree = state.tree();
    let mut container = Container::from_tree(tree);
    let mut entry_id = "root".to_string();
    let mut canonical_segments: Vec<String> = Vec::new();
    let mut resolved_field: Option<Field<'s, 's>> = None;
    let mut resolved_header: Option<String> = None;

    for (depth, raw) in segments.iter().enumerate() {
        let spec = parse_segment(raw)?;
        let items = container.items();
        let (chosen_index, user_segment, block, field, header) = match spec {
            SegmentSpec::Index(idx) => {
                let Some(item) = items.get(idx) else {
                    return Err(path_not_found(
                        &entry_id,
                        depth,
                        raw,
                        format!(
                            "item index #{idx} is out of range at '{entry_id}' (container has {} items)",
                            items.len()
                        ),
                    ));
                };
                match item_block(item) {
                    Some((block, header)) => {
                        (idx, format!("#{idx}"), block, item.as_field(), header)
                    }
                    None => {
                        return Err(block_not_found(
                            &entry_id,
                            raw,
                            value_kind_of_item(item),
                            format!(
                                "item #{idx} at '{entry_id}' is a {} value, not a block",
                                value_kind_of_item(item)
                            ),
                        ));
                    }
                }
            }
            SegmentSpec::Key { key, occurrence } => {
                let mut seen = 0usize;
                let mut found: Option<usize> = None;
                let mut available: Vec<String> = Vec::new();
                let mut total_named = 0usize;
                for (i, item) in items.iter().enumerate() {
                    if let Some(field) = item.as_field() {
                        let k = decode_scalar_value(&field.key());
                        if k == key {
                            if seen == occurrence && found.is_none() {
                                found = Some(i);
                            }
                            seen += 1;
                            total_named += 1;
                        }
                        if available.len() < 24 && !available.contains(&k) {
                            available.push(k);
                        }
                    }
                }
                let Some(i) = found else {
                    let message = if total_named > 0 {
                        format!(
                            "field '{key}' occurrence {occurrence} not found in '{entry_id}' ({total_named} field(s) with this key)"
                        )
                    } else {
                        format!("field '{key}' not found in block '{entry_id}'")
                    };
                    return Err(path_not_found(&entry_id, depth, raw, message).with_details(
                        serde_json::json!({
                            "entry_id": entry_id,
                            "segment": raw,
                            "depth": depth,
                            "available_keys": available,
                        }),
                    ));
                };
                let item = &items[i];
                let field = item.as_field();
                match item_block(item) {
                    Some((block, header)) => (
                        i,
                        canonical_user_segment(&key, occurrence),
                        block,
                        field,
                        header,
                    ),
                    None => {
                        return Err(block_not_found(
                            &entry_id,
                            raw,
                            value_kind_of_item(item),
                            format!(
                                "field '{key}' at '{entry_id}' is a {} value, not a block",
                                value_kind_of_item(item)
                            ),
                        ));
                    }
                }
            }
        };
        let _ = chosen_index;
        let next_entry = if let Some(rest) = user_segment.strip_prefix('#') {
            format!("{entry_id}/#{rest}")
        } else {
            match parse_segment(&user_segment)? {
                SegmentSpec::Index(i) => format!("{entry_id}/#{i}"),
                SegmentSpec::Key { key, occurrence } => {
                    format!("{entry_id}/{}", canonical_entry_segment(&key, occurrence))
                }
            }
        };
        entry_id = next_entry;
        canonical_segments.push(user_segment);
        container = Container::Block(block);
        resolved_field = field;
        resolved_header = header;
    }

    Ok(ResolvedBlock {
        entry_id,
        segments: canonical_segments,
        container,
        field: resolved_field,
        header: resolved_header,
    })
}

fn value_kind_of_item(item: &Item<'_, '_>) -> &'static str {
    match item {
        Item::Field(field) => field
            .value()
            .map(|value| value_kind(&value))
            .unwrap_or("none"),
        Item::Value(value) => value_kind(value),
        Item::Parameter(_) => "parameter",
        Item::UndefinedParameter(_) => "undefined_parameter",
        Item::Code(_) => "code",
        Item::Interpolation(_) => "interpolation",
        Item::ReaderDirective(_) => "reader_directive",
        _ => "other",
    }
}

/// An item reached by resolving an entry ID.
pub struct ResolvedEntry<'t, 'a> {
    pub entry_id: String,
    pub parent_entry_id: String,
    pub parent_segments: Vec<String>,
    pub user_path: Vec<String>,
    pub parent_field: Option<Field<'t, 'a>>,
    pub parent_header: Option<String>,
    pub item: Item<'t, 'a>,
    pub info: ItemInfo,
}

/// Resolve an entry ID (`root/...`) to the target item.
pub fn resolve_entry<'s>(
    state: &'s ParsedState,
    entry_id: &str,
) -> Result<ResolvedEntry<'s, 's>, AppError> {
    let segments = entry_id_to_segments(entry_id)?;
    let Some((last, parent_segments)) = segments.split_last() else {
        return Err(AppError::invalid_params(
            "entry_id 'root' identifies the whole document; use inspect_block with block_path [] or get_file_outline",
        ));
    };
    let parent = resolve_block_path(state, parent_segments)?;
    let items = parent.container.items();
    let spec = parse_segment(last)?;
    let index = match spec {
        SegmentSpec::Index(idx) => {
            if idx >= items.len() {
                return Err(AppError::new(
                    ErrorCode::EntryNotFound,
                    format!(
                        "entry '{entry_id}' not found: item index #{idx} is out of range at '{}' (container has {} items)",
                        parent.entry_id,
                        items.len()
                    ),
                )
                .with_details(serde_json::json!({
                    "entry_id": entry_id,
                    "parent_entry_id": parent.entry_id,
                    "item_count": items.len(),
                })));
            }
            idx
        }
        SegmentSpec::Key { key, occurrence } => {
            let mut seen = 0usize;
            let mut found = None;
            let mut available: Vec<String> = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if let Some(field) = item.as_field() {
                    let k = decode_scalar_value(&field.key());
                    if k == key {
                        if seen == occurrence && found.is_none() {
                            found = Some(i);
                        }
                        seen += 1;
                    }
                    if available.len() < 24 && !available.contains(&k) {
                        available.push(k);
                    }
                }
            }
            match found {
                Some(i) => i,
                None => {
                    return Err(AppError::new(
                        ErrorCode::EntryNotFound,
                        format!("entry '{entry_id}' not found: no field '{key}' occurrence {occurrence} in '{}'", parent.entry_id),
                    )
                    .with_details(serde_json::json!({
                        "entry_id": entry_id,
                        "parent_entry_id": parent.entry_id,
                        "segment": last,
                        "available_keys": available,
                    })));
                }
            }
        }
    };
    let infos = item_infos(state, &parent.container, &parent.entry_id);
    let item = items[index];
    let info = infos
        .get(index)
        .cloned()
        .ok_or_else(|| AppError::internal("item metadata unavailable"))?;
    let mut user_path = parent.segments.clone();
    user_path.push(info.user_segment.clone());
    Ok(ResolvedEntry {
        entry_id: info.entry_id.clone(),
        parent_entry_id: parent.entry_id.clone(),
        parent_segments: parent.segments.clone(),
        user_path,
        parent_field: parent.field,
        parent_header: parent.header.clone(),
        item,
        info,
    })
}

/// Summary for an arbitrary entry ID (used by `get_entry_context`).
pub fn summary_for_entry_id(
    state: &ParsedState,
    entry_id: &str,
) -> Result<crate::inspector::views::EntrySummary, AppError> {
    let resolved = resolve_entry(state, entry_id)?;
    Ok(resolved.info.summary())
}

/// Read access to the raw text of a syntax element.
pub fn element_text(state: &ParsedState, range: TextRange) -> &[u8] {
    &state.source[range.to_range()]
}
