//! Syntax-aware script text search and effect/trigger name usage search.

use crate::document::manager::DocumentManager;
use crate::inspector::entries::{Container, VALUE_PREVIEW_CHARS, item_block, item_infos};
use crate::mcp::errors::AppError;
use crate::parser::decode_bytes;
use crate::parser::diagnostics::{RangeJson, offset_range_json};
use crate::parser::jomini::ParsedState;
use crate::parser::truncate_preview;
use crate::search::scope::{ScopeError, ScopeInfo, ScopedFile, resolve_scope};
use crate::search::text::{context_text, line_text, lines_range_text};
use jomini::text::syntax::SyntaxKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ----------------------------------------------------------------------
// search_script
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SearchScriptArgs {
    /// Text to search for.
    pub query: String,
    /// Open document to search (includes unsaved in-memory edits).
    #[serde(default)]
    pub document_id: Option<String>,
    /// Single file path to search (uses cached source when the file is open).
    #[serde(default)]
    pub path: Option<String>,
    /// Directory to search.
    #[serde(default)]
    pub directory: Option<String>,
    /// Recurse into subdirectories for directory scope (default true).
    #[serde(default)]
    pub recursive: Option<bool>,
    /// File extensions for directory scope (default server config).
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    /// Case-sensitive matching (default false, ASCII case folding).
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    /// Only match whole words (default false).
    #[serde(default)]
    pub whole_word: Option<bool>,
    /// Include matches inside `#` comments (default false).
    #[serde(default)]
    pub include_comments: Option<bool>,
    /// Include matches inside quoted strings (default true).
    #[serde(default)]
    pub include_strings: Option<bool>,
    /// Context lines before/after each match (default 1, max 10).
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Maximum matches returned (default 100).
    #[serde(default)]
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptMatch {
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub byte_start: usize,
    pub byte_end: usize,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub range: RangeJson,
    pub match_text: String,
    pub line_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchScriptData {
    #[serde(flatten)]
    pub scope: ScopeInfo,
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub include_comments: bool,
    pub include_strings: bool,
    pub context_lines: usize,
    pub max_results: usize,
    pub files_scanned: usize,
    pub files_truncated: bool,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub errors: Vec<ScopeError>,
    pub matches: Vec<ScriptMatch>,
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn bytes_match_at(haystack: &[u8], start: usize, needle: &[u8], case_sensitive: bool) -> bool {
    let Some(slice) = haystack.get(start..start + needle.len()) else {
        return false;
    };
    if case_sensitive {
        slice == needle
    } else {
        slice
            .iter()
            .zip(needle.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

/// Scan `haystack` for non-overlapping occurrences of `needle`. The callback
/// returns `false` to stop scanning early.
fn scan_matches(
    haystack: &[u8],
    needle: &[u8],
    case_sensitive: bool,
    whole_word: bool,
    mut on_match: impl FnMut(usize, usize) -> bool,
) {
    if needle.is_empty() || needle.len() > haystack.len() {
        return;
    }
    let n = needle.len();
    let mut i = 0usize;
    while i + n <= haystack.len() {
        if bytes_match_at(haystack, i, needle, case_sensitive) {
            let boundary_ok = !whole_word
                || ((i == 0 || !is_word_byte(haystack[i - 1]))
                    && (i + n == haystack.len() || !is_word_byte(haystack[i + n])));
            if boundary_ok {
                if !on_match(i, i + n) {
                    return;
                }
                i += n;
                continue;
            }
        }
        i += 1;
    }
}

/// Byte ranges of comment and/or quoted tokens that script search must skip.
fn excluded_ranges(
    state: &ParsedState,
    include_comments: bool,
    include_strings: bool,
) -> Vec<(usize, usize)> {
    if include_comments && include_strings {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    for token in state.tree().tokens() {
        let excluded = match token.kind() {
            SyntaxKind::Comment => !include_comments,
            SyntaxKind::Quoted => !include_strings,
            _ => false,
        };
        if excluded {
            let range = token.text_range();
            let start = range.start().to_usize();
            let end = range.end().to_usize();
            if start < end {
                ranges.push((start, end));
            }
        }
    }
    ranges
}

fn overlaps_excluded(start: usize, end: usize, excluded: &[(usize, usize)]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let index = excluded.partition_point(|&(_, ex_end)| ex_end <= start);
    index < excluded.len() && excluded[index].0 < end
}

fn build_script_match(
    state: &ParsedState,
    file: &ScopedFile,
    start: usize,
    end: usize,
    context_lines: usize,
) -> ScriptMatch {
    let source = state.source.as_ref();
    let range = offset_range_json(source, &state.line_index, start, end);
    let source_line_text = line_text(source, &state.line_index, range.start_line);
    let (context_before, context_after) = if context_lines == 0 {
        (None, None)
    } else {
        let total = crate::document::session::count_lines(source).max(1);
        let before_from = range.start_line.saturating_sub(context_lines).max(1);
        let before_to = range.start_line.saturating_sub(1);
        let before = if before_from <= before_to {
            Some(lines_range_text(
                source,
                &state.line_index,
                before_from,
                before_to,
            ))
        } else {
            None
        };
        let after_from = range.end_line + 1;
        let after_to = range.end_line.saturating_add(context_lines).min(total);
        let after = if after_from <= after_to && after_from <= total {
            Some(lines_range_text(
                source,
                &state.line_index,
                after_from,
                after_to,
            ))
        } else {
            None
        };
        (before, after)
    };
    ScriptMatch {
        file_path: file.file_path.clone(),
        document_id: file.document_id.clone(),
        version: file.version,
        byte_start: start,
        byte_end: end,
        line: range.start_line,
        column: range.start_column,
        end_line: range.end_line,
        end_column: range.end_column,
        range,
        match_text: decode_bytes(&source[start..end]),
        line_text: source_line_text,
        context_before,
        context_after,
    }
}

pub fn search_script(
    manager: &DocumentManager,
    args: &SearchScriptArgs,
) -> Result<SearchScriptData, AppError> {
    if args.query.is_empty() {
        return Err(AppError::invalid_params("query must not be empty"));
    }
    let case_sensitive = args.case_sensitive.unwrap_or(false);
    let whole_word = args.whole_word.unwrap_or(false);
    let include_comments = args.include_comments.unwrap_or(false);
    let include_strings = args.include_strings.unwrap_or(true);
    let context_lines = args.context_lines.unwrap_or(1).min(10);
    let upper = manager.config().max_result_limit.max(1);
    let max_results = args.max_results.unwrap_or(100).clamp(1, upper);

    let scope = resolve_scope(
        manager,
        args.document_id.as_deref(),
        args.path.as_deref(),
        args.directory.as_deref(),
        args.recursive,
        args.extensions.clone(),
    )?;

    let needle = args.query.as_bytes();
    let mut matches: Vec<ScriptMatch> = Vec::new();
    let mut match_count = 0usize;
    for file in &scope.files {
        let state = ParsedState::parse(file.source.clone());
        let excluded = excluded_ranges(&state, include_comments, include_strings);
        scan_matches(
            file.source.as_ref(),
            needle,
            case_sensitive,
            whole_word,
            |start, end| {
                if overlaps_excluded(start, end, &excluded) {
                    return true;
                }
                match_count += 1;
                if matches.len() < max_results {
                    matches.push(build_script_match(&state, file, start, end, context_lines));
                }
                true
            },
        );
    }

    let returned = matches.len();
    Ok(SearchScriptData {
        scope: scope.info,
        query: args.query.clone(),
        case_sensitive,
        whole_word,
        include_comments,
        include_strings,
        context_lines,
        max_results,
        files_scanned: scope.files.len(),
        files_truncated: scope.files_truncated,
        match_count,
        returned,
        truncated: match_count > returned,
        errors: scope.errors,
        matches,
    })
}

// ----------------------------------------------------------------------
// find_effect_usage / find_trigger_usage
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct UsageSearchArgs {
    /// Effect or trigger identifier to look for.
    pub name: String,
    /// Open document to search.
    #[serde(default)]
    pub document_id: Option<String>,
    /// Single file path to search.
    #[serde(default)]
    pub path: Option<String>,
    /// Directory to search.
    #[serde(default)]
    pub directory: Option<String>,
    /// Recurse into subdirectories for directory scope (default true).
    #[serde(default)]
    pub recursive: Option<bool>,
    /// File extensions for directory scope (default server config).
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    /// Include root-level block definitions `name = { ... }` (default false).
    #[serde(default)]
    pub include_definitions: Option<bool>,
    /// Include scalar/other values that are not `yes` or blocks (default false).
    #[serde(default)]
    pub include_non_call_values: Option<bool>,
    /// Maximum matches returned (default 100).
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Context lines before/after each match (default 1, max 10).
    #[serde(default)]
    pub context_lines: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageMatch {
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub usage_kind: String,
    pub entry_id: String,
    pub parent_entry_id: String,
    pub path: Vec<String>,
    pub key: String,
    pub is_definition: bool,
    /// `definition`, `yes_value`, `block` or `non_call_value`.
    pub call_form: String,
    pub value_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    pub range: RangeJson,
    pub line: usize,
    pub column: usize,
    pub context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSearchData {
    #[serde(flatten)]
    pub scope: ScopeInfo,
    pub name: String,
    /// `effect` or `trigger`.
    pub usage_kind: String,
    pub include_definitions: bool,
    pub include_non_call_values: bool,
    pub max_results: usize,
    pub context_lines: usize,
    pub files_scanned: usize,
    pub files_truncated: bool,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub errors: Vec<ScopeError>,
    pub matches: Vec<UsageMatch>,
}

struct UsageWalker<'a> {
    state: &'a ParsedState,
    file: &'a ScopedFile,
    name: &'a str,
    usage_kind: &'a str,
    include_definitions: bool,
    include_non_call_values: bool,
    context_lines: usize,
    max_results: usize,
    matches: Vec<UsageMatch>,
    match_count: usize,
}

impl<'a> UsageWalker<'a> {
    fn walk(
        &mut self,
        container: &Container<'_, '_>,
        entry_id: &str,
        segments: &[String],
        at_root: bool,
        depth: usize,
    ) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let items = container.items();
        let infos = item_infos(self.state, container, entry_id);
        for (item, info) in items.iter().zip(infos.iter()) {
            if info.item_kind == "field" && info.key.as_deref() == Some(self.name) {
                self.consider(info, entry_id, segments, at_root);
            }
            if let Some((block, _)) = item_block(item) {
                let mut child_segments = segments.to_vec();
                child_segments.push(info.user_segment.clone());
                self.walk(
                    &Container::Block(block),
                    &info.entry_id,
                    &child_segments,
                    false,
                    depth + 1,
                );
            }
        }
    }

    fn consider(
        &mut self,
        info: &crate::inspector::entries::ItemInfo,
        parent_entry_id: &str,
        segments: &[String],
        at_root: bool,
    ) {
        let block_valued = matches!(info.value_kind.as_str(), "block" | "headered_block");
        let is_definition = at_root && block_valued;
        let (include, call_form) = if is_definition {
            (self.include_definitions, "definition")
        } else if info.value_kind == "scalar"
            && info
                .value
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case("yes"))
        {
            (true, "yes_value")
        } else if block_valued {
            (true, "block")
        } else {
            (self.include_non_call_values, "non_call_value")
        };
        if !include {
            return;
        }
        self.match_count += 1;
        if self.matches.len() >= self.max_results {
            return;
        }
        let source = self.state.source.as_ref();
        let context = context_text(
            source,
            &self.state.line_index,
            info.range.start_line,
            info.range.end_line,
            self.context_lines,
        );
        let mut path = segments.to_vec();
        path.push(info.user_segment.clone());
        self.matches.push(UsageMatch {
            file_path: self.file.file_path.clone(),
            document_id: self.file.document_id.clone(),
            version: self.file.version,
            usage_kind: self.usage_kind.to_string(),
            entry_id: info.entry_id.clone(),
            parent_entry_id: parent_entry_id.to_string(),
            path,
            key: info.key.clone().unwrap_or_default(),
            is_definition,
            call_form: call_form.to_string(),
            value_kind: info.value_kind.clone(),
            value_preview: info.value_preview.clone(),
            line: info.range.start_line,
            column: info.range.start_column,
            range: info.range.clone(),
            context,
        });
    }
}

fn find_usage(
    manager: &DocumentManager,
    usage_kind: &'static str,
    args: &UsageSearchArgs,
) -> Result<UsageSearchData, AppError> {
    if args.name.trim().is_empty() {
        return Err(AppError::invalid_params("name must not be empty"));
    }
    let include_definitions = args.include_definitions.unwrap_or(false);
    let include_non_call_values = args.include_non_call_values.unwrap_or(false);
    let context_lines = args.context_lines.unwrap_or(1).min(10);
    let upper = manager.config().max_result_limit.max(1);
    let max_results = args.max_results.unwrap_or(100).clamp(1, upper);

    let scope = resolve_scope(
        manager,
        args.document_id.as_deref(),
        args.path.as_deref(),
        args.directory.as_deref(),
        args.recursive,
        args.extensions.clone(),
    )?;

    let mut matches = Vec::new();
    let mut match_count = 0usize;
    for file in &scope.files {
        let state = ParsedState::parse(file.source.clone());
        let root_container = Container::from_tree(state.tree());
        let mut walker = UsageWalker {
            state: &state,
            file,
            name: &args.name,
            usage_kind,
            include_definitions,
            include_non_call_values,
            context_lines,
            max_results,
            matches: Vec::new(),
            match_count: 0,
        };
        walker.walk(&root_container, "root", &[], true, 0);
        match_count += walker.match_count;
        matches.extend(walker.matches);
    }
    let returned = matches.len();
    Ok(UsageSearchData {
        scope: scope.info,
        name: args.name.clone(),
        usage_kind: usage_kind.to_string(),
        include_definitions,
        include_non_call_values,
        max_results,
        context_lines,
        files_scanned: scope.files.len(),
        files_truncated: scope.files_truncated,
        match_count,
        returned,
        truncated: match_count > returned,
        errors: scope.errors,
        matches,
    })
}

/// Find syntactic usages of an effect name (`yes` values, blocks, optionally
/// definitions and other values). Purely syntactic; not a CK3 interpreter.
pub fn find_effect_usage(
    manager: &DocumentManager,
    args: &UsageSearchArgs,
) -> Result<UsageSearchData, AppError> {
    find_usage(manager, "effect", args)
}

/// Find syntactic usages of a trigger name (`yes` values, blocks, optionally
/// definitions and other values). Purely syntactic; not a CK3 interpreter.
pub fn find_trigger_usage(
    manager: &DocumentManager,
    args: &UsageSearchArgs,
) -> Result<UsageSearchData, AppError> {
    find_usage(manager, "trigger", args)
}

/// Truncate a snippet for JSON previews.
pub fn snippet_preview(text: &str) -> String {
    truncate_preview(text, VALUE_PREVIEW_CHARS)
}

#[allow(dead_code)]
fn _arc_marker(_: Arc<[u8]>) {}
