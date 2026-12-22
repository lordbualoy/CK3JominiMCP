//! Source text formatting helpers shared by the structured edit operations.

use crate::inspector::entries::{ContainerGeometry, ItemInfo};
use crate::mcp::errors::{AppError, ErrorCode};
use crate::parser::decode_bytes;
use jomini::text::syntax::{EditError, TextEdit, TextRange, TextSize, apply_edits};

/// Serialize a byte error from `apply_edits` into an internal error.
pub fn edit_error_to_app(error: EditError) -> AppError {
    AppError::internal(format!(
        "computed source edit could not be applied: {error}"
    ))
}

pub fn make_edit(start: usize, end: usize, text: impl Into<Vec<u8>>) -> TextEdit {
    let start = start as u32;
    let end = end as u32;
    TextEdit::new(
        TextRange::new(TextSize::new(start), TextSize::new(end)),
        text.into(),
    )
}

pub fn empty_range(offset: usize) -> TextRange {
    TextRange::empty(TextSize::new(offset as u32))
}

pub fn text_range(start: usize, end: usize) -> TextRange {
    TextRange::new(TextSize::new(start as u32), TextSize::new(end as u32))
}

/// Apply exactly one precomputed edit.
pub fn apply_single_edit(source: &[u8], edit: &TextEdit) -> Result<Vec<u8>, AppError> {
    apply_edits(source, [edit]).map_err(edit_error_to_app)
}

pub fn detect_newline(source: &[u8]) -> &'static str {
    if source.windows(2).any(|window| window == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Detect the indentation unit used by a file: a tab when tab-indented lines
/// exist, otherwise the smallest positive run of leading spaces, defaulting
/// to a tab (the CK3 convention).
pub fn detect_indent_unit(source: &[u8]) -> String {
    let text = decode_bytes(source);
    let mut saw_tab = false;
    let mut min_spaces: Option<usize> = None;
    for line in text.lines() {
        let mut ws_len = 0usize;
        let mut has_tab = false;
        for ch in line.chars() {
            match ch {
                ' ' => ws_len += 1,
                '\t' => {
                    ws_len += 1;
                    has_tab = true;
                }
                _ => break,
            }
        }
        if ws_len == 0 || ws_len == line.chars().count() {
            continue;
        }
        if has_tab {
            saw_tab = true;
        } else {
            min_spaces = Some(min_spaces.map_or(ws_len, |current| current.min(ws_len)));
        }
    }
    if saw_tab {
        "\t".to_string()
    } else if let Some(spaces) = min_spaces {
        " ".repeat(spaces.clamp(1, 8))
    } else {
        "\t".to_string()
    }
}

pub fn line_start(source: &[u8], offset: usize) -> usize {
    let offset = offset.min(source.len());
    match source[..offset].iter().rposition(|&b| b == b'\n') {
        Some(pos) => pos + 1,
        None => 0,
    }
}

/// End of the line containing `offset`, excluding the line break.
pub fn line_end_no_newline(source: &[u8], offset: usize) -> usize {
    let offset = offset.min(source.len());
    let mut end = offset;
    while end < source.len() && source[end] != b'\n' {
        end += 1;
    }
    if end > offset && source[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

/// Offset just after the line break that ends the line containing `offset`, or
/// the end of the source when that line has no line break.
pub fn next_line_start(source: &[u8], offset: usize) -> usize {
    let offset = offset.min(source.len());
    match source[offset..].iter().position(|&b| b == b'\n') {
        Some(pos) => offset + pos + 1,
        None => source.len(),
    }
}

pub fn is_horizontal_ws(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == b' ' || b == b'\t')
}

fn is_all_whitespace(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| b.is_ascii_whitespace())
}

/// The text between the start of `offset`'s line and `offset` is whitespace only.
pub fn starts_line(source: &[u8], offset: usize) -> bool {
    let ls = line_start(source, offset);
    is_horizontal_ws(&source[ls..offset.min(source.len())])
}

/// Whitespace followed by an optional `#` comment.
fn suffix_is_trivia(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i == bytes.len() || bytes[i] == b'#'
}

/// The source after `offset` up to the end of its line is whitespace,
/// optionally followed by a comment.
pub fn rest_of_line_is_trivia(source: &[u8], offset: usize) -> bool {
    let offset = offset.min(source.len());
    let end = line_end_no_newline(source, offset);
    suffix_is_trivia(&source[offset..end.max(offset)])
}

/// Leading spaces/tabs of the line containing `offset`.
pub fn indent_of_line(source: &[u8], offset: usize) -> String {
    let ls = line_start(source, offset);
    let mut end = ls;
    while end < source.len() && (source[end] == b' ' || source[end] == b'\t') {
        end += 1;
    }
    String::from_utf8_lossy(&source[ls..end]).into_owned()
}

fn common_prefix(a: &str, b: &str) -> String {
    a.chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x)
        .collect()
}

/// Split text into lines, trim trailing whitespace, drop leading/trailing
/// blank lines, and remove the common leading indentation of the remaining
/// non-blank lines. Relative indentation is preserved.
pub fn dedent_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            line.trim_end_matches([' ', '\t']).to_string()
        })
        .collect();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return lines;
    }
    let mut common: Option<String> = None;
    for line in lines.iter().filter(|line| !line.trim().is_empty()) {
        let ws: String = line
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect();
        common = Some(match common {
            Some(current) => common_prefix(&current, &ws),
            None => ws,
        });
    }
    let prefix = common.unwrap_or_default();
    lines
        .into_iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                line.strip_prefix(prefix.as_str())
                    .unwrap_or(&line)
                    .to_string()
            }
        })
        .collect()
}

/// Join lines with `nl`, prefixing every non-empty line with `base`.
pub fn join_indented(lines: &[String], base: &str, nl: &str) -> String {
    lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{base}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join(nl)
}

/// Prefix every non-empty line with `unit`.
pub fn indent_more(lines: &[String], unit: &str) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{unit}{line}")
            }
        })
        .collect()
}

/// How an insertion is positioned inside a container.
#[derive(Debug, Clone, Copy)]
pub enum Placement<'a> {
    Append,
    Before(&'a str),
    After(&'a str),
}

pub fn normalize_placement<'a>(
    before_key: Option<&'a str>,
    after_key: Option<&'a str>,
) -> Result<Placement<'a>, AppError> {
    match (before_key, after_key) {
        (Some(_), Some(_)) => Err(AppError::invalid_params(
            "specify at most one of before_key and after_key",
        )),
        (Some(key), None) => {
            if key.is_empty() {
                Err(AppError::invalid_params("before_key must not be empty"))
            } else {
                Ok(Placement::Before(key))
            }
        }
        (None, Some(key)) => {
            if key.is_empty() {
                Err(AppError::invalid_params("after_key must not be empty"))
            } else {
                Ok(Placement::After(key))
            }
        }
        (None, None) => Ok(Placement::Append),
    }
}

fn find_anchor<'a>(
    items: &'a [ItemInfo],
    key: &str,
    container_entry_id: &str,
) -> Result<&'a ItemInfo, AppError> {
    items
        .iter()
        .find(|info| info.key.as_deref() == Some(key))
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::FieldNotFound,
                format!("anchor field '{key}' was not found in block '{container_entry_id}'"),
            )
            .with_details(serde_json::json!({
                "key": key,
                "entry_id": container_entry_id,
            }))
        })
}

/// Plan a single edit that inserts `snippet` into `container`.
///
/// The snippet is dedented and re-indented to the container. Empty inline
/// blocks are expanded to multiple lines. Appending to an unclosed block also
/// adds the missing closing brace.
pub fn plan_insert(
    source: &[u8],
    geometry: &ContainerGeometry,
    items: &[ItemInfo],
    container_entry_id: &str,
    placement: Placement<'_>,
    snippet: &str,
) -> Result<(TextRange, Vec<u8>), AppError> {
    let lines = dedent_lines(snippet);
    if lines.is_empty() {
        return Err(AppError::invalid_params("insertion snippet is empty"));
    }
    let nl = detect_newline(source);
    let unit = detect_indent_unit(source);

    match placement {
        Placement::Before(key) => {
            let anchor = find_anchor(items, key, container_entry_id)?;
            let anchor_start = anchor.range_start.min(source.len());
            let ls = line_start(source, anchor_start);
            let indent = indent_of_line(source, anchor_start);
            if is_horizontal_ws(&source[ls..anchor_start]) {
                let text = format!("{}{}", join_indented(&lines, &indent, nl), nl);
                Ok((empty_range(ls), text.into_bytes()))
            } else {
                let text = format!("{} ", join_indented(&lines, &indent, nl));
                Ok((empty_range(anchor_start), text.into_bytes()))
            }
        }
        Placement::After(key) => {
            let anchor = find_anchor(items, key, container_entry_id)?;
            let anchor_end = anchor.range_end.min(source.len());
            let indent = indent_of_line(source, anchor.range_start);
            if rest_of_line_is_trivia(source, anchor_end) {
                let offset = next_line_start(source, anchor_end);
                let mut text = String::new();
                if offset == source.len() && !source.is_empty() && !source.ends_with(b"\n") {
                    text.push_str(nl);
                }
                text.push_str(&join_indented(&lines, &indent, nl));
                text.push_str(nl);
                Ok((empty_range(offset), text.into_bytes()))
            } else {
                let text = format!(" {} ", join_indented(&lines, &indent, nl));
                Ok((empty_range(anchor_end), text.into_bytes()))
            }
        }
        Placement::Append => {
            if geometry.is_root {
                if source.is_empty() {
                    Ok((
                        empty_range(0),
                        format!("{}{}", join_indented(&lines, "", nl), nl).into_bytes(),
                    ))
                } else if source.ends_with(b"\n") {
                    Ok((
                        empty_range(source.len()),
                        format!("{}{}", join_indented(&lines, "", nl), nl).into_bytes(),
                    ))
                } else {
                    Ok((
                        empty_range(source.len()),
                        format!("{}{}{}", nl, join_indented(&lines, "", nl), nl).into_bytes(),
                    ))
                }
            } else if let Some(close_start) = geometry.close_brace_start {
                let close_start = close_start.min(source.len());
                let close_line_start = line_start(source, close_start);
                let prefix = &source[close_line_start..close_start];
                let open_end = geometry.open_brace_end.min(close_start);
                let inner = &source[open_end..close_start];
                if is_horizontal_ws(prefix) {
                    // The closing brace is alone on its line (after indentation).
                    let close_indent = String::from_utf8_lossy(prefix).into_owned();
                    let child_indent = format!("{close_indent}{unit}");
                    if is_all_whitespace(inner) {
                        let replacement = format!(
                            "{}{}{}{}",
                            nl,
                            join_indented(&lines, &child_indent, nl),
                            nl,
                            close_indent
                        );
                        Ok((text_range(open_end, close_start), replacement.into_bytes()))
                    } else {
                        let text = format!("{}{}", join_indented(&lines, &child_indent, nl), nl);
                        Ok((empty_range(close_line_start), text.into_bytes()))
                    }
                } else {
                    // Inline closing brace, e.g. `key = { }` or `key = { a = 1 }`.
                    let open_indent = indent_of_line(source, geometry.range_start);
                    let close_indent = open_indent.clone();
                    let child_indent = format!("{open_indent}{unit}");
                    if is_all_whitespace(inner) {
                        let replacement = format!(
                            "{}{}{}{}",
                            nl,
                            join_indented(&lines, &child_indent, nl),
                            nl,
                            close_indent
                        );
                        Ok((text_range(open_end, close_start), replacement.into_bytes()))
                    } else {
                        let text = format!(
                            "{}{}{}{}",
                            nl,
                            join_indented(&lines, &child_indent, nl),
                            nl,
                            close_indent
                        );
                        Ok((empty_range(close_start), text.into_bytes()))
                    }
                }
            } else {
                // Unclosed block: append and add the missing closing brace.
                let open_indent = indent_of_line(source, geometry.range_start);
                let child_indent = format!("{open_indent}{unit}");
                let open_end = geometry.open_brace_end.min(source.len());
                let inner_end = geometry.range_end.min(source.len()).max(open_end);
                let inner = &source[open_end..inner_end];
                if is_all_whitespace(inner) {
                    let replacement = format!(
                        "{}{}{}{}}}",
                        nl,
                        join_indented(&lines, &child_indent, nl),
                        nl,
                        open_indent
                    );
                    Ok((text_range(open_end, inner_end), replacement.into_bytes()))
                } else {
                    let sep = if source[..inner_end].ends_with(b"\n") {
                        ""
                    } else {
                        nl
                    };
                    let text = format!(
                        "{}{}{}{}}}",
                        sep,
                        join_indented(&lines, &child_indent, nl),
                        nl,
                        open_indent
                    );
                    Ok((empty_range(inner_end), text.into_bytes()))
                }
            }
        }
    }
}

/// Plan a deletion of the source range `start..end`. If the item is alone on
/// its line(s) apart from indentation and an optional trailing comment, the
/// complete line(s) including the line break are removed.
pub fn plan_removal(source: &[u8], start: usize, end: usize) -> (TextRange, Vec<u8>) {
    let start = start.min(source.len());
    let end = end.min(source.len()).max(start);
    let ls = line_start(source, start);
    let le_no_nl = line_end_no_newline(source, end);
    let prefix = &source[ls..start];
    let suffix_start = end.min(le_no_nl);
    let suffix = &source[suffix_start..le_no_nl.max(suffix_start)];
    if is_horizontal_ws(prefix) && suffix_is_trivia(suffix) {
        let le = next_line_start(source, end);
        (text_range(ls, le), Vec::new())
    } else {
        let mut extended_end = end;
        while extended_end < source.len()
            && (source[extended_end] == b' ' || source[extended_end] == b'\t')
        {
            extended_end += 1;
        }
        (text_range(start, extended_end), Vec::new())
    }
}

/// Re-indent a field's raw source for moving: the original line indentation
/// is stripped from continuation lines so insertion can apply a new base.
pub fn moved_field_snippet(source: &[u8], start: usize, end: usize) -> String {
    let start = start.min(source.len());
    let end = end.min(source.len()).max(start);
    let text = decode_bytes(&source[start..end]);
    let old_base = indent_of_line(source, start);
    let mut lines = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let stripped = if i == 0 || old_base.is_empty() {
            line
        } else {
            line.strip_prefix(old_base.as_str()).unwrap_or(line)
        };
        lines.push(stripped.trim_end_matches([' ', '\t']).to_string());
    }
    lines.join("\n")
}
