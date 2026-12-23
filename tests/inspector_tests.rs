//! Inspection, source range, outline, key search and comparison tests.

mod common;

use ck3_jomini_mcp::inspector::{
    CompareEntriesArgs, FindKeyArgs, GetFileOutlineArgs, GetSourceRangeArgs, InspectBlockArgs,
    InspectEntryArgs,
};
use ck3_jomini_mcp::mcp::tools::{
    compare_entries, find_key, get_file_outline, get_source_range, inspect_block, inspect_entry,
};
use common::*;

fn open(manager: &ck3_jomini_mcp::DocumentManager, rel: &str) -> (String, serde_json::Value) {
    let response = call_open(manager, &fixture(rel));
    let data = ok(&response).clone();
    let id = data["document_id"].as_str().unwrap().to_string();
    (id, data)
}

fn inspect_args(document_id: &str, entry_id: &str) -> InspectEntryArgs {
    InspectEntryArgs {
        document_id: document_id.to_string(),
        entry_id: entry_id.to_string(),
        depth: None,
        include_source: None,
        max_items_per_block: None,
    }
}

// ----------------------------------------------------------------------
// inspect_entry and inspect_block
// ----------------------------------------------------------------------

#[test]
fn inspect_entry_expands_children_by_depth_and_item_limit() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");

    // Default: depth 2, source included, up to 200 children per block.
    let response = inspect_entry(&manager, &inspect_args(&doc, "root/example.0001"));
    let data = ok(&response);
    assert_eq!(data["entry_id"], "root/example.0001");
    assert_eq!(data["parent_entry_id"], "root");
    assert_eq!(data["path"], serde_json::json!(["example.0001"]));
    assert_eq!(data["range"]["start_line"], 4);
    let item = &data["item"];
    assert_eq!(item["entry_id"], "root/example.0001");
    assert_eq!(item["item_kind"], "field");
    assert_eq!(item["key"], "example.0001");
    assert_eq!(item["value_kind"], "block");
    assert_eq!(item["closed"], true);
    assert_eq!(item["child_count"], 4);
    assert!(
        item["source"]
            .as_str()
            .unwrap()
            .starts_with("example.0001 = {")
    );
    assert!(item["source"].as_str().unwrap().contains("option = {"));
    assert_eq!(item["source_truncated"], false);
    let children = item["children"].as_array().unwrap();
    assert_eq!(children.len(), 4);
    assert_eq!(children[0]["key"], "desc");
    assert_eq!(children[1]["key"], "trigger");
    assert_eq!(children[1]["children"].as_array().unwrap().len(), 3);
    // The grandchild `NOT` is expanded to depth 2, its children are not.
    let not_child = &children[1]["children"][2];
    assert_eq!(not_child["key"], "NOT");
    assert_eq!(not_child["children_truncated"], true);
    assert!(not_child.get("children").is_none());

    // depth=0 stops at the entry itself and flags unlisted children.
    let flat = inspect_entry(
        &manager,
        &InspectEntryArgs {
            depth: Some(0),
            include_source: Some(false),
            ..inspect_args(&doc, "root/example.0001")
        },
    );
    let flat_data = ok(&flat);
    let flat_item = &flat_data["item"];
    assert_eq!(flat_item["child_count"], 4);
    assert_eq!(flat_item["children_truncated"], true);
    assert!(flat_item.get("children").is_none());
    assert!(flat_item.get("source").is_none());
    assert!(flat_item.get("source_truncated").is_none());

    // depth=1 + max_items_per_block=2 returns two children and marks truncation.
    let limited = inspect_entry(
        &manager,
        &InspectEntryArgs {
            depth: Some(1),
            max_items_per_block: Some(2),
            ..inspect_args(&doc, "root/example.0001")
        },
    );
    let limited_data = ok(&limited);
    let limited_item = &limited_data["item"];
    let limited_children = limited_item["children"].as_array().unwrap();
    assert_eq!(limited_children.len(), 2);
    assert_eq!(limited_item["children_truncated"], true);
    assert_eq!(limited_children[0]["key"], "desc");
    assert!(limited_children[0].get("children").is_none());
    assert_eq!(limited_children[1]["key"], "trigger");
    assert_eq!(limited_children[1]["children_truncated"], true);
}

#[test]
fn inspect_block_and_list_fields_cover_root_nested_and_empty_blocks() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");

    // Root block.
    let root = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: doc.clone(),
            block_path: vec![],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    let root_data = ok(&root);
    assert_eq!(root_data["entry_id"], "root");
    assert_eq!(root_data["block_path"], serde_json::json!([]));
    assert_eq!(root_data["item_count"], 2);
    assert_eq!(root_data["items_truncated"], false);
    assert_eq!(root_data["closed"], true);
    assert_eq!(root_data["range"]["start"], 0);
    assert_eq!(
        root_data["range"]["end"].as_u64().unwrap(),
        std::fs::metadata(fixture("events/example_event.txt"))
            .unwrap()
            .len()
    );
    assert!(root_data["items"][0].get("source").is_none());

    // Nested block with custom item limit and source inclusion.
    let trigger = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: doc.clone(),
            block_path: vec!["example.0001".into(), "trigger".into()],
            depth: Some(0),
            include_source: Some(true),
            max_items_per_block: Some(1),
        },
    );
    let trigger_data = ok(&trigger);
    assert_eq!(trigger_data["entry_id"], "root/example.0001/trigger");
    assert_eq!(
        trigger_data["block_path"],
        serde_json::json!(["example.0001", "trigger"])
    );
    assert_eq!(trigger_data["closed"], true);
    assert_eq!(trigger_data["is_empty"], false);
    assert_eq!(trigger_data["item_count"], 3);
    assert_eq!(trigger_data["items_truncated"], true);
    assert_eq!(trigger_data["items"][0]["key"], "is_ruler");
    assert_eq!(trigger_data["items"][0]["source"], "is_ruler = yes");
    assert_eq!(trigger_data["items"][0]["source_truncated"], false);

    // list_fields only includes fields and reports duplicate occurrences.
    let root_fields = call_list_fields(&manager, &doc, &[]);
    let root_fields_data = ok(&root_fields);
    assert_eq!(root_fields_data["entry_id"], "root");
    assert_eq!(root_fields_data["field_count"], 2);
    assert_eq!(root_fields_data["item_count"], 2);
    assert_eq!(root_fields_data["fields"][0]["entry_id"], "root/namespace");
    assert_eq!(
        root_fields_data["fields"][1]["entry_id"],
        "root/example.0001"
    );
    assert_eq!(root_fields_data["fields"][1]["value_kind"], "block");
    assert_eq!(root_fields_data["fields"][1]["has_children"], true);
    assert_eq!(root_fields_data["fields"][1]["child_count"], 4);

    let trigger_fields = call_list_fields(&manager, &doc, &["example.0001", "trigger"]);
    let trigger_fields_data = ok(&trigger_fields);
    assert_eq!(trigger_fields_data["entry_id"], "root/example.0001/trigger");
    assert_eq!(trigger_fields_data["field_count"], 3);
    assert_eq!(
        trigger_fields_data["fields"][1]["entry_id"],
        "root/example.0001/trigger/age"
    );
    assert_eq!(trigger_fields_data["fields"][1]["operator"], ">=");

    // Empty block reporting.
    let (empty_doc, _) = open(&manager, "empty_blocks.txt");
    let empty = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: empty_doc.clone(),
            block_path: vec!["empty".into()],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    let empty_data = ok(&empty);
    assert_eq!(empty_data["is_empty"], true);
    assert_eq!(empty_data["closed"], true);
    assert_eq!(empty_data["item_count"], 0);
    let empty_fields = call_list_fields(&manager, &empty_doc, &["empty"]);
    assert_eq!(ok(&empty_fields)["field_count"], 0);

    // Duplicate keys keep occurrence-indexed IDs in list_fields.
    let (dup_doc, _) = open(&manager, "duplicate_keys.txt");
    let dup_root = call_list_fields(&manager, &dup_doc, &[]);
    let dup_data = ok(&dup_root);
    assert_eq!(dup_data["field_count"], 5);
    let ids: Vec<&str> = dup_data["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["entry_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "root/color",
            "root/color[1]",
            "root/block",
            "root/block[1]",
            "root/code"
        ]
    );
    assert_eq!(dup_data["fields"][1]["occurrence"], 1);
}

#[test]
fn inspection_errors_carry_structured_codes_and_document_metadata() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");

    let missing = inspect_entry(&manager, &inspect_args(&doc, "root/example.0001/nope"));
    let details = fail(&missing, "ENTRY_NOT_FOUND");
    assert_eq!(details["entry_id"], "root/example.0001/nope");
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);
    assert_eq!(missing.document_id.as_deref(), Some(doc.as_str()));
    assert_eq!(missing.version, Some(1));
    assert!(
        missing
            .path
            .as_deref()
            .unwrap()
            .ends_with("example_event.txt")
    );

    let bad_prefix = inspect_entry(&manager, &inspect_args(&doc, "example.0001/desc"));
    fail(&bad_prefix, "INVALID_PARAMS");
    let bad_index = inspect_entry(&manager, &inspect_args(&doc, "root/#99"));
    fail(&bad_index, "ENTRY_NOT_FOUND");
    let root_entry = inspect_entry(&manager, &inspect_args(&doc, "root"));
    fail(&root_entry, "INVALID_PARAMS");

    let bad_block_prefix = inspect_entry(
        &manager,
        &InspectEntryArgs {
            document_id: doc.clone(),
            entry_id: "root/not#a#segment".to_string(),
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    // Unknown keys are ENTRY_NOT_FOUND; malformed index segments are invalid params.
    fail(&bad_block_prefix, "ENTRY_NOT_FOUND");

    let missing_block = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: doc.clone(),
            block_path: vec!["example.0001".into(), "missing".into()],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    fail(&missing_block, "PATH_NOT_FOUND");

    let scalar_block = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: doc.clone(),
            block_path: vec!["namespace".into()],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    fail(&scalar_block, "BLOCK_NOT_FOUND");

    let out_of_range = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: doc.clone(),
            block_path: vec!["#99".into()],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    fail(&out_of_range, "PATH_NOT_FOUND");

    let missing_doc = inspect_entry(&manager, &inspect_args("doc-999", "root/example.0001"));
    let missing_doc_details = fail(&missing_doc, "DOCUMENT_NOT_FOUND");
    assert_eq!(missing_doc_details["document_id"], "doc-999");

    let missing_doc_fields = call_list_fields(&manager, "doc-999", &[]);
    fail(&missing_doc_fields, "DOCUMENT_NOT_FOUND");

    let missing_doc_block = inspect_block(
        &manager,
        &InspectBlockArgs {
            document_id: "doc-999".into(),
            block_path: vec![],
            depth: None,
            include_source: None,
            max_items_per_block: None,
        },
    );
    fail(&missing_doc_block, "DOCUMENT_NOT_FOUND");
}

// ----------------------------------------------------------------------
// find_key
// ----------------------------------------------------------------------

#[test]
fn find_key_recursive_filters_and_truncation() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "duplicate_keys.txt");

    let base = FindKeyArgs {
        document_id: doc.clone(),
        key: "item".to_string(),
        block_path: None,
        recursive: None,
        substring: None,
        case_sensitive: None,
        max_results: None,
    };
    let found = find_key(&manager, &base);
    let data = ok(&found);
    assert_eq!(data["entry_id"], "root");
    assert_eq!(data["key"], "item");
    assert_eq!(data["recursive"], true);
    assert_eq!(data["match_count"], 4);
    assert_eq!(data["returned"], 4);
    assert_eq!(data["truncated"], false);
    let matches = data["matches"].as_array().unwrap();
    let ids: Vec<&str> = matches
        .iter()
        .map(|m| m["entry_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "root/block/item",
            "root/block/item[1]",
            "root/block/nested/item",
            "root/block[1]/item"
        ]
    );
    assert_eq!(matches[0]["parent_entry_id"], "root/block");
    assert_eq!(matches[0]["path"], serde_json::json!(["block", "item"]));
    assert_eq!(matches[0]["value_preview"], "first");
    assert_eq!(matches[0]["occurrence"], 0);
    assert_eq!(matches[1]["occurrence"], 1);
    assert_eq!(matches[2]["entry_id"], "root/block/nested/item");
    assert_eq!(
        matches[2]["path"],
        serde_json::json!(["block", "nested", "item"])
    );
    assert_eq!(matches[2]["value_preview"], "inner");
    assert_eq!(matches[3]["entry_id"], "root/block[1]/item");
    assert_eq!(matches[3]["value_preview"], "third");

    // Recursive false at the root only lists direct fields.
    let shallow = find_key(
        &manager,
        &FindKeyArgs {
            recursive: Some(false),
            ..base.clone()
        },
    );
    assert_eq!(ok(&shallow)["match_count"], 0);

    // Starting from a block path.
    let from_block = find_key(
        &manager,
        &FindKeyArgs {
            block_path: Some(vec!["block".into()]),
            recursive: Some(false),
            ..base.clone()
        },
    );
    let block_data = ok(&from_block);
    assert_eq!(block_data["entry_id"], "root/block");
    assert_eq!(block_data["block_path"], serde_json::json!(["block"]));
    assert_eq!(block_data["match_count"], 2);
    assert_eq!(block_data["matches"][0]["parent_entry_id"], "root/block");

    // Substring and case-insensitive matching.
    let substring = find_key(
        &manager,
        &FindKeyArgs {
            key: "col".to_string(),
            substring: Some(true),
            ..base.clone()
        },
    );
    let substring_data = ok(&substring);
    assert_eq!(substring_data["substring"], true);
    assert_eq!(substring_data["match_count"], 2);
    assert_eq!(substring_data["matches"][0]["key"], "color");

    let upper = find_key(
        &manager,
        &FindKeyArgs {
            key: "COLOR".to_string(),
            ..base.clone()
        },
    );
    assert_eq!(ok(&upper)["match_count"], 0);
    let insensitive = find_key(
        &manager,
        &FindKeyArgs {
            key: "COLOR".to_string(),
            case_sensitive: Some(false),
            ..base.clone()
        },
    );
    let insensitive_data = ok(&insensitive);
    assert_eq!(insensitive_data["case_sensitive"], false);
    assert_eq!(insensitive_data["match_count"], 2);

    // Truncation.
    let limited = find_key(
        &manager,
        &FindKeyArgs {
            max_results: Some(2),
            ..base.clone()
        },
    );
    let limited_data = ok(&limited);
    assert_eq!(limited_data["match_count"], 4);
    assert_eq!(limited_data["returned"], 2);
    assert_eq!(limited_data["truncated"], true);
    assert_eq!(limited_data["max_results"], 2);

    let exact_cap = find_key(
        &manager,
        &FindKeyArgs {
            max_results: Some(4),
            ..base.clone()
        },
    );
    let exact_data = ok(&exact_cap);
    assert_eq!(exact_data["returned"], 4);
    assert_eq!(exact_data["truncated"], false);

    // Missing key is a successful zero-match response.
    let none = find_key(
        &manager,
        &FindKeyArgs {
            key: "absent_key".to_string(),
            ..base.clone()
        },
    );
    let none_data = ok(&none);
    assert_eq!(none_data["match_count"], 0);
    assert!(none_data["matches"].as_array().unwrap().is_empty());
}

#[test]
fn find_key_matches_quoted_keys_and_validates_arguments() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "search_sample.txt");

    let quoted = find_key(
        &manager,
        &FindKeyArgs {
            document_id: doc.clone(),
            key: "quoted key".to_string(),
            block_path: None,
            recursive: None,
            substring: None,
            case_sensitive: None,
            max_results: None,
        },
    );
    let quoted_data = ok(&quoted);
    assert_eq!(quoted_data["match_count"], 1);
    assert_eq!(quoted_data["matches"][0]["key"], "quoted key");
    assert_eq!(quoted_data["matches"][0]["key_raw"], "\"quoted key\"");
    assert_eq!(quoted_data["matches"][0]["entry_id"], "root/quoted%20key");

    let empty_key = find_key(
        &manager,
        &FindKeyArgs {
            document_id: doc.clone(),
            key: String::new(),
            block_path: None,
            recursive: None,
            substring: None,
            case_sensitive: None,
            max_results: None,
        },
    );
    fail(&empty_key, "INVALID_PARAMS");

    let missing_block = find_key(
        &manager,
        &FindKeyArgs {
            document_id: doc.clone(),
            key: "x".to_string(),
            block_path: Some(vec!["nope".into()]),
            recursive: None,
            substring: None,
            case_sensitive: None,
            max_results: None,
        },
    );
    let details = fail(&missing_block, "PATH_NOT_FOUND");
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);

    let scalar_block = find_key(
        &manager,
        &FindKeyArgs {
            document_id: doc.clone(),
            key: "x".to_string(),
            block_path: Some(vec!["description".into()]),
            recursive: None,
            substring: None,
            case_sensitive: None,
            max_results: None,
        },
    );
    fail(&scalar_block, "BLOCK_NOT_FOUND");

    let missing_doc = find_key(
        &manager,
        &FindKeyArgs {
            document_id: "doc-404".to_string(),
            key: "x".to_string(),
            block_path: None,
            recursive: None,
            substring: None,
            case_sensitive: None,
            max_results: None,
        },
    );
    fail(&missing_doc, "DOCUMENT_NOT_FOUND");
}

// ----------------------------------------------------------------------
// get_source_range
// ----------------------------------------------------------------------

#[test]
fn get_source_range_targets_entries_blocks_and_respects_include_text() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");
    let whole = std::fs::read(fixture("events/example_event.txt")).unwrap();

    let entry = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: Some("root/example.0001/trigger/age".into()),
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let entry_data = ok(&entry);
    assert_eq!(entry_data["entry_id"], "root/example.0001/trigger/age");
    assert!(entry_data.get("block_path").is_none());
    assert_eq!(entry_data["text"], "age >= 16");
    assert_eq!(entry_data["text_truncated"], false);
    assert_eq!(entry_data["source_length"], whole.len());
    let start = entry_data["range"]["start"].as_u64().unwrap() as usize;
    let end = entry_data["range"]["end"].as_u64().unwrap() as usize;
    assert_eq!(&whole[start..end], b"age >= 16");
    assert_eq!(entry_data["range"]["start_line"], 10);
    assert_eq!(entry_data["range"]["end_line"], 10);

    let no_text = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: Some("root/example.0001/trigger/age".into()),
            block_path: None,
            include_text: Some(false),
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let no_text_data = ok(&no_text);
    assert_eq!(no_text_data["source_length"], whole.len());
    assert!(no_text_data.get("text").is_none());
    assert!(no_text_data.get("text_truncated").is_none());

    // Block-path targeting, including the root when block_path is empty.
    let block = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: None,
            block_path: Some(vec!["example.0001".into(), "trigger".into()]),
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let block_data = ok(&block);
    assert_eq!(block_data["entry_id"], "root/example.0001/trigger");
    assert_eq!(
        block_data["block_path"],
        serde_json::json!(["example.0001", "trigger"])
    );
    let block_text = block_data["text"].as_str().unwrap();
    assert!(block_text.starts_with('{'));
    assert!(block_text.trim_end().ends_with('}'));
    assert!(block_text.contains("is_ruler = yes"));
    let block_start = block_data["range"]["start"].as_u64().unwrap() as usize;
    let block_end = block_data["range"]["end"].as_u64().unwrap() as usize;
    assert_eq!(&whole[block_start..block_end], block_text.as_bytes());

    let root = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let root_data = ok(&root);
    assert_eq!(root_data["entry_id"], "root");
    assert_eq!(root_data["block_path"], serde_json::json!([]));
    assert_eq!(
        root_data["text"].as_str().unwrap().as_bytes(),
        whole.as_slice()
    );

    // Mutually exclusive target arguments.
    let both = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: Some("root/namespace".into()),
            block_path: Some(vec![]),
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    fail(&both, "INVALID_PARAMS");

    let missing_entry = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: Some("root/missing".into()),
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    let details = fail(&missing_entry, "ENTRY_NOT_FOUND");
    assert_eq!(details["document_id"], doc);
    assert_eq!(details["version"], 1);

    let missing_block = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: doc.clone(),
            entry_id: None,
            block_path: Some(vec!["example.0001".into(), "missing".into()]),
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    fail(&missing_block, "PATH_NOT_FOUND");

    let missing_doc = get_source_range(
        &manager,
        &GetSourceRangeArgs {
            document_id: "doc-missing".into(),
            entry_id: None,
            block_path: None,
            include_text: None,
            start: None,
            end: None,
            selector: None,
            version: None,
        },
    );
    fail(&missing_doc, "DOCUMENT_NOT_FOUND");
}

// ----------------------------------------------------------------------
// get_file_outline
// ----------------------------------------------------------------------

#[test]
fn get_file_outline_depth_and_entry_budget() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");

    // Default depth 2 expands two levels below the top-level entries.
    let outline = get_file_outline(
        &manager,
        &GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: None,
            max_entries: None,
        },
    );
    let data = ok(&outline);
    assert_eq!(data["max_depth"], 2);
    assert_eq!(data["max_entries"], 5000);
    assert_eq!(data["entries_returned"], 15);
    assert_eq!(data["truncated"], false);
    let entries = data["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["key"], "namespace");
    assert_eq!(entries[0]["children_truncated"], false);
    assert_eq!(entries[1]["key"], "example.0001");
    assert_eq!(entries[1]["children"].as_array().unwrap().len(), 4);
    assert_eq!(entries[1]["children_truncated"], false);
    let option = &entries[1]["children"][3];
    assert_eq!(option["key"], "option");
    assert_eq!(option["children"].as_array().unwrap().len(), 4);
    assert_eq!(option["children"][3]["key"], "ai_chance");
    assert!(
        option["children"][3]["children"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(option["children"][3]["children_truncated"], true);

    // max_depth=0 lists only top-level entries.
    let flat = get_file_outline(
        &manager,
        &GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: Some(0),
            max_entries: None,
        },
    );
    let flat_data = ok(&flat);
    assert_eq!(flat_data["max_depth"], 0);
    assert_eq!(flat_data["entries_returned"], 2);
    let flat_entries = flat_data["entries"].as_array().unwrap();
    assert!(flat_entries[0]["children"].as_array().unwrap().is_empty());
    assert!(flat_entries[1]["children"].as_array().unwrap().is_empty());
    assert_eq!(flat_entries[1]["children_truncated"], true);

    // max_entries budget stops traversal and marks truncation.
    let budget = get_file_outline(
        &manager,
        &GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: None,
            max_entries: Some(3),
        },
    );
    let budget_data = ok(&budget);
    assert_eq!(budget_data["max_entries"], 3);
    assert_eq!(budget_data["entries_returned"], 3);
    assert_eq!(budget_data["truncated"], true);
    assert_eq!(budget_data["items_visited"], 4);
    let budget_entries = budget_data["entries"].as_array().unwrap();
    assert_eq!(budget_entries.len(), 2);
    assert_eq!(budget_entries[1]["children"].as_array().unwrap().len(), 1);
    assert_eq!(budget_entries[1]["children_truncated"], true);

    // Depth is clamped to the documented maximum.
    let clamped = get_file_outline(
        &manager,
        &GetFileOutlineArgs {
            document_id: doc.clone(),
            max_depth: Some(999),
            max_entries: None,
        },
    );
    assert_eq!(ok(&clamped)["max_depth"], 16);

    let missing_doc = get_file_outline(
        &manager,
        &GetFileOutlineArgs {
            document_id: "doc-999".into(),
            max_depth: None,
            max_entries: None,
        },
    );
    fail(&missing_doc, "DOCUMENT_NOT_FOUND");
}

// ----------------------------------------------------------------------
// compare_entries
// ----------------------------------------------------------------------

fn compare_args(doc: &str, a: &str, b: &str) -> CompareEntriesArgs {
    CompareEntriesArgs {
        document_id: doc.to_string(),
        entry_a: a.to_string(),
        entry_b: b.to_string(),
        document_id_b: None,
        max_differences: None,
        include_diff: None,
        diff_context: None,
    }
}

#[test]
fn compare_entries_detects_structural_and_source_equality() {
    let manager = fixtures_manager();
    let (doc, _) = open(&manager, "events/example_event.txt");

    // Same entry compared with itself.
    let same = compare_entries(
        &manager,
        &compare_args(&doc, "root/example.0001", "root/example.0001"),
    );
    let data = ok(&same);
    assert_eq!(data["equal"], true);
    assert_eq!(data["source_equal"], true);
    assert_eq!(data["location_a"]["document_id"], doc);
    assert_eq!(data["location_a"]["version"], 1);
    assert_eq!(data["location_b"]["document_id"], doc);
    assert_eq!(data["entry_a"]["key"], "example.0001");
    assert_eq!(data["entry_b"]["key"], "example.0001");
    assert_eq!(data["differences"].as_array().unwrap().len(), 0);
    assert_eq!(data["differences_truncated"], false);
    assert_eq!(data["top_level"]["unchanged"], 4);
    assert!(data["top_level"]["only_a"].as_array().unwrap().is_empty());
    assert!(data["top_level"]["changed"].as_array().unwrap().is_empty());
    assert_eq!(data["diff"]["additions"], 0);
    assert_eq!(data["diff"]["deletions"], 0);
    assert_eq!(data["diff"]["changed"], 0);

    // Two different scalar fields.
    let diff = compare_entries(
        &manager,
        &compare_args(
            &doc,
            "root/example.0001/trigger/age",
            "root/example.0001/immediate/add_gold",
        ),
    );
    let diff_data = ok(&diff);
    assert_eq!(diff_data["equal"], false);
    assert_eq!(diff_data["source_equal"], false);
    let differences = diff_data["differences"].as_array().unwrap();
    // key, operator (`>=` vs `=`) and scalar value differ.
    assert_eq!(differences.len(), 3);
    let key_diff = differences
        .iter()
        .find(|d| d["path"] == "key")
        .expect("key difference expected");
    assert_eq!(key_diff["kind"], "changed");
    assert!(key_diff["a"].as_str().unwrap().contains("\"age\""));
    assert!(key_diff["b"].as_str().unwrap().contains("\"add_gold\""));
    let operator_diff = differences
        .iter()
        .find(|d| d["path"] == "operator")
        .expect("operator difference expected");
    assert!(operator_diff["a"].as_str().unwrap().contains(">="));
    assert!(operator_diff["b"].as_str().unwrap().contains("\"=\""));
    let value_diff = differences
        .iter()
        .find(|d| d["path"] == "value.value")
        .expect("value difference expected");
    assert_eq!(value_diff["kind"], "changed");
    assert!(value_diff["a"].as_str().unwrap().contains("\"16\""));
    assert!(value_diff["b"].as_str().unwrap().contains("\"25\""));
    assert!(
        diff_data["diff"]["unified"]
            .as_str()
            .unwrap()
            .contains("age >= 16")
    );
    assert!(
        diff_data["diff"]["unified"]
            .as_str()
            .unwrap()
            .contains("add_gold = 25")
    );

    // Cross-entry within one document: option vs if block has different fields.
    let structural = compare_entries(
        &manager,
        &compare_args(
            &doc,
            "root/example.0001/immediate/if",
            "root/example.0001/option",
        ),
    );
    let structural_data = ok(&structural);
    assert_eq!(structural_data["equal"], false);
    assert_eq!(structural_data["source_equal"], false);
    let top = &structural_data["top_level"];
    assert!(
        top["only_a"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("limit[0]"))
    );
    assert!(
        top["only_a"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("add_prestige[0]"))
    );
    assert!(
        top["only_b"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("name[0]"))
    );
    assert_eq!(top["unchanged"], 0);
    assert!(structural_data["differences_truncated"] == false);

    // include_diff=false omits the diff object, max_differences truncates.
    let no_diff = compare_entries(
        &manager,
        &CompareEntriesArgs {
            include_diff: Some(false),
            max_differences: Some(1),
            ..compare_args(
                &doc,
                "root/example.0001/immediate/if",
                "root/example.0001/option",
            )
        },
    );
    let no_diff_data = ok(&no_diff);
    assert!(no_diff_data.get("diff").is_none());
    assert_eq!(no_diff_data["differences"].as_array().unwrap().len(), 1);
    assert_eq!(no_diff_data["differences_truncated"], true);
}

#[test]
fn compare_entries_ignores_formatting_and_supports_cross_document_compare() {
    let temp = TempDir::new("compare");
    let first_path = temp.write(
        "first.txt",
        "entry = {\n\tdesc = \"hello\"\n\tadd_gold = 5\n}\nother = { x = 1 }\n",
    );
    let second_path = temp.write(
        "second.txt",
        "# A comment that does not affect structure\nentry = {\n\tdesc = \"hello\"\n\t# inner comment\n\tadd_gold = 5\n}\nother = { x = 2 huge = yes }\n",
    );
    let manager = manager_for(temp.path(), true);
    let doc_a = open_ok(&manager, &first_path);
    let doc_b = open_ok(&manager, &second_path);

    // Same structural content, different formatting/comments within one document.
    let reformatted = temp.write(
        "reformat.txt",
        "a = { target = { x = 1 y = yes } }\nb = { target = {\n\t# comment\n\tx = 1\n\ty = yes\n} }\n",
    );
    let reformat_doc = open_ok(&manager, &reformatted);
    let response = compare_entries(
        &manager,
        &compare_args(&reformat_doc, "root/a/target", "root/b/target"),
    );
    let data = ok(&response);
    assert_eq!(data["equal"], true);
    assert_eq!(data["source_equal"], false);
    assert_eq!(data["differences"].as_array().unwrap().len(), 0);
    assert_eq!(data["top_level"]["unchanged"], 2);
    assert!(data["diff"]["additions"].as_u64().unwrap() > 0);
    assert!(
        data["diff"]["unified"]
            .as_str()
            .unwrap()
            .contains("# comment")
    );
    assert_eq!(data["entry_a"]["entry_id"], "root/a/target");
    assert_eq!(data["entry_b"]["entry_id"], "root/b/target");

    // Cross-document compare of structurally equal entries.
    let cross = compare_entries(
        &manager,
        &CompareEntriesArgs {
            document_id: doc_a.clone(),
            entry_a: "root/entry".into(),
            entry_b: "root/entry".into(),
            document_id_b: Some(doc_b.clone()),
            max_differences: None,
            include_diff: None,
            diff_context: None,
        },
    );
    let cross_data = ok(&cross);
    assert_eq!(cross_data["equal"], true);
    assert_eq!(cross_data["source_equal"], false);
    assert_eq!(cross_data["location_a"]["document_id"], doc_a);
    assert_eq!(cross_data["location_a"]["version"], 1);
    assert_eq!(cross_data["location_b"]["document_id"], doc_b);
    assert_eq!(cross_data["location_b"]["version"], 1);
    assert!(
        cross_data["location_a"]["path"]
            .as_str()
            .unwrap()
            .ends_with("first.txt")
    );
    assert!(
        cross_data["location_b"]["path"]
            .as_str()
            .unwrap()
            .ends_with("second.txt")
    );
    assert!(
        cross_data["diff"]["unified"]
            .as_str()
            .unwrap()
            .contains("desc = \"hello\"")
    );

    // Cross-document structural difference lists only_a/only_b/changed.
    let differing = compare_entries(
        &manager,
        &CompareEntriesArgs {
            document_id: doc_a.clone(),
            entry_a: "root/other".into(),
            entry_b: "root/other".into(),
            document_id_b: Some(doc_b.clone()),
            max_differences: None,
            include_diff: None,
            diff_context: None,
        },
    );
    let differing_data = ok(&differing);
    assert_eq!(differing_data["equal"], false);
    assert_eq!(
        differing_data["top_level"]["changed"],
        serde_json::json!(["x[0]"])
    );
    assert_eq!(
        differing_data["top_level"]["only_b"],
        serde_json::json!(["huge[0]"])
    );

    // Errors: invalid args, missing entry in second document carries doc B meta.
    let empty = compare_entries(&manager, &compare_args(&doc_a, "", "root/entry"));
    fail(&empty, "INVALID_PARAMS");

    let missing_entry = compare_entries(
        &manager,
        &CompareEntriesArgs {
            document_id: doc_a.clone(),
            entry_a: "root/entry".into(),
            entry_b: "root/entry/desc/missing".into(),
            document_id_b: Some(doc_a.clone()),
            max_differences: None,
            include_diff: None,
            diff_context: None,
        },
    );
    // `desc` is a scalar, so descending through it fails with BLOCK_NOT_FOUND.
    fail(&missing_entry, "BLOCK_NOT_FOUND");

    let cross_missing = compare_entries(
        &manager,
        &CompareEntriesArgs {
            document_id: doc_a.clone(),
            entry_a: "root/entry".into(),
            entry_b: "root/does_not_exist".into(),
            document_id_b: Some(doc_b.clone()),
            max_differences: None,
            include_diff: None,
            diff_context: None,
        },
    );
    let cross_details = fail(&cross_missing, "ENTRY_NOT_FOUND");
    assert_eq!(cross_details["document_id"], doc_b);
    assert_eq!(cross_missing.document_id.as_deref(), Some(doc_b.as_str()));

    let missing_doc_b = compare_entries(
        &manager,
        &CompareEntriesArgs {
            document_id: doc_a.clone(),
            entry_a: "root/entry".into(),
            entry_b: "root/entry".into(),
            document_id_b: Some("doc-404".into()),
            max_differences: None,
            include_diff: None,
            diff_context: None,
        },
    );
    fail(&missing_doc_b, "DOCUMENT_NOT_FOUND");
}
