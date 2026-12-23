//! Root-relative document search and batch effect/trigger search. Each file is
//! parsed at most once per operation and open documents are reused from the
//! persistent cache.

use crate::document::manager::DocumentManager;
use crate::entry_ops::list_top_level_entries;
use crate::filesystem::paths::{display_path, normalize_relative_path};
use crate::filesystem::storage::read_file_limited;
use crate::inspector::entries::{Container, item_block, item_infos};
use crate::mcp::errors::AppError;
use crate::parser::diagnostics::{RangeJson, offset_range_json};
use crate::parser::jomini::ParsedState;
use crate::search::scope::{MAX_DIRECTORY_FILES, ScopeError};
use crate::search::text::{context_text, line_text};
use jomini::text::syntax::SyntaxKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopLevelRef {
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub occurrence: usize,
    pub range: RangeJson,
    pub start: usize,
    pub end: usize,
}

fn top_level_refs(state: &ParsedState) -> Vec<TopLevelRef> {
    list_top_level_entries(state)
        .into_iter()
        .map(|entry| TopLevelRef {
            entry_id: entry.entry_id,
            key: entry.key,
            occurrence: entry.occurrence,
            range: entry.range,
            start: entry.start,
            end: entry.end,
        })
        .collect()
}

fn containing_top_level(entries: &[TopLevelRef], offset: usize) -> Option<TopLevelRef> {
    entries
        .iter()
        .find(|entry| entry.start <= offset && offset < entry.end)
        .or_else(|| {
            entries
                .iter()
                .find(|entry| entry.start <= offset && offset <= entry.end)
        })
        .cloned()
}

// ----------------------------------------------------------------------
// File / root collection helpers
// ----------------------------------------------------------------------

struct TargetFile {
    root: String,
    relative_path: String,
    canonical: PathBuf,
}

fn target_roots(
    manager: &DocumentManager,
    root: Option<&str>,
    roots: Option<&[String]>,
) -> Result<Vec<String>, AppError> {
    if let Some(list) = roots {
        let cleaned: Vec<String> = list
            .iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        if !cleaned.is_empty() {
            for name in &cleaned {
                manager.policy().root_by_name(name)?;
            }
            return Ok(cleaned);
        }
    }
    if let Some(name) = root.filter(|name| !name.trim().is_empty()) {
        let name = name.trim().to_string();
        manager.policy().root_by_name(&name)?;
        return Ok(vec![name]);
    }
    let names = manager.policy().root_names();
    if names.is_empty() {
        return Err(AppError::invalid_params(
            "root is required (no named roots are configured)",
        ));
    }
    Ok(names)
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.replace('\\', "/");
    let path = path.replace('\\', "/");
    fn matches(p: &[u8], s: &[u8], memo: &mut HashMap<(usize, usize), bool>) -> bool {
        if let Some(&known) = memo.get(&(p.len(), s.len())) {
            return known;
        }
        let result = if p.is_empty() {
            s.is_empty()
        } else if p[0] == b'*' {
            if p.get(1) == Some(&b'*') {
                let mut candidates = vec![2usize];
                if p.get(2) == Some(&b'/') {
                    candidates.push(3);
                }
                candidates.into_iter().any(|next_p| {
                    matches(&p[next_p..], s, memo) || (!s.is_empty() && matches(p, &s[1..], memo))
                })
            } else {
                matches(&p[1..], s, memo)
                    || (!s.is_empty() && s[0] != b'/' && matches(p, &s[1..], memo))
            }
        } else if p[0] == b'?' {
            !s.is_empty() && matches(&p[1..], &s[1..], memo)
        } else {
            !s.is_empty() && p[0] == s[0] && matches(&p[1..], &s[1..], memo)
        };
        memo.insert((p.len(), s.len()), result);
        result
    }
    matches(pattern.as_bytes(), path.as_bytes(), &mut HashMap::new())
}

fn extension_allowed(extensions: &[String], relative: &str) -> bool {
    if extensions.is_empty() {
        return true;
    }
    let ext = relative
        .rsplit('.')
        .next()
        .filter(|ext| !ext.contains('/'))
        .unwrap_or("")
        .to_ascii_lowercase();
    extensions
        .iter()
        .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
        .any(|candidate| candidate == ext)
}

fn collect_target_files(
    manager: &DocumentManager,
    root: &str,
    path: Option<&str>,
    extensions: &[String],
    files_truncated: &mut bool,
) -> Result<Vec<TargetFile>, AppError> {
    let root_cfg = manager.policy().root_by_name(root)?;
    let mut files = Vec::new();
    if let Some(rel) = path.filter(|p| !p.trim().is_empty()) {
        let rel = normalize_relative_path(rel)?;
        if let Ok(resolved) = manager.policy().resolve_file_in_root(root, &rel) {
            files.push(TargetFile {
                root: root.to_string(),
                relative_path: resolved.relative_path.unwrap_or(rel),
                canonical: resolved.canonical,
            });
            return Ok(files);
        }
        let dir = manager.policy().resolve_dir_in_root(root, &rel)?;
        let (paths, truncated) = crate::filesystem::paths::collect_files(
            &dir.canonical,
            true,
            extensions,
            MAX_DIRECTORY_FILES,
        )?;
        *files_truncated |= truncated;
        for canonical in paths {
            let relative = canonical
                .strip_prefix(&root_cfg.canonical)
                .ok()
                .map(|rel| {
                    rel.components()
                        .filter_map(|component| match component {
                            std::path::Component::Normal(part) => {
                                Some(part.to_string_lossy().into_owned())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            files.push(TargetFile {
                root: root.to_string(),
                relative_path: relative,
                canonical,
            });
        }
        return Ok(files);
    }
    let (paths, truncated) = crate::filesystem::paths::collect_files(
        &root_cfg.canonical,
        true,
        extensions,
        MAX_DIRECTORY_FILES,
    )?;
    *files_truncated |= truncated;
    for canonical in paths {
        let relative = canonical
            .strip_prefix(&root_cfg.canonical)
            .ok()
            .map(|rel| {
                rel.components()
                    .filter_map(|component| match component {
                        std::path::Component::Normal(part) => {
                            Some(part.to_string_lossy().into_owned())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        files.push(TargetFile {
            root: root.to_string(),
            relative_path: relative,
            canonical,
        });
    }
    Ok(files)
}

struct LoadedFile {
    root: String,
    relative_path: String,
    display_path: String,
    source: Arc<[u8]>,
    document_id: Option<String>,
    version: Option<u64>,
    dirty: Option<bool>,
}

fn load_file(manager: &DocumentManager, file: &TargetFile) -> Result<LoadedFile, AppError> {
    let cached = manager.cached_source_for_path(&file.canonical);
    if let Some(cached) = cached {
        return Ok(LoadedFile {
            root: file.root.clone(),
            relative_path: file.relative_path.clone(),
            display_path: cached.path,
            source: cached.source,
            document_id: cached.document_id,
            version: cached.version,
            dirty: Some(cached.dirty),
        });
    }
    let bytes = read_file_limited(&file.canonical, manager.config().max_file_size_bytes)?;
    Ok(LoadedFile {
        root: file.root.clone(),
        relative_path: file.relative_path.clone(),
        display_path: display_path(&file.canonical),
        source: Arc::from(bytes.into_boxed_slice()),
        document_id: None,
        version: None,
        dirty: None,
    })
}

// ----------------------------------------------------------------------
// search_documents
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct SearchDocumentsArgs {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default, alias = "roots")]
    pub roots: Option<Vec<String>>,
    #[serde(default)]
    pub document_id: Option<String>,
    /// Relative file or directory path within the root.
    #[serde(default)]
    pub path: Option<String>,
    /// Relative glob applied to file paths.
    #[serde(default, alias = "file_glob")]
    pub glob: Option<String>,
    /// Match field keys equal to this value.
    #[serde(default)]
    pub entry_key: Option<String>,
    /// Match a dotted/slashed key path (for example `options.base_tax`).
    #[serde(default)]
    pub key_path: Option<String>,
    /// Match decoded scalar values.
    #[serde(default)]
    pub scalar_value: Option<String>,
    /// Source text search query.
    #[serde(default, alias = "text", alias = "exact_text")]
    pub query: Option<String>,
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    #[serde(default)]
    pub substring: Option<bool>,
    #[serde(default)]
    pub include_comments: Option<bool>,
    #[serde(default)]
    pub include_strings: Option<bool>,
    #[serde(default)]
    pub context_lines: Option<usize>,
    #[serde(default)]
    pub max_results: Option<usize>,
    #[serde(default)]
    pub extension: Option<String>,
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSearchMatch {
    pub root: String,
    pub relative_path: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    pub match_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scalar_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_level_entry: Option<TopLevelRef>,
    pub byte_start: usize,
    pub byte_end: usize,
    pub range: RangeJson,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub line_text: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSearchFileGroup {
    pub root: String,
    pub relative_path: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    pub match_count: usize,
    pub returned: usize,
    pub matches: Vec<DocumentSearchMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchDocumentsData {
    pub roots: Vec<String>,
    pub entry_key: Option<String>,
    pub key_path: Option<String>,
    pub scalar_value: Option<String>,
    pub query: Option<String>,
    pub case_sensitive: bool,
    pub substring: bool,
    pub include_comments: bool,
    pub include_strings: bool,
    pub context_lines: usize,
    pub max_results: usize,
    pub files_scanned: usize,
    pub files_parsed: usize,
    pub files_truncated: bool,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub errors: Vec<ScopeError>,
    pub files: Vec<DocumentSearchFileGroup>,
    pub matches: Vec<DocumentSearchMatch>,
}

#[allow(dead_code)]
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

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

fn overlaps(start: usize, end: usize, excluded: &[(usize, usize)]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let index = excluded.partition_point(|&(_, ex_end)| ex_end <= start);
    index < excluded.len() && excluded[index].0 < end
}

fn value_matches(candidate: &str, needle: &str, substring: bool, case_sensitive: bool) -> bool {
    if case_sensitive {
        if substring {
            candidate.contains(needle)
        } else {
            candidate == needle
        }
    } else {
        let candidate = candidate.to_ascii_lowercase();
        let needle = needle.to_ascii_lowercase();
        if substring {
            candidate.contains(&needle)
        } else {
            candidate == needle
        }
    }
}

fn normalize_key_path(input: &str) -> String {
    let trimmed = input.trim();
    let trimmed = trimmed
        .strip_prefix("root/")
        .or_else(|| trimmed.strip_prefix("root."))
        .unwrap_or(trimmed);
    trimmed
        .split(['/', '.'])
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

struct DocumentSearchContext<'a> {
    loaded: &'a LoadedFile,
    state: &'a ParsedState,
    top_level: Vec<TopLevelRef>,
    entry_key: Option<&'a str>,
    key_path: Option<&'a str>,
    scalar_value: Option<&'a str>,
    case_sensitive: bool,
    substring: bool,
    include_comments: bool,
    include_strings: bool,
    context_lines: usize,
    matches: Vec<DocumentSearchMatch>,
    match_count: usize,
}

impl<'a> DocumentSearchContext<'a> {
    #[allow(clippy::too_many_arguments)]
    fn push_match(
        &mut self,
        match_kind: &str,
        info: Option<&crate::inspector::entries::ItemInfo>,
        key_path: Option<String>,
        scalar_value: Option<String>,
        entry_id: Option<String>,
        key: Option<String>,
        start: usize,
        end: usize,
    ) {
        self.match_count += 1;
        let source = self.state.source.as_ref();
        let range = offset_range_json(source, &self.state.line_index, start, end);
        let excerpt = context_text(
            source,
            &self.state.line_index,
            range.start_line,
            range.end_line,
            self.context_lines,
        );
        self.matches.push(DocumentSearchMatch {
            root: self.loaded.root.clone(),
            relative_path: self.loaded.relative_path.clone(),
            file_path: self.loaded.display_path.clone(),
            document_id: self.loaded.document_id.clone(),
            version: self.loaded.version,
            dirty: self.loaded.dirty,
            match_kind: match_kind.to_string(),
            entry_id,
            key,
            key_path,
            scalar_value,
            value_kind: info.map(|info| info.value_kind.clone()),
            item_kind: info.map(|info| info.item_kind.clone()),
            top_level_entry: containing_top_level(&self.top_level, start),
            byte_start: start,
            byte_end: end,
            line: range.start_line,
            column: range.start_column,
            end_line: range.end_line,
            end_column: range.end_column,
            line_text: line_text(source, &self.state.line_index, range.start_line),
            excerpt,
            range,
        });
    }

    fn walk(&mut self, container: &Container<'_, '_>, segments: &[String], depth: usize) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let entry_id = if segments.is_empty() {
            "root".to_string()
        } else {
            // Recover canonical entry id from item info in the parent loop.
            String::new()
        };
        let items = container.items();
        let infos = item_infos(
            self.state,
            container,
            if segments.is_empty() {
                "root"
            } else {
                &entry_id
            },
        );
        // For nested containers we use the info entry ids of each child directly.
        for (item, info) in items.iter().zip(infos.iter()) {
            let mut path = segments.to_vec();
            path.push(info.user_segment.clone());
            let path_string = path.join(".");
            let key_ok = self.entry_key.is_none_or(|needle| {
                info.key.as_deref().is_some_and(|key| {
                    value_matches(key, needle, self.substring, self.case_sensitive)
                })
            });
            let path_ok = self.key_path.is_none_or(|needle| {
                value_matches(
                    &path_string,
                    &normalize_key_path(needle),
                    self.substring,
                    self.case_sensitive,
                )
            });
            let scalar_ok = self.scalar_value.is_none_or(|needle| {
                info.value.as_deref().is_some_and(|value| {
                    value_matches(value, needle, self.substring, self.case_sensitive)
                })
            });
            let has_item_criteria =
                self.entry_key.is_some() || self.key_path.is_some() || self.scalar_value.is_some();
            if has_item_criteria && key_ok && path_ok && scalar_ok {
                let (kind, start, end) = if self.scalar_value.is_some() {
                    (
                        "scalar_value",
                        info.value_start.unwrap_or(info.range_start),
                        info.value_end.unwrap_or(info.range_end),
                    )
                } else if self.key_path.is_some() {
                    ("key_path", info.range_start, info.range_end)
                } else {
                    ("entry_key", info.range_start, info.range_end)
                };
                self.push_match(
                    kind,
                    Some(info),
                    Some(path_string.clone()),
                    info.value.clone(),
                    Some(info.entry_id.clone()),
                    info.key.clone(),
                    start,
                    end,
                );
            }
            if let Some((block, _)) = item_block(item) {
                let child_entry_id = info.entry_id.clone();
                let child_infos = item_infos(self.state, &Container::Block(block), &child_entry_id);
                let child_items = block.items().collect::<Vec<_>>();
                for (child, child_info) in child_items.iter().zip(child_infos.iter()) {
                    self.walk_item(child, child_info, &path, depth + 1);
                }
                let _ = child_entry_id;
            }
        }
    }

    fn walk_item(
        &mut self,
        item: &jomini::text::syntax::Item<'_, '_>,
        info: &crate::inspector::entries::ItemInfo,
        segments: &[String],
        depth: usize,
    ) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let mut path = segments.to_vec();
        path.push(info.user_segment.clone());
        let path_string = path.join(".");
        let key_ok = self.entry_key.is_none_or(|needle| {
            info.key
                .as_deref()
                .is_some_and(|key| value_matches(key, needle, self.substring, self.case_sensitive))
        });
        let path_ok = self.key_path.is_none_or(|needle| {
            value_matches(
                &path_string,
                &normalize_key_path(needle),
                self.substring,
                self.case_sensitive,
            )
        });
        let scalar_ok = self.scalar_value.is_none_or(|needle| {
            info.value.as_deref().is_some_and(|value| {
                value_matches(value, needle, self.substring, self.case_sensitive)
            })
        });
        let has_item_criteria =
            self.entry_key.is_some() || self.key_path.is_some() || self.scalar_value.is_some();
        if has_item_criteria && key_ok && path_ok && scalar_ok {
            let (kind, start, end) = if self.scalar_value.is_some() {
                (
                    "scalar_value",
                    info.value_start.unwrap_or(info.range_start),
                    info.value_end.unwrap_or(info.range_end),
                )
            } else if self.key_path.is_some() {
                ("key_path", info.range_start, info.range_end)
            } else {
                ("entry_key", info.range_start, info.range_end)
            };
            self.push_match(
                kind,
                Some(info),
                Some(path_string.clone()),
                info.value.clone(),
                Some(info.entry_id.clone()),
                info.key.clone(),
                start,
                end,
            );
        }
        if let Some((block, _)) = item_block(item) {
            let child_entry_id = info.entry_id.clone();
            let child_infos = item_infos(self.state, &Container::Block(block), &child_entry_id);
            let child_items = block.items().collect::<Vec<_>>();
            for (child, child_info) in child_items.iter().zip(child_infos.iter()) {
                self.walk_item(child, child_info, &path, depth + 1);
            }
        }
    }

    fn search_text(&mut self, needle_text: &str, query: &str) {
        let needle = needle_text.as_bytes();
        if needle.is_empty() {
            return;
        }
        let source = self.state.source.as_ref();
        let excluded = excluded_ranges(self.state, self.include_comments, self.include_strings);
        let mut i = 0usize;
        while i + needle.len() <= source.len() {
            let slice = &source[i..i + needle.len()];
            let matched = if self.case_sensitive {
                slice == needle
            } else {
                slice
                    .iter()
                    .zip(needle.iter())
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
            };
            if matched {
                let end = i + needle.len();
                if !overlaps(i, end, &excluded) {
                    let top = containing_top_level(&self.top_level, i);
                    let top_ok = self.entry_key.is_none_or(|needle| {
                        top.as_ref()
                            .and_then(|entry| entry.key.as_deref())
                            .is_some_and(|key| {
                                value_matches(key, needle, self.substring, self.case_sensitive)
                            })
                    });
                    if top_ok {
                        self.push_match(
                            "text",
                            None,
                            None,
                            None,
                            top.as_ref().map(|entry| entry.entry_id.clone()),
                            top.and_then(|entry| entry.key),
                            i,
                            end,
                        );
                    }
                }
                i += needle.len();
                continue;
            }
            i += 1;
        }
        let _ = query;
    }
}

pub fn search_documents(
    manager: &DocumentManager,
    args: &SearchDocumentsArgs,
) -> Result<SearchDocumentsData, AppError> {
    let query = args.query.clone();
    let has_item_criteria =
        args.entry_key.is_some() || args.key_path.is_some() || args.scalar_value.is_some();
    if query.is_none() && !has_item_criteria {
        return Err(AppError::invalid_params(
            "specify a search criterion: query, entry_key, key_path or scalar_value",
        ));
    }
    let case_sensitive = args.case_sensitive.unwrap_or(false);
    let substring = args.substring.unwrap_or(false);
    let include_comments = args.include_comments.unwrap_or(false);
    let include_strings = args.include_strings.unwrap_or(true);
    let context_lines = args.context_lines.unwrap_or(1).min(10);
    let upper = manager.config().max_result_limit.max(1);
    let max_results = args.max_results.unwrap_or(100).clamp(1, upper);

    let mut extensions: Vec<String> = Vec::new();
    if let Some(ext) = &args.extension {
        extensions.push(ext.clone());
    }
    if let Some(list) = &args.extensions {
        extensions.extend(list.iter().cloned());
    }
    let extensions: Vec<String> = if extensions.is_empty() {
        crate::search::scope::resolve_extensions(manager, None)
    } else {
        crate::search::scope::resolve_extensions(manager, Some(extensions))
    };

    let mut roots = Vec::new();
    let mut files: Vec<TargetFile> = Vec::new();
    let mut errors = Vec::new();
    let mut files_truncated = false;
    let mut direct_open: Option<LoadedFile> = None;

    if let Some(document_id) = args
        .document_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    {
        let status = manager
            .get_document_status(document_id)
            .map_err(AppError::map_document_not_open)?;
        let source = manager
            .document_source(document_id)
            .map_err(AppError::map_document_not_open)?;
        let root = status.root_name.unwrap_or_else(|| status.root.clone());
        let rel = status.relative_path.unwrap_or_else(|| {
            std::path::Path::new(&status.path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let canonical = manager
            .policy()
            .root_by_name(&root)
            .ok()
            .and_then(|resolved_root| canonical_from_relative(&resolved_root.canonical, &rel))
            .or_else(|| std::fs::canonicalize(&status.path).ok())
            .unwrap_or_else(|| PathBuf::from(&status.path));
        roots.push(root.clone());
        files.push(TargetFile {
            root: root.clone(),
            relative_path: rel.clone(),
            canonical,
        });
        direct_open = Some(LoadedFile {
            root,
            relative_path: rel,
            display_path: status.path.clone(),
            source: source.source,
            document_id: Some(status.document_id.clone()),
            version: Some(status.version),
            dirty: Some(status.dirty),
        });
    } else {
        roots = target_roots(manager, args.root.as_deref(), args.roots.as_deref())?;
        for root in &roots {
            match collect_target_files(
                manager,
                root,
                args.path.as_deref(),
                &extensions,
                &mut files_truncated,
            ) {
                Ok(mut found) => files.append(&mut found),
                Err(error) => {
                    errors.push(ScopeError {
                        path: root.clone(),
                        error_code: error.code.as_str().to_string(),
                        message: error.message,
                    });
                }
            }
        }
    }

    let glob = args.glob.as_deref();
    files.retain(|file| {
        extension_allowed(&extensions, &file.relative_path)
            && glob.is_none_or(|pattern| glob_matches(pattern, &file.relative_path))
    });

    let mut total_match_count = 0usize;
    let mut returned_matches: Vec<DocumentSearchMatch> = Vec::new();
    let mut file_groups: Vec<DocumentSearchFileGroup> = Vec::new();
    let mut files_parsed = 0usize;

    for file in &files {
        let loaded = if let Some(loaded) = direct_open.take() {
            loaded
        } else {
            match load_file(manager, file) {
                Ok(loaded) => loaded,
                Err(error) => {
                    errors.push(ScopeError {
                        path: file.relative_path.clone(),
                        error_code: error.code.as_str().to_string(),
                        message: error.message,
                    });
                    continue;
                }
            }
        };
        let state = ParsedState::parse(loaded.source.clone());
        files_parsed += 1;
        let top_level = top_level_refs(&state);
        let mut context = DocumentSearchContext {
            loaded: &loaded,
            state: &state,
            top_level,
            entry_key: args.entry_key.as_deref(),
            key_path: args.key_path.as_deref(),
            scalar_value: args.scalar_value.as_deref(),
            case_sensitive,
            substring,
            include_comments,
            include_strings,
            context_lines,
            matches: Vec::new(),
            match_count: 0,
        };
        if let Some(query) = query.as_deref() {
            context.search_text(query, query);
        } else {
            let root = Container::from_tree(state.tree());
            context.walk(&root, &[], 0);
        }
        total_match_count += context.match_count;
        let mut local = context.matches;
        let file_count = local.len();
        if file_count == 0 {
            continue;
        }
        if returned_matches.len() >= max_results {
            local.clear();
        } else if returned_matches.len() + local.len() > max_results {
            local.truncate(max_results - returned_matches.len());
        }
        returned_matches.extend(local.clone());
        file_groups.push(DocumentSearchFileGroup {
            root: loaded.root.clone(),
            relative_path: loaded.relative_path.clone(),
            file_path: loaded.display_path.clone(),
            document_id: loaded.document_id.clone(),
            version: loaded.version,
            dirty: loaded.dirty,
            match_count: file_count,
            returned: local.len(),
            matches: local,
        });
    }

    let returned = returned_matches.len();
    Ok(SearchDocumentsData {
        roots,
        entry_key: args.entry_key.clone(),
        key_path: args.key_path.clone(),
        scalar_value: args.scalar_value.clone(),
        query,
        case_sensitive,
        substring,
        include_comments,
        include_strings,
        context_lines,
        max_results,
        files_scanned: files.len(),
        files_parsed,
        files_truncated,
        match_count: total_match_count,
        returned,
        truncated: total_match_count > returned,
        errors,
        files: file_groups,
        matches: returned_matches,
    })
}

fn canonical_from_relative(root: &std::path::Path, relative: &str) -> Option<PathBuf> {
    let mut joined = root.to_path_buf();
    for segment in relative.split('/').filter(|segment| !segment.is_empty()) {
        joined.push(segment);
    }
    Some(joined)
}

// ----------------------------------------------------------------------
// Batch effect / trigger usage search
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchUsageSearchArgs {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default, alias = "roots")]
    pub roots: Option<Vec<String>>,
    /// Names to search for. JSON aliases `effects`/`triggers` and
    /// `effect_names`/`trigger_names` are accepted.
    #[serde(
        default,
        alias = "effects",
        alias = "triggers",
        alias = "effect_names",
        alias = "trigger_names"
    )]
    pub names: Option<Vec<String>>,
    /// Single relative file or directory within the root(s).
    #[serde(default)]
    pub path: Option<String>,
    /// Relative file glob.
    #[serde(default, alias = "glob")]
    pub file_glob: Option<String>,
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    #[serde(default)]
    pub include_definitions: Option<bool>,
    #[serde(default)]
    pub include_non_call_values: Option<bool>,
    #[serde(default)]
    pub context_lines: Option<usize>,
    #[serde(default)]
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUsageMatch {
    pub name: String,
    pub usage_kind: String,
    pub root: String,
    pub relative_path: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    pub entry_id: String,
    pub parent_entry_id: String,
    pub key_segments: Vec<String>,
    pub key_path: String,
    pub key: String,
    pub is_definition: bool,
    pub call_form: String,
    pub value_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_level_entry: Option<TopLevelRef>,
    pub byte_start: usize,
    pub byte_end: usize,
    pub range: RangeJson,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub line_text: String,
    pub excerpt: String,
    pub context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUsageFileGroup {
    pub root: String,
    pub relative_path: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    pub match_count: usize,
    pub returned: usize,
    pub matches: Vec<BatchUsageMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUsageNameGroup {
    pub name: String,
    pub usage_kind: String,
    pub match_count: usize,
    pub returned: usize,
    pub truncated: bool,
    pub files: Vec<BatchUsageFileGroup>,
    pub matches: Vec<BatchUsageMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUsageSearchData {
    pub usage_kind: String,
    pub names: Vec<String>,
    pub roots: Vec<String>,
    pub include_definitions: bool,
    pub include_non_call_values: bool,
    pub max_results: usize,
    pub context_lines: usize,
    pub files_scanned: usize,
    pub files_parsed: usize,
    pub files_truncated: bool,
    pub total_match_count: usize,
    pub total_returned: usize,
    pub truncated: bool,
    pub errors: Vec<ScopeError>,
    pub groups: Vec<BatchUsageNameGroup>,
}

struct BatchWalker<'a> {
    state: &'a ParsedState,
    loaded: &'a LoadedFile,
    usage_kind: &'a str,
    names: &'a HashSet<String>,
    include_definitions: bool,
    include_non_call_values: bool,
    context_lines: usize,
    top_level: &'a [TopLevelRef],
    // per name -> (match_count, matches)
    collected: HashMap<String, (usize, Vec<BatchUsageMatch>)>,
}

impl<'a> BatchWalker<'a> {
    fn walk(
        &mut self,
        container: &Container<'_, '_>,
        segments: &[String],
        at_root: bool,
        depth: usize,
    ) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let items = container.items();
        let entry_id = if segments.is_empty() {
            "root".to_string()
        } else {
            // Parent entry id is only needed for parent_entry_id; derive from
            // the item info that led here when available. Root is fine for the
            // top-level traversal and child items use their info's parent.
            "root".to_string()
        };
        let infos = item_infos(self.state, container, &entry_id);
        for (item, info) in items.iter().zip(infos.iter()) {
            let mut path = segments.to_vec();
            path.push(info.user_segment.clone());
            if info.item_kind == "field"
                && let Some(key) = info.key.as_deref()
                && self.names.contains(key)
            {
                self.consider(info, segments, &path, at_root);
            }
            if let Some((block, _)) = item_block(item) {
                let child_entry_id = info.entry_id.clone();
                let child_infos = item_infos(self.state, &Container::Block(block), &child_entry_id);
                let child_items = block.items().collect::<Vec<_>>();
                for (child, child_info) in child_items.iter().zip(child_infos.iter()) {
                    self.walk_child(child, child_info, &child_entry_id, &path, depth + 1);
                }
            }
        }
    }

    fn walk_child(
        &mut self,
        item: &jomini::text::syntax::Item<'_, '_>,
        info: &crate::inspector::entries::ItemInfo,
        parent_entry_id: &str,
        segments: &[String],
        depth: usize,
    ) {
        const MAX_WALK_DEPTH: usize = 128;
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let mut path = segments.to_vec();
        path.push(info.user_segment.clone());
        if info.item_kind == "field"
            && let Some(key) = info.key.as_deref()
            && self.names.contains(key)
        {
            self.consider_with_parent(info, parent_entry_id, &path, false);
        }
        if let Some((block, _)) = item_block(item) {
            let child_entry_id = info.entry_id.clone();
            let child_infos = item_infos(self.state, &Container::Block(block), &child_entry_id);
            let child_items = block.items().collect::<Vec<_>>();
            for (child, child_info) in child_items.iter().zip(child_infos.iter()) {
                self.walk_child(child, child_info, &child_entry_id, &path, depth + 1);
            }
        }
    }

    fn consider(
        &mut self,
        info: &crate::inspector::entries::ItemInfo,
        segments: &[String],
        path: &[String],
        at_root: bool,
    ) {
        let parent_entry_id = if segments.is_empty() {
            "root".to_string()
        } else {
            let mut parent = segments.to_vec();
            parent.pop();
            format_entry_id(&parent)
        };
        let mut full_path = segments.to_vec();
        full_path.push(info.user_segment.clone());
        let _ = path;
        self.consider_with_parent(info, &parent_entry_id, &full_path, at_root);
    }

    fn consider_with_parent(
        &mut self,
        info: &crate::inspector::entries::ItemInfo,
        parent_entry_id: &str,
        path: &[String],
        at_root: bool,
    ) {
        let Some(name) = info.key.clone() else {
            return;
        };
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
        let entry = self
            .collected
            .entry(name.clone())
            .or_insert_with(|| (0, Vec::new()));
        entry.0 += 1;
        let source = self.state.source.as_ref();
        let range = info.range.clone();
        let excerpt = context_text(
            source,
            &self.state.line_index,
            range.start_line,
            range.end_line,
            self.context_lines,
        );
        let context = context_text(
            source,
            &self.state.line_index,
            range.start_line,
            range.end_line,
            self.context_lines,
        );
        let key_path = path.join(".");
        let match_record = BatchUsageMatch {
            name,
            usage_kind: self.usage_kind.to_string(),
            root: self.loaded.root.clone(),
            relative_path: self.loaded.relative_path.clone(),
            file_path: self.loaded.display_path.clone(),
            document_id: self.loaded.document_id.clone(),
            version: self.loaded.version,
            dirty: self.loaded.dirty,
            entry_id: info.entry_id.clone(),
            parent_entry_id: parent_entry_id.to_string(),
            key_segments: path.to_vec(),
            key_path,
            key: info.key.clone().unwrap_or_default(),
            is_definition,
            call_form: call_form.to_string(),
            value_kind: info.value_kind.clone(),
            value_preview: info.value_preview.clone(),
            top_level_entry: containing_top_level(self.top_level, info.range_start),
            byte_start: info.range_start,
            byte_end: info.range_end,
            line: range.start_line,
            column: range.start_column,
            end_line: range.end_line,
            end_column: range.end_column,
            line_text: line_text(source, &self.state.line_index, range.start_line),
            excerpt,
            context,
            range,
        };
        entry.1.push(match_record);
    }
}

fn format_entry_id(segments: &[String]) -> String {
    let mut id = "root".to_string();
    for segment in segments {
        let parsed = match crate::inspector::entries::parse_segment(segment) {
            Ok(crate::inspector::entries::SegmentSpec::Index(index)) => format!("#{index}"),
            Ok(crate::inspector::entries::SegmentSpec::Key { key, occurrence }) => {
                crate::inspector::entries::canonical_entry_segment(&key, occurrence)
            }
            Err(_) => segment.clone(),
        };
        id.push('/');
        id.push_str(&parsed);
    }
    id
}

fn batch_usage_search(
    manager: &DocumentManager,
    usage_kind: &'static str,
    args: &BatchUsageSearchArgs,
) -> Result<BatchUsageSearchData, AppError> {
    let raw_names: Vec<String> = args
        .names
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    if raw_names.is_empty() {
        return Err(AppError::invalid_params(format!(
            "names must contain at least one {} name",
            usage_kind
        )));
    }
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for name in raw_names {
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    let name_set: HashSet<String> = names.iter().cloned().collect();
    let include_definitions = args.include_definitions.unwrap_or(false);
    let include_non_call_values = args.include_non_call_values.unwrap_or(false);
    let context_lines = args.context_lines.unwrap_or(1).min(10);
    let upper = manager.config().max_result_limit.max(1);
    let max_results = args.max_results.unwrap_or(200).clamp(1, upper);
    let extensions = crate::search::scope::resolve_extensions(manager, args.extensions.clone());
    let roots = target_roots(manager, args.root.as_deref(), args.roots.as_deref())?;

    let mut files_truncated = false;
    let mut files: Vec<TargetFile> = Vec::new();
    let mut errors = Vec::new();
    for root in &roots {
        match collect_target_files(
            manager,
            root,
            args.path.as_deref(),
            &extensions,
            &mut files_truncated,
        ) {
            Ok(mut found) => files.append(&mut found),
            Err(error) => errors.push(ScopeError {
                path: root.clone(),
                error_code: error.code.as_str().to_string(),
                message: error.message,
            }),
        }
    }
    if let Some(pattern) = args.file_glob.as_deref().filter(|p| !p.trim().is_empty()) {
        files.retain(|file| glob_matches(pattern, &file.relative_path));
    }
    files.retain(|file| extension_allowed(&extensions, &file.relative_path));

    let mut groups_by_name: HashMap<String, BatchUsageNameGroup> = HashMap::new();
    for name in &names {
        groups_by_name.insert(
            name.clone(),
            BatchUsageNameGroup {
                name: name.clone(),
                usage_kind: usage_kind.to_string(),
                match_count: 0,
                returned: 0,
                truncated: false,
                files: Vec::new(),
                matches: Vec::new(),
            },
        );
    }

    let mut files_parsed = 0usize;
    let mut total_match_count = 0usize;
    for file in &files {
        let loaded = match load_file(manager, file) {
            Ok(loaded) => loaded,
            Err(error) => {
                errors.push(ScopeError {
                    path: file.relative_path.clone(),
                    error_code: error.code.as_str().to_string(),
                    message: error.message,
                });
                continue;
            }
        };
        let state = ParsedState::parse(loaded.source.clone());
        files_parsed += 1;
        let top_level = top_level_refs(&state);
        let root = Container::from_tree(state.tree());
        let mut walker = BatchWalker {
            state: &state,
            loaded: &loaded,
            usage_kind,
            names: &name_set,
            include_definitions,
            include_non_call_values,
            context_lines,
            top_level: &top_level,
            collected: HashMap::new(),
        };
        walker.walk(&root, &[], true, 0);
        let collected = walker.collected;
        for name in &names {
            let (file_count, file_matches) = collected.get(name).cloned().unwrap_or_default();
            if file_count == 0 && file_matches.is_empty() {
                continue;
            }
            total_match_count += file_count;
            let group = groups_by_name.get_mut(name).unwrap();
            group.match_count += file_count;
            let remaining = max_results.saturating_sub(group.matches.len());
            let mut returned_matches = file_matches;
            if remaining == 0 {
                returned_matches.clear();
            } else if returned_matches.len() > remaining {
                returned_matches.truncate(remaining);
            }
            let file_returned = returned_matches.len();
            group.returned += file_returned;
            group.matches.extend(returned_matches.clone());
            group.truncated = group.match_count > group.returned;
            group.files.push(BatchUsageFileGroup {
                root: loaded.root.clone(),
                relative_path: loaded.relative_path.clone(),
                file_path: loaded.display_path.clone(),
                document_id: loaded.document_id.clone(),
                version: loaded.version,
                dirty: loaded.dirty,
                match_count: file_count,
                returned: file_returned,
                matches: returned_matches,
            });
        }
    }

    let groups: Vec<BatchUsageNameGroup> = names
        .iter()
        .map(|name| groups_by_name.remove(name).unwrap())
        .collect();
    let total_returned: usize = groups.iter().map(|group| group.returned).sum();
    Ok(BatchUsageSearchData {
        usage_kind: usage_kind.to_string(),
        names,
        roots,
        include_definitions,
        include_non_call_values,
        max_results,
        context_lines,
        files_scanned: files.len(),
        files_parsed,
        files_truncated,
        total_match_count,
        total_returned,
        truncated: total_match_count > total_returned,
        errors,
        groups,
    })
}

pub fn find_effect_usages(
    manager: &DocumentManager,
    args: &BatchUsageSearchArgs,
) -> Result<BatchUsageSearchData, AppError> {
    batch_usage_search(manager, "effect", args)
}

pub fn find_trigger_usages(
    manager: &DocumentManager,
    args: &BatchUsageSearchArgs,
) -> Result<BatchUsageSearchData, AppError> {
    batch_usage_search(manager, "trigger", args)
}
