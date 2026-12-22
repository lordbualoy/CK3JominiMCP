//! Diagnostics computed from the Jomini syntax tree with line/column mapping.

use crate::parser::decode_bytes;
use crate::parser::jomini::ParsedState;
use jomini::text::syntax::{
    AstNode, LineIndex, MissingDelimiter, SyntaxErrorKind, SyntaxKind, SyntaxTree, TextRange,
    TextSize, Value,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Byte offsets plus 1-based line and character column positions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeJson {
    pub start: usize,
    pub end: usize,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

/// Information about a delimiter the source is missing at EOF.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MissingDelimiterJson {
    pub construct: String,
    pub expected: String,
    pub opening_range: RangeJson,
}

/// One parser diagnostic (recoverable syntax error or heuristic warning).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    /// `"error"` or `"warning"`.
    pub severity: String,
    /// Stable upper-snake code, e.g. `UNCLOSED_BLOCK`.
    pub code: String,
    /// Parser error kind name, e.g. `UnclosedBlock`.
    pub kind: String,
    pub message: String,
    /// Jomini always recovers; syntax errors keep the full tree available.
    pub recoverable: bool,
    /// Fatal parsing failures happen before parsing (I/O, limits), not here.
    pub fatal: bool,
    pub range: RangeJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_delimiter: Option<MissingDelimiterJson>,
}

/// Counts of errors and warnings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticSummary {
    pub errors: usize,
    pub warnings: usize,
}

impl DiagnosticSummary {
    pub fn total(&self) -> usize {
        self.errors + self.warnings
    }
}

/// Compute the 1-based line and character column of a byte offset.
pub fn position(source: &[u8], line_index: &LineIndex, offset: usize) -> (usize, usize) {
    let offset = offset.min(source.len());
    let clamped = TextSize::new(offset as u32);
    let lc = line_index.line_col(clamped);
    let line_start = line_index
        .line_range(lc.line)
        .map(|r| r.start().to_usize())
        .unwrap_or(0);
    let prefix = &source[line_start.min(source.len())..offset];
    let column = decode_bytes(prefix).chars().count() + 1;
    (lc.line as usize + 1, column)
}

/// Convert a byte range into offsets and 1-based line/column positions.
pub fn range_json(source: &[u8], line_index: &LineIndex, range: TextRange) -> RangeJson {
    let start = range.start().to_usize();
    let end = range.end().to_usize();
    offset_range_json(source, line_index, start, end)
}

/// Convert raw byte offsets into offsets and 1-based line/column positions.
pub fn offset_range_json(
    source: &[u8],
    line_index: &LineIndex,
    start: usize,
    end: usize,
) -> RangeJson {
    let len = source.len();
    let start = start.min(len);
    let end = end.min(len).max(start);
    let (start_line, start_column) = position(source, line_index, start);
    let (end_line, end_column) = position(source, line_index, end);
    RangeJson {
        start,
        end,
        start_line,
        start_column,
        end_line,
        end_column,
    }
}

fn screaming_snake(name: &str) -> String {
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

fn construct_name(kind: SyntaxKind) -> String {
    format!("{kind:?}").trim_end_matches("Missing").to_string()
}

fn missing_delimiter_json(
    source: &[u8],
    line_index: &LineIndex,
    missing: &MissingDelimiter,
) -> MissingDelimiterJson {
    MissingDelimiterJson {
        construct: format!("{:?}", missing.construct),
        expected: missing
            .expected()
            .missing_text()
            .map(str::to_string)
            .unwrap_or_else(|| construct_name(missing.expected())),
        opening_range: range_json(source, line_index, missing.opening_range),
    }
}

fn error_kind_name(kind: SyntaxErrorKind) -> String {
    format!("{kind:?}")
}

/// Build the complete diagnostics list from a parsed state: recoverable
/// Jomini syntax errors followed by heuristic structural warnings.
pub fn build_diagnostics(state: &ParsedState) -> Vec<Diagnostic> {
    let source = state.source.as_ref();
    let line_index = &state.line_index;
    let mut diagnostics = Vec::new();

    for error in state.errors() {
        let kind = error_kind_name(error.kind);
        diagnostics.push(Diagnostic {
            severity: "error".to_string(),
            code: screaming_snake(kind.as_str()),
            kind,
            message: error.message().to_string(),
            recoverable: true,
            fatal: false,
            range: range_json(source, line_index, error.range),
            missing_delimiter: error
                .missing_delimiter
                .as_ref()
                .map(|m| missing_delimiter_json(source, line_index, m)),
        });
    }

    diagnostics.extend(heuristic_warnings(source, line_index, state.tree()));
    diagnostics
}

/// Heuristic structural warnings that are detectable from syntax alone.
/// These are deliberately conservative and are not CK3 semantic validation.
fn heuristic_warnings(
    source: &[u8],
    line_index: &LineIndex,
    tree: SyntaxTree<'_, '_>,
) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    let root = tree.ast();
    let mut seen_block_keys: HashMap<String, usize> = HashMap::new();
    for item in root.items() {
        match item {
            jomini::text::syntax::Item::Field(field) => {
                let is_block = matches!(
                    field.value(),
                    Some(Value::Block(_)) | Some(Value::HeaderedBlock(_))
                );
                if is_block {
                    let key = crate::parser::decode_scalar_value(&field.key());
                    let count = seen_block_keys.entry(key.clone()).or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        let range = range_json(source, line_index, field.syntax().text_range());
                        warnings.push(Diagnostic {
                            severity: "warning".to_string(),
                            code: "DUPLICATE_TOP_LEVEL_KEY".to_string(),
                            kind: "DuplicateTopLevelKey".to_string(),
                            message: format!(
                                "top-level block identifier '{key}' is defined more than once"
                            ),
                            recoverable: true,
                            fatal: false,
                            range,
                            missing_delimiter: None,
                        });
                    }
                }
            }
            jomini::text::syntax::Item::Value(value) => {
                let range = range_json(source, line_index, value.text_range());
                warnings.push(Diagnostic {
                    severity: "warning".to_string(),
                    code: "LOOSE_TOP_LEVEL_VALUE".to_string(),
                    kind: "LooseTopLevelValue".to_string(),
                    message: "bare value at top level is not attached to a field".to_string(),
                    recoverable: true,
                    fatal: false,
                    range,
                    missing_delimiter: None,
                });
            }
            _ => {}
        }
    }
    warnings
}

pub fn summarize(diagnostics: &[Diagnostic]) -> DiagnosticSummary {
    let mut summary = DiagnosticSummary::default();
    for diagnostic in diagnostics {
        if diagnostic.severity == "error" {
            summary.errors += 1;
        } else {
            summary.warnings += 1;
        }
    }
    summary
}

/// True when `proposed` contains any error that is not already present in
/// `base` (compared by code+kind signature without byte offsets).
pub fn introduces_new_errors(base: &[Diagnostic], proposed: &[Diagnostic]) -> bool {
    let mut counts: HashMap<(&str, &str), usize> = HashMap::new();
    for d in base.iter().filter(|d| d.severity == "error") {
        *counts
            .entry((d.code.as_str(), d.kind.as_str()))
            .or_insert(0) += 1;
    }
    for d in proposed.iter().filter(|d| d.severity == "error") {
        let entry = counts
            .entry((d.code.as_str(), d.kind.as_str()))
            .or_insert(0);
        if *entry == 0 {
            return true;
        }
        *entry -= 1;
    }
    false
}
