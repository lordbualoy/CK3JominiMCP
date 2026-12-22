//! Line and context extraction helpers shared by search and context tools.

use crate::document::session::count_lines;
use crate::parser::decode_bytes;
use jomini::text::syntax::LineIndex;

/// Byte range of a 1-based line, excluding its line terminator.
pub fn line_range_bytes(source: &[u8], line_index: &LineIndex, line: usize) -> (usize, usize) {
    let len = source.len();
    if line == 0 {
        return (0, 0);
    }
    let Some(range) = line_index.line_range((line - 1) as u32) else {
        return (len, len);
    };
    let start = range.start().to_usize().min(len);
    let mut end = range.end().to_usize().min(len);
    if end > start && source[end - 1] == b'\n' {
        end -= 1;
    }
    if end > start && source[end - 1] == b'\r' {
        end -= 1;
    }
    (start, end)
}

/// Decoded text of a 1-based line, without the line terminator.
pub fn line_text(source: &[u8], line_index: &LineIndex, line: usize) -> String {
    let (start, end) = line_range_bytes(source, line_index, line);
    if start >= end {
        return String::new();
    }
    decode_bytes(&source[start..end])
}

/// Decoded text of 1-based lines `start_line..=end_line` joined with `\n`.
pub fn lines_range_text(
    source: &[u8],
    line_index: &LineIndex,
    start_line: usize,
    end_line: usize,
) -> String {
    let total = count_lines(source);
    if total == 0 || start_line > end_line {
        return String::new();
    }
    let start = start_line.max(1);
    let end = end_line.min(total);
    if start > end {
        return String::new();
    }
    let mut out = String::new();
    for line in start..=end {
        if line > start {
            out.push('\n');
        }
        out.push_str(&line_text(source, line_index, line));
    }
    out
}

/// Context window around `start_line..=end_line` expanded by `context_lines`
/// lines on both sides, clamped to the source extent.
pub fn context_text(
    source: &[u8],
    line_index: &LineIndex,
    start_line: usize,
    end_line: usize,
    context_lines: usize,
) -> String {
    let total = count_lines(source).max(1);
    let from = start_line.saturating_sub(context_lines).max(1);
    let to = end_line.saturating_add(context_lines).min(total);
    lines_range_text(source, line_index, from, to)
}
