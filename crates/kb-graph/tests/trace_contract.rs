//! `kb_graph::trace` over contracts (#136): a changed contract file lists the code that names it,
//! and a changed symbol lists the contracts it names. Every text here is made up.

// Test code: see tests/build.rs for why the lints are relaxed here.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::CodeRevision;
use kb_graph::{
    Build, Change, ChangedContract, ChangedSymbol, Config, Hop, ParseCache, Side, SourceFile,
    Trace, TraceConfig, TraceInput, Tree, build, changes_between, trace,
};

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

type Files<'a> = &'a [(&'a str, &'a str)];

fn tree(revision: &str, files: Files) -> Tree {
    Tree {
        revision: CodeRevision::parse(revision).unwrap(),
        unread: Vec::new(),
        files: files
            .iter()
            .map(|(path, text)| SourceFile {
                path: (*path).to_owned(),
                bytes: text.as_bytes().to_vec(),
            })
            .collect(),
    }
}

fn built(tree: &Tree) -> Build {
    build(tree, &Config::default(), &mut ParseCache::default())
}

fn run_with(base: Files, head: Files, config: &TraceConfig) -> Trace {
    let (base, head) = (tree(BASE, base), tree(HEAD, head));
    let changes = changes_between(&base, &head);
    let input = TraceInput {
        base: &built(&base),
        head: &built(&head),
        changes: &changes,
        gaps: Vec::new(),
    };
    trace(&input, config)
}

fn run(base: Files, head: Files) -> Trace {
    run_with(base, head, &TraceConfig::default())
}

fn symbol<'a>(trace: &'a Trace, id: &str) -> &'a ChangedSymbol {
    trace
        .changed_symbols
        .iter()
        .find(|s| s.symbol == id)
        .unwrap_or_else(|| panic!("{id} is not a changed symbol"))
}

fn contract<'a>(trace: &'a Trace, path: &str) -> &'a ChangedContract {
    trace
        .changed_contracts
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| {
            panic!(
                "{path} is not a changed contract: {:?}",
                trace.changed_contracts
            )
        })
}

/// `depth consumer path:line`
fn hops(list: &[Hop]) -> Vec<String> {
    list.iter()
        .map(|h| format!("{} {} {}:{}", h.depth, h.consumer.id, h.path, h.line_start))
        .collect()
}

const SCHEMA: &str =
    "{\n  \"$id\": \"https://example.invalid/order\",\n  \"type\": \"object\"\n}\n";
const SCHEMA_CHANGED: &str =
    "{\n  \"$id\": \"https://example.invalid/order\",\n  \"type\": \"array\"\n}\n";
const USER: &str = "pub fn load() {\n    read(\"schemas/order.schema.json\");\n}\npub fn other() {\n    read(\"schemas/none.schema.json\");\n}\n";
const USER_CHANGED: &str = "pub fn load() {\n    let x = 1;\n    read(\"schemas/order.schema.json\");\n}\npub fn other() {\n    read(\"schemas/none.schema.json\");\n}\n";
const PARENT: &str =
    "{\n  \"properties\": {\n    \"o\": {\"$ref\": \"order.schema.json\"}\n  }\n}\n";

fn files<'a>(schema: &'a str, user: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("schemas/order.schema.json", schema),
        ("schemas/parent.schema.json", PARENT),
        ("src/lib.rs", user),
    ]
}

#[test]
fn a_changed_contract_lists_the_symbols_and_contracts_that_name_it() {
    let got = run(&files(SCHEMA, USER), &files(SCHEMA_CHANGED, USER));
    let order = contract(&got, "schemas/order.schema.json");
    assert_eq!(
        (order.change, order.traced_in),
        (Change::Modified, Side::Head)
    );
    assert_eq!(order.revision, HEAD);
    assert_eq!(
        hops(&order.consumers),
        [
            "1 schemas/parent.schema.json schemas/parent.schema.json:3",
            "1 src/lib.rs::load src/lib.rs:2",
        ]
    );
    let parent = &order.consumers[0];
    assert_eq!(parent.consumer.kind, "file");
    assert_eq!(parent.resolution, "inferred");
    assert_eq!(parent.method.as_deref(), Some("json/schema:contract_ref"));
    let load = &order.consumers[1];
    assert_eq!(load.relation, "references");
    assert_eq!(load.consumes.kind, "file");
    assert_eq!(load.consumes.id, "schemas/order.schema.json");
    assert_eq!(load.resolution, "inferred");
    assert_eq!(load.revision, HEAD);
    assert_eq!(
        load.method.as_deref(),
        Some("tree-sitter/rust@0.24.2:contract_literal")
    );
    assert!(!load.touched_by_diff);
    assert!(order.tests.is_empty() && !order.truncated);
    // The Rust file did not change, so nothing is a changed symbol.
    assert!(got.changed_symbols.is_empty());
    assert!(got.unanalyzed.is_empty(), "{:?}", got.unanalyzed);
}

#[test]
fn any_changed_line_of_a_contract_counts_and_an_unchanged_file_does_not() {
    let same = run(&files(SCHEMA, USER), &files(SCHEMA, USER));
    assert!(same.changed_contracts.is_empty());
    // A changed `$id` line, which is in no definition of anything.
    let renamed = SCHEMA.replace("order", "orders");
    let got = run(&files(SCHEMA, USER), &files(&renamed, USER));
    assert_eq!(
        contract(&got, "schemas/order.schema.json").consumers.len(),
        2
    );
}

#[test]
fn a_plain_json_file_that_changes_is_not_traced_and_is_no_gap() {
    let got = run(
        &[("data.json", "{\"a\": 1}\n"), ("src/lib.rs", USER)],
        &[("data.json", "{\"a\": 2}\n"), ("src/lib.rs", USER)],
    );
    assert!(got.changed_contracts.is_empty());
    assert!(got.unanalyzed.is_empty(), "{:?}", got.unanalyzed);
}

#[test]
fn a_changed_symbol_lists_the_contracts_it_names() {
    let got = run(&files(SCHEMA, USER), &files(SCHEMA, USER_CHANGED));
    let load = symbol(&got, "src/lib.rs::load");
    assert_eq!(hops(&load.contracts), ["1 src/lib.rs::load src/lib.rs:3"]);
    let hop = &load.contracts[0];
    assert_eq!(hop.relation, "references");
    assert_eq!(hop.consumes.id, "schemas/order.schema.json");
    assert_eq!(hop.resolution, "inferred");
    assert_eq!(hop.revision, HEAD);
    // The contract did not change, and the contract is not a consumer of the symbol.
    assert!(got.changed_contracts.is_empty());
    assert!(load.consumers.is_empty());
    // A symbol that names no contract in the tree lists none.
    let alone = run(&[("src/lib.rs", USER)], &[("src/lib.rs", USER_CHANGED)]);
    assert!(symbol(&alone, "src/lib.rs::load").contracts.is_empty());
}

#[test]
fn a_symbol_that_stops_naming_a_contract_still_lists_it() {
    let dropped = "pub fn load() {\n    let x = 1;\n}\npub fn other() {\n    read(\"schemas/none.schema.json\");\n}\n";
    let got = run(&files(SCHEMA, USER), &files(SCHEMA, dropped));
    let load = symbol(&got, "src/lib.rs::load");
    assert_eq!(load.contracts.len(), 1);
    assert_eq!(load.contracts[0].consumes.id, "schemas/order.schema.json");
    assert_eq!(load.contracts[0].revision, BASE);
}

#[test]
fn a_symbol_and_its_contract_changed_together_list_each_other() {
    // The call line itself changes, so the reader can tell an edited consumer from the rest.
    let edited = USER.replace(
        "read(\"schemas/order.schema.json\")",
        "read(\"schemas/order.schema.json\", 2)",
    );
    let got = run(&files(SCHEMA, USER), &files(SCHEMA_CHANGED, &edited));
    let order = contract(&got, "schemas/order.schema.json");
    assert!(
        order
            .consumers
            .iter()
            .any(|h| h.consumer.id == "src/lib.rs::load" && h.touched_by_diff)
    );
    assert_eq!(symbol(&got, "src/lib.rs::load").contracts.len(), 1);
}

#[test]
fn test_code_that_names_a_contract_goes_to_tests() {
    let user = "#[test]\nfn check() {\n    read(\"schemas/order.schema.json\");\n}\n";
    let got = run(&files(SCHEMA, user), &files(SCHEMA_CHANGED, user));
    let order = contract(&got, "schemas/order.schema.json");
    assert_eq!(hops(&order.tests), ["1 src/lib.rs::check src/lib.rs:3"]);
    assert_eq!(order.consumers.len(), 1, "only the parent contract");
}

#[test]
fn a_removed_contract_is_traced_in_base_and_an_added_one_in_head() {
    let both = files(SCHEMA, USER);
    let without = [("schemas/parent.schema.json", PARENT), ("src/lib.rs", USER)];
    let removed = run(&both, &without);
    let order = contract(&removed, "schemas/order.schema.json");
    assert_eq!(
        (order.change, order.traced_in),
        (Change::Removed, Side::Base)
    );
    assert_eq!(order.revision, BASE);
    assert_eq!(order.consumers.len(), 2);
    let added = run(&without, &both);
    let order = contract(&added, "schemas/order.schema.json");
    assert_eq!((order.change, order.traced_in), (Change::Added, Side::Head));
    assert_eq!(order.revision, HEAD);
    assert_eq!(order.consumers.len(), 2);
}

#[test]
fn a_contract_that_no_longer_parses_is_a_gap_and_not_traced() {
    let got = run(&files(SCHEMA, USER), &files("{\"$id\": ", USER));
    assert!(got.changed_contracts.is_empty());
    assert_eq!(got.unanalyzed.len(), 1);
    assert_eq!(got.unanalyzed[0].path, "schemas/order.schema.json");
    assert_eq!(got.unanalyzed[0].side, Some(Side::Head));
}

#[test]
fn no_contract_hops_at_depth_zero() {
    let config = TraceConfig {
        max_depth: 0,
        max_hops: 1000,
    };
    let got = run_with(
        &files(SCHEMA, USER),
        &files(SCHEMA_CHANGED, USER_CHANGED),
        &config,
    );
    assert!(
        contract(&got, "schemas/order.schema.json")
            .consumers
            .is_empty()
    );
    assert!(symbol(&got, "src/lib.rs::load").contracts.is_empty());
}

#[test]
fn contract_hops_count_against_the_hop_budget() {
    let users: String = (0..5)
        .map(|i| format!("pub fn u{i}() {{\n    read(\"schemas/order.schema.json\");\n}}\n"))
        .collect();
    let config = TraceConfig {
        max_depth: 3,
        max_hops: 2,
    };
    let got = run_with(
        &files(SCHEMA, &users),
        &files(SCHEMA_CHANGED, &users),
        &config,
    );
    let order = contract(&got, "schemas/order.schema.json");
    assert_eq!(order.consumers.len(), 2);
    assert!(order.truncated);
}

#[test]
fn contract_hops_take_what_the_resolved_walks_left_and_are_sorted() {
    let lib = "mod a;\nmod c;\n";
    let a = "pub fn a() {\n    let x = 1;\n}\n";
    let a_changed = "pub fn a() {\n    let x = 2;\n}\n";
    let c = "pub fn c() {\n    crate::a::a();\n    read(\"schemas/order.schema.json\");\n}\n";
    let set = |a: &'static str, schema: &'static str| {
        vec![
            ("src/lib.rs", lib),
            ("src/a.rs", a),
            ("src/c.rs", c),
            ("schemas/order.schema.json", schema),
        ]
    };
    let config = TraceConfig {
        max_depth: 3,
        max_hops: 2,
    };
    let got = run_with(&set(a, SCHEMA), &set(a_changed, SCHEMA_CHANGED), &config);
    // Two hops in all: the caller of `a` takes one, the contract's consumer the other.
    let a = symbol(&got, "src/a.rs::a");
    assert_eq!(hops(&a.consumers), ["1 src/c.rs::c src/c.rs:2"]);
    assert!(!a.truncated);
    let order = contract(&got, "schemas/order.schema.json");
    assert_eq!(hops(&order.consumers), ["1 src/c.rs::c src/c.rs:3"]);
    assert!(!order.truncated);
}

#[test]
fn the_same_input_gives_the_same_document() {
    let users: String = (0..5)
        .rev()
        .map(|i| format!("pub fn u{i}() {{\n    read(\"schemas/order.schema.json\");\n}}\n"))
        .collect();
    let once = run(&files(SCHEMA, &users), &files(SCHEMA_CHANGED, &users));
    let again = run(&files(SCHEMA, &users), &files(SCHEMA_CHANGED, &users));
    assert_eq!(once, again);
    let order = contract(&once, "schemas/order.schema.json");
    let mut sorted = order.consumers.clone();
    sorted.sort();
    assert_eq!(order.consumers, sorted);
}

#[test]
fn a_file_level_literal_is_a_file_consumer() {
    let user = "const NAME: &str = \"schemas/order.schema.json\";\n";
    let got = run(&files(SCHEMA, user), &files(SCHEMA_CHANGED, user));
    let order = contract(&got, "schemas/order.schema.json");
    assert!(
        order
            .consumers
            .iter()
            .any(|h| h.consumer.kind == "file" && h.consumer.id == "src/lib.rs")
    );
}

const CONST_USER: &str = "const A: &str = include_str!(\"../schemas/order.schema.json\");\nstatic B: &str = \"schemas/order.schema.json\";\nstruct S;\nimpl S {\n    const C: &str = include_str!(\"../schemas/order.schema.json\");\n}\nfn other() {}\n";

fn const_files(user: &str) -> [(&str, &str); 2] {
    [("schemas/order.schema.json", SCHEMA), ("src/lib.rs", user)]
}

#[test]
fn a_changed_module_level_or_associated_constant_lists_its_contract() {
    let changed = CONST_USER
        .replace(
            "const A: &str = include_str!(\"../schemas/order.schema.json\");",
            "const A: &str = include_str!(\"../schemas/order.schema.json\"); // v2",
        )
        .replace(
            "    const C: &str = include_str!(\"../schemas/order.schema.json\");",
            "    const C: &str = include_str!(\"../schemas/order.schema.json\"); // v2",
        );
    let got = run(&const_files(CONST_USER), &const_files(&changed));
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .unwrap();
    assert_eq!(
        hops(&file.contracts),
        ["1 src/lib.rs src/lib.rs:1", "1 src/lib.rs src/lib.rs:5"]
    );
    let hop = &file.contracts[0];
    assert_eq!(hop.consumes.id, "schemas/order.schema.json");
    assert_eq!(hop.relation, "references");
    assert_eq!(hop.resolution, "inferred");
    assert!(hop.touched_by_diff);
}

#[test]
fn a_constant_on_an_unchanged_line_is_not_listed_and_depth_zero_lists_none() {
    let changed = CONST_USER.replace("fn other() {}", "fn other() { let x = 1; }");
    let got = run(&const_files(CONST_USER), &const_files(&changed));
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .unwrap();
    assert!(file.contracts.is_empty());
    let edited = CONST_USER.replace(
        "static B: &str = \"schemas/order.schema.json\";",
        "static B: &str = \"schemas/order.schema.json\"; // v2",
    );
    let config = TraceConfig {
        max_depth: 0,
        max_hops: 1000,
    };
    let got = run_with(&const_files(CONST_USER), &const_files(&edited), &config);
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .unwrap();
    assert!(file.contracts.is_empty());
    let got = run(&const_files(CONST_USER), &const_files(&edited));
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .unwrap();
    assert_eq!(hops(&file.contracts), ["1 src/lib.rs src/lib.rs:2"]);
}

#[test]
fn a_changed_contract_file_is_not_also_a_changed_rust_file() {
    let got = run(&files(SCHEMA, USER), &files(SCHEMA_CHANGED, USER));
    assert!(got.changed_files.is_empty(), "{:?}", got.changed_files);
}

#[test]
fn a_changed_invalid_plain_json_file_is_no_gap() {
    let got = run(
        &[("tsconfig.json", "{\n  // a\n}\n"), ("src/lib.rs", USER)],
        &[("tsconfig.json", "{\n  // b\n}\n"), ("src/lib.rs", USER)],
    );
    assert!(got.unanalyzed.is_empty(), "{:?}", got.unanalyzed);
}

#[test]
fn a_consumer_that_named_the_old_id_is_still_listed_when_the_id_changes() {
    let user = "pub fn load() {\n    read(\"https://example.invalid/order\");\n}\n";
    let renamed = SCHEMA.replace("/order", "/orders");
    let got = run(&files(SCHEMA, user), &files(&renamed, user));
    let order = contract(&got, "schemas/order.schema.json");
    let load: Vec<_> = order
        .consumers
        .iter()
        .filter(|h| h.consumer.id == "src/lib.rs::load")
        .collect();
    assert_eq!(load.len(), 1, "{:?}", order.consumers);
    // It no longer reaches the contract at head: the edge is the one base had.
    assert_eq!(load[0].revision, BASE);
    assert_eq!(load[0].consumes.id, "schemas/order.schema.json");
    // A consumer that still names it is listed once, at head.
    let path_user = "pub fn load() {\n    read(\"schemas/order.schema.json\");\n}\n";
    let got = run(&files(SCHEMA, path_user), &files(&renamed, path_user));
    let order = contract(&got, "schemas/order.schema.json");
    let load: Vec<_> = order
        .consumers
        .iter()
        .filter(|h| h.consumer.id == "src/lib.rs::load")
        .collect();
    assert_eq!(load.len(), 1);
    assert_eq!(load[0].revision, HEAD);
}

const WEB: &str = "import order from '../schemas/order.schema.json';\nexport function load() {\n  return validate(order);\n}\nexport function check() {\n  return require('../schemas/order.schema.json');\n}\n";

#[test]
fn a_script_that_names_a_contract_is_a_consumer_of_it_and_lists_it() {
    let schema_files = |schema| [("schemas/order.schema.json", schema), ("web/a.ts", WEB)];
    let got = run(&schema_files(SCHEMA), &schema_files(SCHEMA_CHANGED));
    let order = contract(&got, "schemas/order.schema.json");
    assert_eq!(
        hops(&order.consumers),
        ["1 web/a.ts web/a.ts:1", "1 web/a.ts::check web/a.ts:6"]
    );
    assert_eq!(
        order.consumers[1].method.as_deref(),
        Some("tree-sitter/typescript@0.23.2:contract_literal")
    );
    // A changed symbol of the script lists the contract it names.
    let changed = WEB.replace("validate(order)", "validate(order, 1)");
    let got = run(
        &[("schemas/order.schema.json", SCHEMA), ("web/a.ts", WEB)],
        &[
            ("schemas/order.schema.json", SCHEMA),
            ("web/a.ts", &changed),
        ],
    );
    assert_eq!(got.changed_symbols.len(), 1);
    let load = symbol(&got, "web/a.ts::load");
    assert!(load.contracts.is_empty(), "{:?}", load.contracts);
    let changed = WEB.replace("return require", "return 1 + require");
    let got = run(
        &[("schemas/order.schema.json", SCHEMA), ("web/a.ts", WEB)],
        &[
            ("schemas/order.schema.json", SCHEMA),
            ("web/a.ts", &changed),
        ],
    );
    let check = symbol(&got, "web/a.ts::check");
    assert_eq!(hops(&check.contracts), ["1 web/a.ts::check web/a.ts:6"]);
    assert_eq!(check.contracts[0].consumes.id, "schemas/order.schema.json");
}
