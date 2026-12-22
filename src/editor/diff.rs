//! Unified diff generation for edit previews and comparisons.

use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};

/// Default number of context lines in generated unified diffs.
pub const DEFAULT_DIFF_CONTEXT: usize = 3;
/// Maximum characters of unified diff text returned in a single response.
pub const DEFAULT_MAX_DIFF_CHARS: usize = 200_000;

/// Serializable unified diff plus change counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffData {
    pub unified: String,
    pub additions: usize,
    pub deletions: usize,
    pub changed: usize,
    /// True when `unified` was cut at the configured character limit.
    pub truncated: bool,
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n... diff truncated ...\n");
    (out, true)
}

/// Compute a unified diff between `old` and `new` line-oriented text.
///
/// `label` is used in the `a/` and `b/` headers. Both inputs are decoded
/// lossily for diffing; the source itself is never modified.
pub fn unified_diff(
    old: &[u8],
    new: &[u8],
    label: &str,
    context: usize,
    max_chars: usize,
) -> DiffData {
    let old_text = String::from_utf8_lossy(old);
    let new_text = String::from_utf8_lossy(new);
    let diff = TextDiff::from_lines(old_text.as_ref(), new_text.as_ref());

    let mut additions = 0usize;
    let mut deletions = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => additions += 1,
            ChangeTag::Delete => deletions += 1,
            ChangeTag::Equal => {}
        }
    }

    let header_a = format!("a/{label}");
    let header_b = format!("b/{label}");
    let unified = diff
        .unified_diff()
        .context_radius(context)
        .header(&header_a, &header_b)
        .to_string();
    let (unified, truncated) = truncate_chars(&unified, max_chars);
    DiffData {
        unified,
        additions,
        deletions,
        changed: additions + deletions,
        truncated,
    }
}
