//! Ordered syntax inspection, source ranges, outlines and comparison.

pub mod compare;
pub mod entries;
pub mod source;
pub mod views;

pub use compare::{
    CompareEntriesArgs, CompareEntriesData, CompareLocation, StructuralDifference, TopLevelDiff,
    compare_entries,
};
pub use entries::{
    Container, ItemInfo, ResolvedBlock, ResolvedEntry, canonical_entry_segment,
    canonical_user_segment, decode_entry_segment, encode_segment, entry_id_to_segments, item_infos,
    item_kind, resolve_block_path, resolve_entry, value_kind,
};
pub use source::{
    FileOutlineData, FindKeyArgs, FindKeyData, GetFileOutlineArgs, GetSourceRangeArgs,
    InspectBlockArgs, InspectBlockData, InspectEntryArgs, InspectEntryData, KeyMatch,
    ListFieldsArgs, ListFieldsData, SourceRangeData, find_key, get_file_outline, get_source_range,
    inspect_block, inspect_entry, list_fields,
};
pub use views::{EntrySummary, ItemView, OutlineEntry};
