//! Behaviour of `kb_graph::trace` on synthetic trees. Every source text here is made up.

// Test code: see tests/build.rs for why the lints are relaxed here.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::CodeRevision;
use kb_graph::{
    Build, Change, Config, ParseCache, Side, SourceFile, Trace, TraceConfig, TraceInput, Tree,
    build, changes_between, trace,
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

fn symbol<'a>(trace: &'a Trace, id: &str) -> &'a kb_graph::ChangedSymbol {
    trace
        .changed_symbols
        .iter()
        .find(|s| s.symbol == id)
        .unwrap_or_else(|| panic!("{id} is not a changed symbol: {:?}", names(trace)))
}

fn names(trace: &Trace) -> Vec<&str> {
    trace
        .changed_symbols
        .iter()
        .map(|s| s.symbol.as_str())
        .collect()
}

/// `depth consumer path:line`
fn hops(list: &[kb_graph::Hop]) -> Vec<String> {
    list.iter()
        .map(|h| format!("{} {} {}:{}", h.depth, h.consumer.id, h.path, h.line_start))
        .collect()
}

const LIB: &str = "mod a;\nmod b;\nmod c;\n";
const A: &str = "pub fn leaf() {\n    let x = 1;\n}\n";
const A_CHANGED: &str = "pub fn leaf() {\n    let x = 2;\n}\n";
const B: &str = "pub fn mid() {\n    crate::a::leaf();\n}\n";
const C: &str = "pub fn top() {\n    crate::b::mid();\n}\n";

fn chain(a: &str) -> [(&str, &str); 4] {
    [
        ("src/lib.rs", LIB),
        ("src/a.rs", a),
        ("src/b.rs", B),
        ("src/c.rs", C),
    ]
}

#[test]
fn a_changed_function_is_traced_to_an_unmodified_caller_two_hops_away() {
    let got = run(&chain(A), &chain(A_CHANGED));
    assert_eq!(names(&got), ["src/a.rs::leaf"]);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert_eq!(leaf.change, Change::Modified);
    assert_eq!(leaf.traced_in, Side::Head);
    assert_eq!(
        hops(&leaf.consumers),
        ["1 src/b.rs::mid src/b.rs:2", "2 src/c.rs::top src/c.rs:2"]
    );
    let second = &leaf.consumers[1];
    assert_eq!(second.consumes.id, "src/b.rs::mid");
    assert_eq!(second.relation, "calls");
    assert_eq!(second.revision, HEAD);
    assert_eq!(second.resolution, "resolved");
    assert!(
        second
            .method
            .as_deref()
            .unwrap()
            .starts_with("tree-sitter/rust@")
    );
    assert!(leaf.consumers.iter().all(|h| !h.touched_by_diff));
    assert!(!leaf.depth_limited && !leaf.truncated);
    assert!(leaf.tests.is_empty() && leaf.possible.is_empty());
}

#[test]
fn a_consumer_the_diff_also_edited_is_marked() {
    let mut head = chain(A_CHANGED);
    head[2].1 = "pub fn mid() {\n    crate::a::leaf(); // now checked\n}\n";
    let got = run(&chain(A), &head);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert!(leaf.consumers[0].touched_by_diff);
    assert!(!leaf.consumers[1].touched_by_diff);
    assert!(names(&got).contains(&"src/b.rs::mid"));
}

#[test]
fn a_unit_test_and_a_tests_file_are_listed_under_tests() {
    let lib = "mod a;\nmod tests;\n";
    let tests_rs = "#[test]\nfn from_file() {\n    crate::a::leaf();\n}\n";
    let a_base = "pub fn leaf() {\n    let x = 1;\n}\npub fn other() {\n    leaf();\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn inline() {\n        super::leaf();\n    }\n}\n";
    let a_head = a_base.replace("let x = 1;", "let x = 2;");
    let base = [
        ("src/lib.rs", lib),
        ("src/a.rs", a_base),
        ("src/tests.rs", tests_rs),
    ];
    let head = [
        ("src/lib.rs", lib),
        ("src/a.rs", a_head.as_str()),
        ("src/tests.rs", tests_rs),
    ];
    let got = run(&base, &head);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert_eq!(hops(&leaf.consumers), ["1 src/a.rs::other src/a.rs:5"]);
    assert_eq!(
        hops(&leaf.tests),
        [
            "1 src/a.rs::tests::inline src/a.rs:11",
            "1 src/tests.rs::from_file src/tests.rs:3"
        ]
    );
}

#[test]
fn a_call_by_name_that_may_reach_the_symbol_is_unknown_and_never_a_consumer() {
    let x = "pub fn run(x: Thing) {\n    x.leaf();\n}\n";
    let lib = "mod a;\nmod x;\n";
    let base = [("src/lib.rs", lib), ("src/a.rs", A), ("src/x.rs", x)];
    let head = [
        ("src/lib.rs", lib),
        ("src/a.rs", A_CHANGED),
        ("src/x.rs", x),
    ];
    let got = run(&base, &head);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert!(leaf.consumers.is_empty());
    assert_eq!(leaf.possible.len(), 1);
    let only = &leaf.possible[0];
    assert_eq!(only.resolution, "unknown");
    assert_eq!(
        (only.target.as_str(), only.path.as_str()),
        ("leaf", "src/x.rs")
    );
    assert_eq!(only.from.id, "src/x.rs::run");
    assert_eq!(only.line_start, 2);
}

#[test]
fn an_unresolved_call_to_another_name_is_not_listed() {
    let x = "pub fn run(x: Thing) {\n    x.other();\n}\n";
    let lib = "mod a;\nmod x;\n";
    let base = [("src/lib.rs", lib), ("src/a.rs", A), ("src/x.rs", x)];
    let head = [
        ("src/lib.rs", lib),
        ("src/a.rs", A_CHANGED),
        ("src/x.rs", x),
    ];
    assert!(
        symbol(&run(&base, &head), "src/a.rs::leaf")
            .possible
            .is_empty()
    );
}

#[test]
fn a_deleted_function_is_traced_through_its_callers_in_the_base_build() {
    let a_head = "pub fn kept() {}\n";
    let base = chain(A);
    let head = [
        ("src/lib.rs", LIB),
        ("src/a.rs", a_head),
        ("src/b.rs", B),
        ("src/c.rs", C),
    ];
    let got = run(&base, &head);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert_eq!(leaf.change, Change::Removed);
    assert_eq!(leaf.traced_in, Side::Base);
    assert_eq!(
        hops(&leaf.consumers),
        ["1 src/b.rs::mid src/b.rs:2", "2 src/c.rs::top src/c.rs:2"]
    );
    assert!(leaf.consumers.iter().all(|h| h.revision == BASE));
    assert_eq!(symbol(&got, "src/a.rs::kept").change, Change::Added);
}

#[test]
fn a_renamed_function_and_a_deleted_file_are_removed_symbols_with_base_callers() {
    let renamed = "pub fn leaf2() {\n    let x = 1;\n}\n";
    let head = [
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", renamed),
        ("src/b.rs", B),
    ];
    let got = run(&chain(A), &head);
    assert_eq!(symbol(&got, "src/a.rs::leaf").change, Change::Removed);
    assert_eq!(symbol(&got, "src/a.rs::leaf2").change, Change::Added);
    // c.rs is deleted: its symbol is removed, and nothing else calls it.
    assert_eq!(symbol(&got, "src/c.rs::top").change, Change::Removed);
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/c.rs")
        .unwrap();
    assert_eq!((file.change, file.traced_in), (Change::Removed, Side::Base));
}

#[test]
fn a_cycle_ends() {
    let src = "pub fn f() {\n    g();\n    let a = 1;\n}\npub fn g() {\n    f();\n}\n";
    let head = src.replace("let a = 1;", "let a = 2;");
    let got = run(&[("src/lib.rs", src)], &[("src/lib.rs", head.as_str())]);
    let f = symbol(&got, "src/lib.rs::f");
    assert_eq!(
        hops(&f.consumers),
        [
            "1 src/lib.rs::g src/lib.rs:6",
            "2 src/lib.rs::f src/lib.rs:2"
        ]
    );
    let again = run_with(
        &[("src/lib.rs", src)],
        &[("src/lib.rs", head.as_str())],
        &TraceConfig {
            max_depth: 50,
            max_hops: 1000,
        },
    );
    assert_eq!(symbol(&again, "src/lib.rs::f").consumers.len(), 2);
}

fn long_chain(body: &str) -> String {
    let mut text = format!("pub fn f0() {{\n    {body}\n}}\n");
    for i in 1..=5 {
        text.push_str(&format!("pub fn f{i}() {{\n    f{}();\n}}\n", i - 1));
    }
    text
}

#[test]
fn the_depth_is_capped_and_the_cap_is_reported() {
    let (base, head) = (long_chain("let a = 1;"), long_chain("let a = 2;"));
    let at = |depth: u32| {
        let config = TraceConfig {
            max_depth: depth,
            max_hops: 1000,
        };
        let got = run_with(
            &[("src/lib.rs", base.as_str())],
            &[("src/lib.rs", head.as_str())],
            &config,
        );
        symbol(&got, "src/lib.rs::f0").clone()
    };
    let default = run(
        &[("src/lib.rs", base.as_str())],
        &[("src/lib.rs", head.as_str())],
    );
    let f0 = symbol(&default, "src/lib.rs::f0");
    assert_eq!(f0.consumers.len(), 3, "the default depth is 3");
    assert!(f0.depth_limited);
    assert_eq!(at(2).consumers.len(), 2);
    let all = at(9);
    assert_eq!(all.consumers.len(), 5);
    assert!(!all.depth_limited);
}

#[test]
fn the_total_number_of_hops_is_capped_and_the_cap_is_reported() {
    let (base, head) = (long_chain("let a = 1;"), long_chain("let a = 2;"));
    let got = run_with(
        &[("src/lib.rs", base.as_str())],
        &[("src/lib.rs", head.as_str())],
        &TraceConfig {
            max_depth: 9,
            max_hops: 2,
        },
    );
    let f0 = symbol(&got, "src/lib.rs::f0");
    assert_eq!(f0.consumers.len(), 2);
    assert!(f0.truncated);
}

#[test]
fn a_changed_file_lists_the_files_that_import_it() {
    let b = "use crate::a::leaf;\npub fn mid() {\n    leaf();\n}\n";
    let base = [
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", A),
        ("src/b.rs", b),
    ];
    let head = [
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", A_CHANGED),
        ("src/b.rs", b),
    ];
    let got = run(&base, &head);
    assert_eq!(got.changed_files.len(), 1);
    let file = &got.changed_files[0];
    assert_eq!(
        (file.path.as_str(), file.change),
        ("src/a.rs", Change::Modified)
    );
    assert_eq!(hops(&file.importers), ["1 src/b.rs src/b.rs:1"]);
    assert_eq!(file.importers[0].relation, "imports");
    assert_eq!(file.importers[0].consumes.id, "src/a.rs");
}

#[test]
fn a_change_is_attributed_to_the_innermost_symbol_only() {
    let src = "pub struct T;\nimpl T {\n    pub fn m(&self) {\n        let a = 1;\n    }\n    pub fn n(&self) {}\n}\npub mod inner {\n    pub fn f() {\n        let a = 1;\n    }\n}\n";
    let head = src.replace("let a = 1;", "let a = 2;");
    let got = run(&[("src/lib.rs", src)], &[("src/lib.rs", head.as_str())]);
    assert_eq!(names(&got), ["src/lib.rs::T::m", "src/lib.rs::inner::f"]);
}

#[test]
fn a_changed_file_that_does_not_parse_is_reported_as_unanalyzed() {
    let head = [("src/lib.rs", "mod a;\n"), ("src/a.rs", "pub fn leaf( {\n")];
    let base = [("src/lib.rs", "mod a;\n"), ("src/a.rs", A)];
    let got = run(&base, &head);
    assert!(got.changed_symbols.is_empty());
    assert_eq!(got.unanalyzed.len(), 1);
    assert_eq!(got.unanalyzed[0].path, "src/a.rs");
    assert_eq!(got.unanalyzed[0].side, Some(Side::Head));
    assert!(got.unanalyzed[0].reason.contains("did not parse"));
}

#[test]
fn an_unchanged_tree_has_an_empty_trace() {
    let got = run(&chain(A), &chain(A));
    assert!(got.changed_symbols.is_empty() && got.changed_files.is_empty());
    assert!(got.unanalyzed.is_empty());
    assert_eq!((got.base.as_str(), got.head.as_str()), (BASE, HEAD));
}

#[test]
fn the_output_is_the_same_whatever_the_order_of_files_and_the_state_of_the_cache() {
    let json = |base: Files, head: Files, warm: bool| {
        let (base, head) = (tree(BASE, base), tree(HEAD, head));
        let changes = changes_between(&base, &head);
        let mut cache = ParseCache::default();
        if warm {
            built_with(&base, &mut cache);
        }
        let (b, h) = (built_with(&base, &mut cache), built_with(&head, &mut cache));
        let input = TraceInput {
            base: &b,
            head: &h,
            changes: &changes,
            gaps: Vec::new(),
        };
        serde_json::to_string(&trace(&input, &TraceConfig::default())).unwrap()
    };
    let (base, head) = (chain(A), chain(A_CHANGED));
    let mut reversed = head;
    reversed.reverse();
    let one = json(&base, &head, false);
    assert_eq!(one, json(&base, &head, true));
    assert_eq!(one, json(&base, &reversed, false));
    assert!(one.contains("\"format\":\"kb-graph-trace/v1\""));
}

fn built_with(tree: &Tree, cache: &mut ParseCache) -> Build {
    build(tree, &Config::default(), cache)
}

// ---- review round: cross-crate calls, attributes, impl headers, module declarations, budget ----

#[test]
fn a_call_from_an_integration_test_through_the_crate_name_is_a_possible_consumer() {
    let x = "pub fn t() {\n    mycrate::a::leaf();\n}\n";
    let lib = "mod a;\n";
    let base = [("src/lib.rs", lib), ("src/a.rs", A), ("tests/x.rs", x)];
    let head = [
        ("src/lib.rs", lib),
        ("src/a.rs", A_CHANGED),
        ("tests/x.rs", x),
    ];
    let got = run(&base, &head);
    let leaf = symbol(&got, "src/a.rs::leaf");
    assert!(leaf.consumers.is_empty() && leaf.tests.is_empty());
    assert_eq!(leaf.possible.len(), 1);
    let only = &leaf.possible[0];
    assert_eq!(only.resolution, "unknown");
    assert_eq!(only.target, "mycrate::a::leaf");
    assert_eq!((only.path.as_str(), only.line_start), ("tests/x.rs", 2));
    assert!(only.test);
}

#[test]
fn a_changed_attribute_above_a_function_changes_the_function() {
    let base = "#[inline]\n/// Doc.\npub fn leaf() {}\npub fn top() {\n    leaf();\n}\n";
    let head = base.replace("#[inline]", "#[inline(always)]");
    let got = run(&[("src/lib.rs", base)], &[("src/lib.rs", head.as_str())]);
    assert_eq!(names(&got), ["src/lib.rs::leaf"]);
    let leaf = symbol(&got, "src/lib.rs::leaf");
    assert_eq!((leaf.line_start, leaf.line_end), (1, 3));
    assert_eq!(hops(&leaf.consumers), ["1 src/lib.rs::top src/lib.rs:5"]);
    assert!(got.changed_files[0].unattributed.is_empty());
}

#[test]
fn a_renamed_impl_header_changes_every_method_in_the_block() {
    let base = "pub struct Card;\nimpl Card {\n    pub fn m(&self) {}\n    pub fn n(&self) {}\n}\n";
    let head = base.replace("impl Card", "impl Kard");
    let got = run(&[("src/lib.rs", base)], &[("src/lib.rs", head.as_str())]);
    assert_eq!(
        names(&got),
        [
            "src/lib.rs::Card::m",
            "src/lib.rs::Card::n",
            "src/lib.rs::Kard::m",
            "src/lib.rs::Kard::n"
        ]
    );
    assert_eq!(symbol(&got, "src/lib.rs::Card::m").change, Change::Removed);
    assert_eq!(symbol(&got, "src/lib.rs::Kard::n").change, Change::Added);
}

#[test]
fn an_impl_body_change_does_not_change_the_other_methods() {
    let base = "impl Card {\n    pub fn m(&self) {\n        let a = 1;\n    }\n    pub fn n(&self) {}\n}\n";
    let head = base.replace("let a = 1;", "let a = 2;");
    let got = run(&[("src/lib.rs", base)], &[("src/lib.rs", head.as_str())]);
    assert_eq!(names(&got), ["src/lib.rs::Card::m"]);
}

#[test]
fn changed_lines_in_no_definition_are_listed_as_unattributed() {
    let base = "pub const LIMIT: u32 = 1;\npub fn leaf() {}\n";
    let head = base.replace("= 1;", "= 2;");
    let got = run(&[("src/lib.rs", base)], &[("src/lib.rs", head.as_str())]);
    assert!(got.changed_symbols.is_empty());
    let file = &got.changed_files[0];
    let lines: Vec<(Side, u32, u32)> = file
        .unattributed
        .iter()
        .map(|u| (u.side, u.line_start, u.line_end))
        .collect();
    assert_eq!(lines, [(Side::Base, 1, 1), (Side::Head, 1, 1)]);
}

#[test]
fn a_changed_module_declaration_also_traces_the_declared_file() {
    let b = "use crate::a::leaf;\npub fn mid() {\n    leaf();\n}\n";
    let base = [
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", A),
        ("src/b.rs", b),
    ];
    let head = [
        ("src/lib.rs", "#[cfg(feature = \"x\")]\nmod a;\nmod b;\n"),
        ("src/a.rs", A),
        ("src/b.rs", b),
    ];
    let got = run(&base, &head);
    assert_eq!(names(&got), ["src/lib.rs::a"]);
    let file = got
        .changed_files
        .iter()
        .find(|f| f.path == "src/a.rs")
        .unwrap();
    assert_eq!(file.declared_by.as_deref(), Some("src/lib.rs::a"));
    assert_eq!(hops(&file.importers), ["1 src/b.rs src/b.rs:1"]);
}

#[test]
fn the_unknown_calls_get_what_the_resolved_walks_left() {
    let x = "pub fn run(x: Thing) {\n    x.leaf();\n}\n";
    let lib = "mod a;\nmod b;\nmod x;\n";
    let base = [
        ("src/lib.rs", lib),
        ("src/a.rs", A),
        ("src/b.rs", B),
        ("src/x.rs", x),
    ];
    let head = [
        ("src/lib.rs", lib),
        ("src/a.rs", A_CHANGED),
        ("src/b.rs", B),
        ("src/x.rs", x),
    ];
    let config = |max_hops| TraceConfig {
        max_depth: 3,
        max_hops,
    };
    let few = run_with(&base, &head, &config(1));
    let leaf = symbol(&few, "src/a.rs::leaf");
    assert_eq!(leaf.consumers.len(), 1);
    assert!(leaf.possible.is_empty() && leaf.truncated);
    let enough = run_with(&base, &head, &config(100));
    let leaf = symbol(&enough, "src/a.rs::leaf");
    assert_eq!((leaf.consumers.len(), leaf.possible.len()), (1, 1));
    assert!(!leaf.truncated);
}

#[test]
fn a_spent_budget_still_gives_sorted_output_and_the_depth_is_clamped() {
    let (base, head) = (long_chain("let a = 1;"), long_chain("let a = 2;"));
    let got = run_with(
        &[("src/lib.rs", base.as_str())],
        &[("src/lib.rs", head.as_str())],
        &TraceConfig {
            max_depth: u32::MAX,
            max_hops: 3,
        },
    );
    assert_eq!(got.max_depth, kb_graph::MAX_DEPTH);
    let f0 = symbol(&got, "src/lib.rs::f0");
    assert!(f0.truncated);
    let mut sorted = f0.consumers.clone();
    sorted.sort();
    assert_eq!(f0.consumers, sorted);
    // A short chain ends when nothing is left, long before the depth limit.
    let full = run_with(
        &[("src/lib.rs", base.as_str())],
        &[("src/lib.rs", head.as_str())],
        &TraceConfig {
            max_depth: u32::MAX,
            max_hops: 1000,
        },
    );
    assert_eq!(symbol(&full, "src/lib.rs::f0").consumers.len(), 5);
}

const BUS_LIB: &str = "mod pubs;\nmod subs;\n";
const PUB: &str = "pub fn create(bus: Bus) {\n    bus.publish(\"order.created\");\n}\n";
const PUB_CHANGED: &str =
    "pub fn create(bus: Bus) {\n    let x = 1;\n    bus.publish(\"order.created\");\n}\n";
const SUB: &str = "pub fn on_created(bus: Bus) {\n    bus.subscribe(\"order.created\", handler);\n}\npub fn on_other(bus: Bus) {\n    bus.subscribe(\"order.paid\", handler);\n}\npub fn on_dynamic(bus: Bus, n: &str) {\n    bus.subscribe(n, handler);\n}\n";
const SUB_CHANGED: &str = "pub fn on_created(bus: Bus) {\n    let x = 1;\n    bus.subscribe(\"order.created\", handler);\n}\npub fn on_other(bus: Bus) {\n    bus.subscribe(\"order.paid\", handler);\n}\npub fn on_dynamic(bus: Bus, n: &str) {\n    bus.subscribe(n, handler);\n}\n";

fn bus<'a>(publisher: &'a str, subscriber: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("src/lib.rs", BUS_LIB),
        ("src/pubs.rs", publisher),
        ("src/subs.rs", subscriber),
    ]
}

#[test]
fn a_changed_publisher_lists_the_subscribers_of_its_event_as_inferred_consumers() {
    let got = run(&bus(PUB, SUB), &bus(PUB_CHANGED, SUB));
    let create = symbol(&got, "src/pubs.rs::create");
    assert_eq!(
        hops(&create.consumers),
        ["1 src/subs.rs::on_created src/subs.rs:2"]
    );
    let hop = &create.consumers[0];
    assert_eq!(hop.relation, "subscribes");
    assert_eq!(hop.consumes.kind, "event");
    assert_eq!(hop.consumes.id, "event:order.created");
    assert_eq!(hop.resolution, "inferred");
    assert_eq!(hop.revision, HEAD);
    assert!(hop.method.as_deref().unwrap().ends_with(":event_literal"));
    // The subscriber of another event is not listed; the one with a dynamic name is possible.
    assert_eq!(create.possible.len(), 1);
    let possible = &create.possible[0];
    assert_eq!(possible.from.id, "src/subs.rs::on_dynamic");
    assert_eq!(possible.relation, "subscribes");
    assert_eq!(possible.resolution, "unknown");
    assert_eq!(possible.path, "src/subs.rs");
}

#[test]
fn a_changed_subscriber_lists_the_publishers_of_its_event() {
    let got = run(&bus(PUB, SUB), &bus(PUB, SUB_CHANGED));
    let sub = symbol(&got, "src/subs.rs::on_created");
    assert_eq!(
        hops(&sub.consumers),
        ["1 src/pubs.rs::create src/pubs.rs:2"]
    );
    assert_eq!(sub.consumers[0].relation, "publishes");
    assert_eq!(sub.consumers[0].resolution, "inferred");
    assert!(sub.possible.is_empty());
}

#[test]
fn a_symbol_does_not_list_itself_and_test_code_goes_to_tests() {
    let base = "pub fn relay(bus: Bus) {\n    bus.subscribe(\"x\", h);\n    bus.publish(\"x\");\n}\n#[test]\nfn check() {\n    bus.subscribe(\"x\", h);\n}\n";
    let head = base.replace(
        "pub fn relay(bus: Bus) {",
        "pub fn relay(bus: Bus) {\n    let a = 1;",
    );
    let got = run(&[("src/lib.rs", base)], &[("src/lib.rs", head.as_str())]);
    let relay = symbol(&got, "src/lib.rs::relay");
    assert!(relay.consumers.is_empty(), "{:?}", relay.consumers);
    assert_eq!(hops(&relay.tests), ["1 src/lib.rs::check src/lib.rs:8"]);
}

#[test]
fn event_hops_count_against_the_hop_budget() {
    let subs: String = (0..5)
        .map(|i| {
            format!("pub fn s{i}(bus: Bus) {{\n    bus.subscribe(\"order.created\", h);\n}}\n")
        })
        .collect();
    let config = TraceConfig {
        max_depth: 3,
        max_hops: 2,
    };
    let got = run_with(&bus(PUB, &subs), &bus(PUB_CHANGED, &subs), &config);
    let create = symbol(&got, "src/pubs.rs::create");
    assert_eq!(create.consumers.len(), 2);
    assert!(create.truncated);
}

#[test]
fn event_hops_do_not_take_the_budget_of_a_later_symbols_resolved_callers() {
    let subs: String = (0..5)
        .map(|i| format!("pub fn s{i}(bus: Bus) {{\n    bus.subscribe(\"t\", h);\n}}\n"))
        .collect();
    let lib = "mod a;\nmod b;\nmod c;\nmod s;\n";
    let a = "pub fn a(bus: Bus) {\n    bus.publish(\"t\");\n}\n";
    let a_changed = "pub fn a(bus: Bus) {\n    let x = 1;\n    bus.publish(\"t\");\n}\n";
    let b = "pub fn b() {\n    let x = 1;\n}\n";
    let b_changed = "pub fn b() {\n    let x = 2;\n}\n";
    let c = "pub fn c() {\n    crate::b::b();\n}\n";
    let files = |a: &'static str, b: &'static str| {
        vec![
            ("src/lib.rs", lib),
            ("src/a.rs", a),
            ("src/b.rs", b),
            ("src/c.rs", c),
            ("src/s.rs", subs.as_str()),
        ]
    };
    let config = TraceConfig {
        max_depth: 3,
        max_hops: 5,
    };
    let got = run_with(&files(a, b), &files(a_changed, b_changed), &config);
    let b = symbol(&got, "src/b.rs::b");
    assert_eq!(hops(&b.consumers), ["1 src/c.rs::c src/c.rs:2"]);
    assert!(!b.truncated);
    let a = symbol(&got, "src/a.rs::a");
    assert_eq!(a.consumers.len(), 4);
    assert!(a.truncated);
}

#[test]
fn no_event_hops_at_depth_zero() {
    let config = TraceConfig {
        max_depth: 0,
        max_hops: 1000,
    };
    let got = run_with(&bus(PUB, SUB), &bus(PUB_CHANGED, SUB), &config);
    let create = symbol(&got, "src/pubs.rs::create");
    assert!(create.consumers.is_empty());
}

const SUB_ONLY: &str =
    "pub fn on_created(bus: Bus) {\n    bus.subscribe(\"order.created\", handler);\n}\n";

#[test]
fn a_publisher_that_renames_its_event_still_lists_the_subscribers_of_the_old_one() {
    let renamed = "pub fn create(bus: Bus) {\n    bus.publish(\"order.placed\");\n}\n";
    let got = run(&bus(PUB, SUB_ONLY), &bus(renamed, SUB_ONLY));
    let create = symbol(&got, "src/pubs.rs::create");
    assert_eq!(
        hops(&create.consumers),
        ["1 src/subs.rs::on_created src/subs.rs:2"]
    );
    assert_eq!(create.consumers[0].consumes.id, "event:order.created");
    assert_eq!(create.consumers[0].revision, HEAD);
}

#[test]
fn a_publisher_that_drops_the_publish_call_still_lists_the_subscribers() {
    let dropped = "pub fn create(bus: Bus) {\n    let x = 1;\n}\n";
    let got = run(&bus(PUB, SUB_ONLY), &bus(dropped, SUB_ONLY));
    let create = symbol(&got, "src/pubs.rs::create");
    assert_eq!(
        hops(&create.consumers),
        ["1 src/subs.rs::on_created src/subs.rs:2"]
    );
}

#[test]
fn many_call_sites_of_one_popular_event_stay_within_the_budget() {
    let calls = "    bus.publish(\"hot\");\n".repeat(200);
    let publisher = format!("pub fn create(bus: Bus) {{\n{calls}}}\n");
    let changed = format!("pub fn create(bus: Bus) {{\n    let x = 1;\n{calls}}}\n");
    let subs: String = (0..200)
        .map(|i| format!("pub fn s{i}(bus: Bus) {{\n    bus.subscribe(\"hot\", h);\n}}\n"))
        .collect();
    let config = TraceConfig {
        max_depth: 3,
        max_hops: 10,
    };
    let got = run_with(&bus(&publisher, &subs), &bus(&changed, &subs), &config);
    let create = symbol(&got, "src/pubs.rs::create");
    assert_eq!(create.consumers.len(), 10);
    assert!(create.truncated);
    // The same ten every time: peers are taken in sorted order.
    let again = run_with(&bus(&publisher, &subs), &bus(&changed, &subs), &config);
    assert_eq!(
        create.consumers,
        symbol(&again, "src/pubs.rs::create").consumers
    );
}

#[test]
fn possible_consumers_by_name_stay_inside_one_language_family() {
    let rust_lib = "pub fn map() {\n    let a = 1;\n}\n";
    let rust_lib_base = "pub fn map() {\n}\n";
    let rust_user = "pub fn go(x: X) {\n    x.map();\n}\n";
    let ts_user = "export function go(arr: number[]) {\n  arr.map(f);\n}\n";
    let ts_lib = "export function map() {\n  return 1;\n}\n";
    let ts_lib_base = "export function map() {\n}\n";
    let paths = |trace: &Trace, id: &str| -> Vec<String> {
        symbol(trace, id)
            .possible
            .iter()
            .map(|p| p.path.clone())
            .collect()
    };
    let rust_change = run(
        &[
            ("src/lib.rs", rust_lib_base),
            ("src/user.rs", rust_user),
            ("web/user.ts", ts_user),
        ],
        &[
            ("src/lib.rs", rust_lib),
            ("src/user.rs", rust_user),
            ("web/user.ts", ts_user),
        ],
    );
    assert_eq!(paths(&rust_change, "src/lib.rs::map"), ["src/user.rs"]);
    let ts_change = run(
        &[
            ("web/lib.ts", ts_lib_base),
            ("src/user.rs", rust_user),
            ("web/user.ts", ts_user),
        ],
        &[
            ("web/lib.ts", ts_lib),
            ("src/user.rs", rust_user),
            ("web/user.ts", ts_user),
        ],
    );
    assert_eq!(paths(&ts_change, "web/lib.ts::map"), ["web/user.ts"]);
}

const WEB_SUB: &str = "export function wire(bus: Bus) {\n  bus.on('order.created', () => {});\n}\n";
const WEB_SUB_CHANGED: &str =
    "export function wire(bus: Bus) {\n  const x = 1;\n  bus.on('order.created', () => {});\n}\n";

#[test]
fn a_changed_rust_publisher_lists_the_typescript_subscriber_of_its_event() {
    let base = [("src/lib.rs", PUB), ("web/wire.ts", WEB_SUB)];
    let head = [("src/lib.rs", PUB_CHANGED), ("web/wire.ts", WEB_SUB)];
    let got = run(&base, &head);
    let create = symbol(&got, "src/lib.rs::create");
    assert_eq!(
        hops(&create.consumers),
        ["1 web/wire.ts::wire web/wire.ts:2"]
    );
    assert_eq!(create.consumers[0].relation, "subscribes");
    assert_eq!(create.consumers[0].resolution, "inferred");
}

#[test]
fn a_changed_typescript_subscriber_lists_the_rust_publisher_of_its_event() {
    let base = [("src/lib.rs", PUB), ("web/wire.ts", WEB_SUB)];
    let head = [("src/lib.rs", PUB), ("web/wire.ts", WEB_SUB_CHANGED)];
    let got = run(&base, &head);
    let wire = symbol(&got, "web/wire.ts::wire");
    assert_eq!(hops(&wire.consumers), ["1 src/lib.rs::create src/lib.rs:2"]);
    assert_eq!(wire.consumers[0].relation, "publishes");
}

#[test]
fn a_changed_typescript_function_lists_its_callers_and_its_test_file() {
    let lib = "export function price() {\n  return 1;\n}\n";
    let lib_changed = "export function price() {\n  return 2;\n}\n";
    let app = "import { price } from './lib';\nexport function total() {\n  return price();\n}\n";
    let spec = "import { price } from './lib';\ndescribe('price', () => {\n  it('is one', () => { price(); });\n});\n";
    let base = [("lib.ts", lib), ("app.ts", app), ("lib.test.ts", spec)];
    let head = [
        ("lib.ts", lib_changed),
        ("app.ts", app),
        ("lib.test.ts", spec),
    ];
    let got = run(&base, &head);
    let price = symbol(&got, "lib.ts::price");
    assert_eq!(hops(&price.consumers), ["1 app.ts::total app.ts:3"]);
    assert_eq!(hops(&price.tests), ["1 lib.test.ts lib.test.ts:3"]);
}

#[test]
fn a_change_on_a_line_shared_by_a_class_and_its_method_is_the_methods() {
    let got = run(
        &[("web/a.ts", "export class C { m() { return 1; } }\n")],
        &[("web/a.ts", "export class C { m() { return 2; } }\n")],
    );
    assert_eq!(names(&got), ["web/a.ts::C::m"]);
    // The class is its own symbol when the change is in it and not in a method.
    let got = run(
        &[("web/a.ts", "export class C {\n  x = 1;\n  m() {}\n}\n")],
        &[("web/a.ts", "export class C {\n  x = 2;\n  m() {}\n}\n")],
    );
    assert_eq!(names(&got), ["web/a.ts::C"]);
}

#[test]
fn a_rust_type_and_its_impl_method_on_one_line_are_both_changed() {
    // `Id::get` is a sibling item of `Id`, not inside it.
    let got = run(
        &[(
            "src/lib.rs",
            "pub struct Id(u32); impl Id { pub fn get(&self) -> u32 { self.0 } }\n",
        )],
        &[(
            "src/lib.rs",
            "pub struct Id(u32); impl Id { pub fn get(&self) -> u32 { self.0 + 1 } }\n",
        )],
    );
    let mut found = names(&got);
    found.sort_unstable();
    assert_eq!(found, ["src/lib.rs::Id", "src/lib.rs::Id::get"]);
}
