//! Entry reference search over scalar tokens (keys, values and strings).

use crate::document::manager::DocumentManager;
use crate::inspector::entries::{Container, item_block, item_infos};
use crate::mcp::errors::AppError;
use crate::parser::diagnostics::{RangeJson, range_json};
use crate::parser::jomini::ParsedState;
use crate::parser::{decode_scalar_raw, decode_scalar_value};
use crate::search::scope::{ScopeError, ScopeInfo, ScopedFile, resolve_scope};
use jomini::text::syntax::{Item, ScalarToken, Value as AstValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindEntryReferencesArgs {
    /// Entry identifier / key / string value to look for.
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
    /// Search field keys (default true).
    #[serde(default)]
    pub include_keys: Option<bool>,
    /// Search quoted string values (default true).
    #[serde(default)]
    pub include_strings: Option<bool>,
    /// Case-sensitive matching (default true).
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    /// Match `name` as a substring rather than a full token value (default false).
    #[serde(default)]
    pub substring: Option<bool>,
    /// Exclude root-level block definitions of `name` (default false).
    #[serde(default)]
    pub exclude_definitions: Option<bool>,
    /// Maximum matches returned (default 100).
    #[serde(default)]
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReferenceMatch {
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    pub entry_id: String,
    pub parent_entry_id: String,
    pub path: Vec<String>,
    /// `field_key`, `value`, `bare_value` or `string`.
    pub role: String,
    /// `quoted` or `unquoted`.
    pub token_kind: String,
    pub is_definition: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub raw_text: String,
    pub value: String,
    pub range: RangeJson,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindEntryReferencesData {
    #[serde(flatten)]
    pub scope: ScopeInfo,
    pub name: String,
    pub include_keys: bool,
    pub include_strings: bool,
    pub case_sensitive: bool,
    pub substring: bool,
    pub exclude_definitions: bool,
    pub max_results: usize,
    pub files_scanned: usize,
    pub files_truncated: bool,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub errors: Vec<ScopeError>,
    pub matches: Vec<ReferenceMatch>,
}

struct RefWalker<'a> {
    state: &'a ParsedState,
    file: &'a ScopedFile,
    name: &'a str,
    include_keys: bool,
    include_strings: bool,
    case_sensitive: bool,
    substring: bool,
    exclude_definitions: bool,
    max_results: usize,
    matches: Vec<ReferenceMatch>,
    match_count: usize,
}

impl<'a> RefWalker<'a> {
    fn name_matches(&self, candidate: &str) -> bool {
        let candidate_cmp;
        let needle_cmp;
        let (haystack, needle): (&str, &str) = if self.case_sensitive {
            (candidate, self.name)
        } else {
            candidate_cmp = candidate.to_ascii_lowercase();
            needle_cmp = self.name.to_ascii_lowercase();
            (&candidate_cmp, &needle_cmp)
        };
        if self.substring {
            haystack.contains(needle)
        } else {
            haystack == needle
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_token(
        &mut self,
        token: &ScalarToken<'_, '_>,
        role: &str,
        token_kind: &str,
        is_definition: bool,
        entry_id: &str,
        parent_entry_id: &str,
        key: Option<&str>,
        path: Vec<String>,
    ) {
        let value = decode_scalar_value(token);
        if !self.name_matches(&value) {
            return;
        }
        if is_definition && self.exclude_definitions {
            return;
        }
        self.match_count += 1;
        if self.matches.len() >= self.max_results {
            return;
        }
        let source = self.state.source.as_ref();
        let range = range_json(source, &self.state.line_index, token.syntax().text_range());
        let line = range.start_line;
        let column = range.start_column;
        self.matches.push(ReferenceMatch {
            file_path: self.file.file_path.clone(),
            document_id: self.file.document_id.clone(),
            version: self.file.version,
            entry_id: entry_id.to_string(),
            parent_entry_id: parent_entry_id.to_string(),
            path,
            role: role.to_string(),
            token_kind: token_kind.to_string(),
            is_definition,
            key: key.map(str::to_string),
            raw_text: decode_scalar_raw(token),
            value,
            range,
            line,
            column,
        });
    }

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
            let mut item_path = segments.to_vec();
            item_path.push(info.user_segment.clone());
            match item {
                Item::Field(field) => {
                    let block_valued = matches!(
                        field.value(),
                        Some(AstValue::Block(_)) | Some(AstValue::HeaderedBlock(_))
                    );
                    let is_definition = at_root && block_valued;
                    let key_token = field.key();
                    let key_decoded = decode_scalar_value(&key_token);
                    if self.include_keys {
                        let token_kind = if key_token.is_quoted() {
                            "quoted"
                        } else {
                            "unquoted"
                        };
                        self.push_token(
                            &key_token,
                            "field_key",
                            token_kind,
                            is_definition,
                            &info.entry_id,
                            entry_id,
                            Some(&key_decoded),
                            item_path.clone(),
                        );
                    }
                    if let Some(AstValue::Scalar(token)) = field.value() {
                        let quoted = token.is_quoted();
                        if !quoted || self.include_strings {
                            let (role, token_kind) = if quoted {
                                ("string", "quoted")
                            } else {
                                ("value", "unquoted")
                            };
                            self.push_token(
                                &token,
                                role,
                                token_kind,
                                false,
                                &info.entry_id,
                                entry_id,
                                Some(&key_decoded),
                                item_path.clone(),
                            );
                        }
                    }
                    if let Some((block, _)) = item_block(item) {
                        self.walk(
                            &Container::Block(block),
                            &info.entry_id,
                            &item_path,
                            false,
                            depth + 1,
                        );
                    }
                }
                Item::Value(value) => {
                    if let AstValue::Scalar(token) = value {
                        let quoted = token.is_quoted();
                        if !quoted || self.include_strings {
                            let (role, token_kind) = if quoted {
                                ("string", "quoted")
                            } else {
                                ("bare_value", "unquoted")
                            };
                            self.push_token(
                                token,
                                role,
                                token_kind,
                                false,
                                &info.entry_id,
                                entry_id,
                                None,
                                item_path.clone(),
                            );
                        }
                    }
                    if let Some((block, _)) = item_block(item) {
                        self.walk(
                            &Container::Block(block),
                            &info.entry_id,
                            &item_path,
                            false,
                            depth + 1,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

pub fn find_entry_references(
    manager: &DocumentManager,
    args: &FindEntryReferencesArgs,
) -> Result<FindEntryReferencesData, AppError> {
    if args.name.is_empty() {
        return Err(AppError::invalid_params("name must not be empty"));
    }
    let include_keys = args.include_keys.unwrap_or(true);
    let include_strings = args.include_strings.unwrap_or(true);
    let case_sensitive = args.case_sensitive.unwrap_or(true);
    let substring = args.substring.unwrap_or(false);
    let exclude_definitions = args.exclude_definitions.unwrap_or(false);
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
        let mut walker = RefWalker {
            state: &state,
            file,
            name: &args.name,
            include_keys,
            include_strings,
            case_sensitive,
            substring,
            exclude_definitions,
            max_results,
            matches: Vec::new(),
            match_count: 0,
        };
        walker.walk(&root_container, "root", &[], true, 0);
        match_count += walker.match_count;
        matches.extend(walker.matches);
    }
    let returned = matches.len();
    Ok(FindEntryReferencesData {
        scope: scope.info,
        name: args.name.clone(),
        include_keys,
        include_strings,
        case_sensitive,
        substring,
        exclude_definitions,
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
