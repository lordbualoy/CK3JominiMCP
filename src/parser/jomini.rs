//! Jomini lossless syntax parsing wrapper.
//!
//! A [`ParsedState`] owns the source buffer together with the `OwnedParse`
//! produced by `jomini::text::syntax::parse_owned`, so the syntax tree and the
//! bytes it borrows are always kept together without self-referential unsafe
//! code.

use jomini::text::syntax::{LineIndex, OwnedParse, SyntaxTree, parse_owned};
use std::sync::Arc;

/// Owned source + lossless Jomini syntax tree + precomputed line index.
#[derive(Clone)]
pub struct ParsedState {
    pub source: Arc<[u8]>,
    pub parse: OwnedParse<Arc<[u8]>>,
    pub line_index: LineIndex,
}

impl std::fmt::Debug for ParsedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedState")
            .field("size", &self.source.len())
            .field("errors", &self.parse.errors().len())
            .finish()
    }
}

impl ParsedState {
    /// Parse `bytes` with the Jomini text syntax parser (lossless, recovering).
    ///
    /// # Panics
    /// Jomini offsets are `u32`; the document manager enforces a 32 MB maximum
    /// file size, far below the 4 GiB limit, before this is called.
    pub fn parse(bytes: impl Into<Arc<[u8]>>) -> Self {
        let source: Arc<[u8]> = bytes.into();
        debug_assert!(
            u32::try_from(source.len()).is_ok(),
            "source larger than 4 GiB cannot be parsed"
        );
        let parse = parse_owned(source.clone());
        let line_index = LineIndex::new(source.as_ref());
        Self {
            source,
            parse,
            line_index,
        }
    }

    /// The syntax tree view over the owned parse.
    pub fn tree(&self) -> SyntaxTree<'_, '_> {
        self.parse.tree()
    }

    pub fn errors(&self) -> &[jomini::text::syntax::SyntaxError] {
        self.parse.errors()
    }

    /// Rough memory accounting for cache capacity decisions. Counts the source
    /// buffer, the token/node tables and fixed bookkeeping overhead.
    pub fn estimated_memory_bytes(&self) -> u64 {
        let tree = self.tree();
        let nodes = tree.node_count() as u64;
        let tokens = tree.token_count() as u64;
        // Node: kind+flags (2) + 3 u32 (12) ~= 16 bytes.
        // Token: kind (1) + padding + start/end (8) ~= 12-16 bytes.
        self.source.len() as u64 + nodes * 16 + tokens * 16 + 1024
    }
}
