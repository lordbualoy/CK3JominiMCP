//! Syntax-aware search: raw script search with token awareness, effect and
//! trigger usage, entry references and entry context.

pub mod context;
pub mod documents;
pub mod references;
pub mod scope;
pub mod syntax_search;
pub mod text;

pub use context::{
    AncestorInfo, EntryContextData, GetEntryContextArgs, SiblingContext, SourceContext,
    get_entry_context,
};
pub use documents::{
    BatchUsageFileGroup, BatchUsageMatch, BatchUsageNameGroup, BatchUsageSearchArgs,
    BatchUsageSearchData, DocumentSearchFileGroup, DocumentSearchMatch, SearchDocumentsArgs,
    SearchDocumentsData, TopLevelRef, find_effect_usages, find_trigger_usages, search_documents,
};
pub use references::{
    FindEntryReferencesArgs, FindEntryReferencesData, ReferenceMatch, find_entry_references,
};
pub use scope::{
    MAX_DIRECTORY_FILES, ResolvedScope, ScopeError, ScopeInfo, ScopedFile, resolve_extensions,
    resolve_scope,
};
pub use syntax_search::{
    ScriptMatch, SearchScriptArgs, SearchScriptData, UsageMatch, UsageSearchArgs, UsageSearchData,
    find_effect_usage, find_trigger_usage, search_script,
};
