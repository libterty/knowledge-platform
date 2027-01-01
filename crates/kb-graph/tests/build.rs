//! Behaviour of `kb_graph::build` on synthetic trees. Every source text here is made up.

// Test code. clippy.toml's allow-*-in-tests covers #[test] functions but not the helper functions
// of an integration test, so the same lints are relaxed for this file only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, MAX_RELATIONS_PER_ITEM, Object};
use kb_graph::{Build, Config, ParseCache, SourceFile, Tree, build};
use serde_json::json;
use std::time::Duration;

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REV2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn tree_at(revision: &str, files: &[(&str, &str)]) -> Tree {
    Tree {
        revision: CodeRevision::parse(revision).unwrap(),
        files: files
            .iter()
            .map(|(path, text)| SourceFile {
                path: (*path).to_owned(),
                bytes: text.as_bytes().to_vec(),
            })
            .collect(),
    }
}

fn run(files: &[(&str, &str)]) -> Build {
    build(
        &tree_at(REV, files),
        &Config::default(),
        &mut ParseCache::default(),
    )
}

/// One line per claim: `type from -> to resolution lines`, sorted like the build sorts them.
fn lines(build: &Build, path: &str) -> Vec<String> {
    build.claims[path]
        .iter()
        .map(|c| {
            let at = c.location.as_ref().unwrap();
            format!(
                "{} {}:{} -> {}:{} {:?} {}-{}",
                c.relation_type,
                c.from.kind,
                c.from.id,
                c.to.kind,
                c.to.id,
                c.resolution,
                at.line_start,
                at.line_end
            )
        })
        .collect()
}

fn has(build: &Build, path: &str, wanted: &str) -> bool {
    lines(build, path).iter().any(|line| line == wanted)
}

fn file_object(path: &str, revision: &str) -> Object {
    serde_json::from_value(json!({"type": "file", "native_id": path, "revision": revision}))
        .unwrap()
}

#[test]
fn defines_cover_functions_methods_types_traits_and_modules_with_one_based_spans() {
    let source = "pub struct Invoice;\npub enum Kind { A }\npub trait Pay { fn pay(&self); fn done(&self) {} }\npub mod inner { pub fn f() {} }\npub fn charge() {\n}\nimpl Invoice {\n    pub fn new() -> Self { Invoice }\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    let defines: Vec<String> = lines(&built, "src/lib.rs")
        .into_iter()
        .filter(|l| l.starts_with("defines"))
        .collect();
    let want = [
        "defines file:src/lib.rs -> symbol:src/lib.rs::Invoice Resolved 1-1",
        "defines file:src/lib.rs -> symbol:src/lib.rs::Invoice::new Resolved 8-8",
        "defines file:src/lib.rs -> symbol:src/lib.rs::Kind Resolved 2-2",
        "defines file:src/lib.rs -> symbol:src/lib.rs::Pay Resolved 3-3",
        "defines file:src/lib.rs -> symbol:src/lib.rs::Pay::done Resolved 3-3",
        "defines file:src/lib.rs -> symbol:src/lib.rs::Pay::pay Resolved 3-3",
        "defines file:src/lib.rs -> symbol:src/lib.rs::charge Resolved 5-6",
        "defines file:src/lib.rs -> symbol:src/lib.rs::inner Resolved 4-4",
        "defines file:src/lib.rs -> symbol:src/lib.rs::inner::f Resolved 4-4",
    ];
    assert_eq!(defines, want);
    assert_eq!(built.report.parsed, 1);
}

#[test]
fn a_call_in_the_same_module_resolves() {
    let built = run(&[("src/lib.rs", "fn a() {\n    b();\n}\nfn b() {}\n")]);
    assert!(has(
        &built,
        "src/lib.rs",
        "calls symbol:src/lib.rs::a -> symbol:src/lib.rs::b Resolved 2-2"
    ));
}

#[test]
fn an_alias_picks_one_of_two_same_name_functions() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod a;\nmod b;\nuse a::charge as bill;\npub fn run() { bill(); }\n",
        ),
        ("src/a.rs", "pub fn charge() {}\n"),
        ("src/b.rs", "pub fn charge() {}\n"),
    ]);
    let calls: Vec<String> = lines(&built, "src/lib.rs")
        .into_iter()
        .filter(|l| l.starts_with("calls"))
        .collect();
    assert_eq!(
        calls,
        ["calls symbol:src/lib.rs::run -> symbol:src/a.rs::charge Resolved 4-4"]
    );
    assert!(has(
        &built,
        "src/lib.rs",
        "imports file:src/lib.rs -> module:src/a.rs Resolved 3-3"
    ));
}

#[test]
fn a_module_imported_with_crate_path_resolves_qualified_calls() {
    let built = run(&[
        ("src/lib.rs", "mod billing;\n"),
        ("src/billing/mod.rs", "pub mod service;\n"),
        ("src/billing/service.rs", "pub fn charge() {}\n"),
        (
            "src/api.rs",
            "use crate::billing::service;\nfn run() { service::charge(); }\n",
        ),
    ]);
    assert!(has(
        &built,
        "src/api.rs",
        "calls symbol:src/api.rs::run -> symbol:src/billing/service.rs::charge Resolved 2-2"
    ));
    assert!(has(
        &built,
        "src/api.rs",
        "imports file:src/api.rs -> module:src/billing/service.rs Resolved 1-1"
    ));
}

#[test]
fn self_and_super_paths_resolve() {
    let built = run(&[
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", "pub fn f() {}\n"),
        (
            "src/b.rs",
            "use super::a;\nuse self::c::g;\nmod c { pub fn g() {} }\nfn run() { a::f(); g(); }\n",
        ),
    ]);
    assert!(has(
        &built,
        "src/b.rs",
        "imports file:src/b.rs -> module:src/a.rs Resolved 1-1"
    ));
    assert!(has(
        &built,
        "src/b.rs",
        "calls symbol:src/b.rs::run -> symbol:src/a.rs::f Resolved 4-4"
    ));
    assert!(has(
        &built,
        "src/b.rs",
        "calls symbol:src/b.rs::run -> symbol:src/b.rs::c::g Resolved 4-4"
    ));
}

#[test]
fn an_unknown_receiver_is_an_unknown_name() {
    let built = run(&[(
        "src/lib.rs",
        "fn run(x: Thing) {\n    x.charge();\n}\nfn charge() {}\n",
    )]);
    assert!(has(
        &built,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> name:charge Unknown 2-2"
    ));
}

#[test]
fn self_path_resolves_inside_an_impl_and_a_self_receiver_never_does() {
    let source = "struct S;\nimpl S {\n    fn m(&self) {}\n    fn f() {}\n    fn run(&self) {\n        self.m();\n        Self::f();\n        self.missing();\n    }\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    for want in [
        "calls symbol:src/lib.rs::S::run -> name:m Unknown 6-6",
        "calls symbol:src/lib.rs::S::run -> symbol:src/lib.rs::S::f Resolved 7-7",
        "calls symbol:src/lib.rs::S::run -> name:missing Unknown 8-8",
    ] {
        assert!(has(&built, "src/lib.rs", want), "{want}");
    }
}

#[test]
fn an_external_crate_is_unknown_and_constructors_are_not_calls() {
    let built = run(&[(
        "src/lib.rs",
        "use reqwest::Client;\nfn run() {\n    reqwest::get();\n    let _ = Some(1);\n}\n",
    )]);
    assert!(has(
        &built,
        "src/lib.rs",
        "imports file:src/lib.rs -> external:reqwest::Client Unknown 1-1"
    ));
    assert!(has(
        &built,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> external:reqwest::get Unknown 3-3"
    ));
    assert!(
        !lines(&built, "src/lib.rs")
            .iter()
            .any(|l| l.contains("Some"))
    );
}

#[test]
fn monorepo_crates_resolve_inside_their_own_crate_and_ambiguous_paths_stay_unknown() {
    let call = "mod billing;\nfn run() { crate::billing::charge(); }\n";
    let built = run(&[
        ("a/src/lib.rs", call),
        ("a/src/billing.rs", "pub fn charge() {}\n"),
        ("b/src/lib.rs", call),
        ("b/src/billing.rs", "pub fn charge() {}\n"),
        (
            "c/src/lib.rs",
            "mod billing;\nmod dup;\nfn run() { billing::charge(); }\n",
        ),
        ("c/src/billing.rs", "pub fn charge() {}\n"),
        ("c/src/billing/mod.rs", "pub fn charge() {}\n"),
        (
            "c/src/dup.rs",
            "#[cfg(unix)]\nfn dup() {}\n#[cfg(not(unix))]\nfn dup() {}\nfn run() { dup(); }\n",
        ),
    ]);
    assert!(has(
        &built,
        "a/src/lib.rs",
        "calls symbol:a/src/lib.rs::run -> symbol:a/src/billing.rs::charge Resolved 2-2"
    ));
    assert!(has(
        &built,
        "b/src/lib.rs",
        "calls symbol:b/src/lib.rs::run -> symbol:b/src/billing.rs::charge Resolved 2-2"
    ));
    assert!(has(
        &built,
        "c/src/lib.rs",
        "calls symbol:c/src/lib.rs::run -> name:billing::charge Unknown 3-3"
    ));
    assert!(has(
        &built,
        "c/src/dup.rs",
        "calls symbol:c/src/dup.rs::run -> name:dup Unknown 5-5"
    ));
}

const MIXED: [(&str, &str); 3] = [
    (
        "src/lib.rs",
        "mod a;\nuse a::f as g;\nuse std::{fmt, io::{self, Read as R}};\nstruct S;\nimpl S {\n    fn m(&self) { self.m(); g(); x.y(); std::mem::drop(1); }\n}\n",
    ),
    ("src/a.rs", "pub fn f() { crate::a::f(); }\n"),
    ("src/bin/tool.rs", "fn main() { helper(); }\n"),
];

#[test]
fn every_claim_passes_the_contract_rules_for_its_file() {
    let built = run(&MIXED);
    assert!(!built.claims.is_empty());
    for (path, claims) in &built.claims {
        for claim in claims {
            claim.validate(&file_object(path, REV)).unwrap();
            assert_eq!(claim.location.as_ref().unwrap().path.as_str(), path);
            assert_eq!(claim.location.as_ref().unwrap().revision.as_str(), REV);
        }
    }
}

#[test]
fn repeating_a_build_or_reordering_the_files_gives_the_same_json() {
    let first = serde_json::to_string(&run(&MIXED).claims).unwrap();
    assert_eq!(first, serde_json::to_string(&run(&MIXED).claims).unwrap());
    let mut reversed = MIXED;
    reversed.reverse();
    assert_eq!(
        first,
        serde_json::to_string(&run(&reversed).claims).unwrap()
    );
}

fn failing(build: &Build, path: &str, reason: &str) -> bool {
    !build.claims.contains_key(path)
        && build
            .report
            .parse_errors
            .iter()
            .any(|e| e.path == path && e.reason.as_str() == reason)
}

#[test]
fn a_syntax_error_gives_no_claims_and_is_reported_by_path_and_reason_only() {
    let built = run(&[
        ("src/bad.rs", "fn secret_marker( {\n"),
        ("src/good.rs", "fn ok() {}\n"),
    ]);
    assert!(failing(&built, "src/bad.rs", "syntax"));
    assert!(built.claims.contains_key("src/good.rs"));
    assert_eq!(
        (built.report.parsed, built.report.parse_errors.len()),
        (1, 1)
    );
    assert!(!format!("{:?}", built.report).contains("secret_marker"));
}

#[test]
fn bytes_that_are_not_utf8_are_a_parse_error() {
    let mut tree = tree_at(REV, &[]);
    tree.files.push(SourceFile {
        path: "src/x.rs".into(),
        bytes: vec![0xff, 0xfe],
    });
    let built = build(&tree, &Config::default(), &mut ParseCache::default());
    assert!(failing(&built, "src/x.rs", "not_utf8"));
}

#[test]
fn a_parse_that_runs_out_of_time_gives_no_claims() {
    let source = "fn f() {}\n".repeat(5000);
    let mut config = Config::default();
    config.limits.parse_timeout = Duration::ZERO;
    let built = build(
        &tree_at(REV, &[("src/lib.rs", &source)]),
        &config,
        &mut ParseCache::default(),
    );
    assert!(failing(&built, "src/lib.rs", "timeout"));
}

#[test]
fn a_tree_deeper_than_the_limit_gives_no_claims() {
    let mut config = Config::default();
    config.limits.max_depth = 4;
    let built = build(
        &tree_at(REV, &[("src/lib.rs", "fn f() { if true { g(); } }\n")]),
        &config,
        &mut ParseCache::default(),
    );
    assert!(failing(&built, "src/lib.rs", "too_deep"));
}

#[test]
fn an_oversize_file_is_skipped_without_parsing_and_other_files_are_ignored() {
    let big = format!("// {}\nfn f() {{}}\n", "x".repeat(MAX_CONTENT_BYTES));
    let built = run(&[
        ("src/big.rs", &big),
        ("README.md", "text"),
        ("src/ok.rs", "fn f() {}\n"),
    ]);
    assert_eq!(built.report.skipped_too_large, ["src/big.rs"]);
    assert!(!built.claims.contains_key("src/big.rs"));
    assert_eq!((built.report.parsed, built.report.ignored), (1, 1));
}

#[test]
fn a_file_with_too_many_claims_is_an_overflow_gap_not_a_truncation() {
    let many = "fn f() {}\n".repeat(MAX_RELATIONS_PER_ITEM + 1);
    let exact = "fn f() {}\n".repeat(MAX_RELATIONS_PER_ITEM);
    let built = run(&[("src/many.rs", &many), ("src/exact.rs", &exact)]);
    assert_eq!(built.report.overflow, ["src/many.rs"]);
    assert!(!built.claims.contains_key("src/many.rs"));
    assert_eq!(built.claims["src/exact.rs"].len(), MAX_RELATIONS_PER_ITEM);
}

#[test]
fn every_copy_of_a_repeated_path_is_dropped_and_the_path_is_reported_once_in_either_order() {
    let (a, b) = (("src/x.rs", "fn a() {}\n"), ("src/x.rs", "fn b() {}\n"));
    let other = ("src/y.rs", "fn c() {}\n");
    for files in [[a, other, b], [b, other, a], [other, a, b]] {
        let built = run(&files);
        assert_eq!(built.claims.keys().collect::<Vec<_>>(), ["src/y.rs"]);
        assert!(failing(&built, "src/x.rs", "duplicate_path"));
        assert_eq!(built.report.parse_errors.len(), 1);
    }
}

const LIB1: &str = "mod billing;\nmod other;\nmod gone;\nmod old_place;\npub fn run() {\n    billing::charge();\n    other::ping();\n    gone::old();\n    old_place::helper();\n}\n";
const LIB2: &str = "mod billing;\nmod other;\nmod new_place;\nmod added;\npub fn run() {\n    billing::charge();\n    other::ping();\n    gone::old();\n    new_place::helper();\n    added::fresh();\n}\n";

fn tree1() -> Tree {
    tree_at(
        REV,
        &[
            ("src/lib.rs", LIB1),
            ("src/billing.rs", "pub fn charge() {}\n"),
            ("src/other.rs", "pub fn ping() {}\n"),
            ("src/gone.rs", "pub fn old() {}\n"),
            ("src/old_place.rs", "pub fn helper() {}\n"),
        ],
    )
}

fn tree2() -> Tree {
    tree_at(
        REV2,
        &[
            ("src/lib.rs", LIB2),
            ("src/billing.rs", "pub fn bill() {}\n"),
            ("src/other.rs", "pub fn ping() {}\n"),
            ("src/new_place.rs", "pub fn helper() {}\n"),
            ("src/added.rs", "pub fn fresh() {}\n"),
        ],
    )
}

fn assert_moved_added_and_broken_links(incremental: &Build) {
    // The moved file keeps its content and gets new ids.
    assert!(has(
        incremental,
        "src/new_place.rs",
        "defines file:src/new_place.rs -> symbol:src/new_place.rs::helper Resolved 1-1"
    ));
    assert!(has(
        incremental,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> symbol:src/new_place.rs::helper Resolved 9-9"
    ));
    // Callers of a renamed or deleted symbol are unknown, and deleted files have no entry.
    assert!(has(
        incremental,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> name:billing::charge Unknown 6-6"
    ));
    assert!(has(
        incremental,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> external:gone::old Unknown 8-8"
    ));
    assert!(!incremental.claims.contains_key("src/gone.rs"));
    assert!(!incremental.claims.contains_key("src/old_place.rs"));
}

#[test]
fn an_incremental_build_equals_a_full_build_and_parses_only_what_changed() {
    let config = Config::default();
    let mut warm = ParseCache::default();
    let first = build(&tree1(), &config, &mut warm);
    assert!(has(
        &first,
        "src/lib.rs",
        "calls symbol:src/lib.rs::run -> symbol:src/gone.rs::old Resolved 8-8"
    ));
    let incremental = build(&tree2(), &config, &mut warm);
    let full = build(&tree2(), &config, &mut ParseCache::default());

    assert_eq!(incremental.claims, full.claims);
    assert_eq!(
        serde_json::to_string(&incremental.claims).unwrap(),
        serde_json::to_string(&full.claims).unwrap()
    );
    assert_eq!(
        (incremental.report.parsed, incremental.report.reused),
        (3, 2)
    );
    assert_eq!((full.report.parsed, full.report.reused), (5, 0));
    assert_moved_added_and_broken_links(&incremental);
    assert!(
        incremental.claims["src/lib.rs"].iter().all(|c| c
            .location
            .as_ref()
            .unwrap()
            .revision
            .as_str()
            == REV2)
    );
}

/// `to.id` of each claim of `path` with the rule at the end of its `method`.
fn rules(build: &Build, path: &str) -> Vec<(String, String)> {
    build.claims[path]
        .iter()
        .map(|c| {
            let method = c.method.as_ref().expect("every claim has a method");
            let rule = method
                .as_str()
                .strip_prefix("tree-sitter/rust@0.24.2:")
                .unwrap_or_else(|| panic!("unexpected method {method}"));
            (c.to.id.to_string(), rule.to_owned())
        })
        .collect()
}

#[test]
fn every_claim_names_the_rule_that_decided_it() {
    let lib = "mod m;\nuse m::charge as bill;\nuse std::fmt;\nuse self::gone;\n\
               fn helper() {}\n\
               fn run() {\n    helper();\n    bill();\n    crate::m::charge();\n    self::helper();\n    m::charge();\n    x.f();\n    std::mem::drop(1);\n    nothere();\n}\n\
               struct S;\nimpl S {\n    fn a() { Self::b(); }\n    fn b() {}\n}\n";
    let built = run(&[
        ("src/lib.rs", lib),
        (
            "src/m.rs",
            "pub fn charge() {}\npub fn up() {\n    super::helper();\n}\n",
        ),
    ]);
    let got = rules(&built, "src/lib.rs");
    let in_m = rules(&built, "src/m.rs");
    assert!(
        in_m.contains(&("src/lib.rs::helper".to_owned(), "module_path".to_owned())),
        "{in_m:?}"
    );
    let rule_of = |to: &str, rule: &str| {
        assert!(
            got.iter().any(|(t, r)| t == to && r == rule),
            "{to} {rule} in {got:?}"
        );
    };
    rule_of("src/lib.rs::S::a", "define");
    rule_of("src/m.rs", "import");
    rule_of("std::fmt", "external_path");
    rule_of("self::gone", "unknown_name");
    rule_of("src/lib.rs::helper", "same_module");
    rule_of("src/m.rs::charge", "use_alias");
    rule_of("src/m.rs::charge", "crate_path");
    rule_of("src/m.rs::charge", "module_path");
    rule_of("src/lib.rs::helper", "module_path");
    rule_of("src/lib.rs::S::b", "self_type");
    rule_of("f", "unknown_name");
    rule_of("std::mem::drop", "external_path");
    rule_of("nothere", "unknown_name");
    assert_eq!(got.len(), got.iter().filter(|(_, r)| !r.is_empty()).count());
}

#[test]
fn two_rules_that_reach_the_same_edge_on_one_line_both_stay() {
    let built = run(&[(
        "src/lib.rs",
        "fn helper() {}\nfn run() { helper(); self::helper(); }\n",
    )]);
    let mut got: Vec<String> = rules(&built, "src/lib.rs")
        .into_iter()
        .filter(|(to, rule)| to == "src/lib.rs::helper" && rule != "define")
        .map(|(_, rule)| rule)
        .collect();
    got.sort();
    assert_eq!(got, ["module_path", "same_module"]);
}

#[test]
fn the_method_carries_the_grammar_version_and_stays_a_valid_contract_method() {
    let built = run(&[("src/lib.rs", "fn a() { b(); }\nfn b() {}\n")]);
    let method = built.claims["src/lib.rs"][0].method.as_ref().unwrap();
    assert_eq!(
        method.as_str().split(':').next(),
        Some("tree-sitter/rust@0.24.2")
    );
}

#[test]
fn changing_the_grammar_config_or_depth_version_reuses_nothing() {
    let base = Config::default();
    let mut cache = ParseCache::default();
    let files = [("src/lib.rs", "fn a() {}\n"), ("src/b.rs", "fn b() {}\n")];
    let tree = tree_at(REV, &files);
    assert_eq!(build(&tree, &base, &mut cache).report.reused, 0);
    assert_eq!(build(&tree, &base, &mut cache).report.reused, 2);

    let mut grammar = base.clone();
    grammar.grammar_version.push_str("+next");
    let mut config = base.clone();
    config.config_version += 1;
    let mut depth = base.clone();
    depth.limits.max_depth -= 1;
    for changed in [grammar, config, depth] {
        let report = build(&tree, &changed, &mut cache).report;
        assert_eq!((report.parsed, report.reused), (2, 0));
    }
}

fn events(built: &Build, path: &str) -> Vec<String> {
    lines(built, path)
        .into_iter()
        .filter(|l| l.starts_with("publishes") || l.starts_with("subscribes"))
        .collect()
}

#[test]
fn a_publish_with_a_literal_name_is_an_inferred_edge_to_an_event_node() {
    let built = run(&[(
        "src/lib.rs",
        "fn a(bus: Bus) {\n    bus.publish(\"order.created\");\n    events::emit(\"order.paid\", 1);\n}\n",
    )]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "publishes symbol:src/lib.rs::a -> event:event:order.created Inferred 2-2",
            "publishes symbol:src/lib.rs::a -> event:event:order.paid Inferred 3-3",
        ]
    );
    let claim = built.claims["src/lib.rs"]
        .iter()
        .find(|c| c.relation_type.as_str() == "publishes")
        .unwrap();
    assert!(claim.confidence > 0.0 && claim.confidence < 1.0);
    assert_eq!(
        claim.method.as_ref().unwrap().as_str(),
        "tree-sitter/rust@0.24.2:event_literal"
    );
    // The call itself is still a call.
    assert!(has(
        &built,
        "src/lib.rs",
        "calls symbol:src/lib.rs::a -> name:publish Unknown 2-2"
    ));
}

#[test]
fn a_subscribe_is_an_inferred_edge_and_a_top_level_call_comes_from_the_file() {
    let built = run(&[(
        "src/lib.rs",
        "impl S {\n    fn start(&self) {\n        self.bus.subscribe(\"order.created\", handle);\n    }\n}\nstatic X: () = on(r#\"raw \"name\"\"#, h);\n",
    )]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "subscribes file:src/lib.rs -> event:event:raw \"name\" Inferred 6-6",
            "subscribes symbol:src/lib.rs::S::start -> event:event:order.created Inferred 3-3",
        ]
    );
}

#[test]
fn a_name_that_is_not_a_plain_literal_is_an_unknown_edge() {
    let source = "fn a(n: &str) {\n    bus.publish(n);\n    bus.publish(&format!(\"x{}\", 1));\n    bus.publish(\"a\\nb\");\n    bus.publish(\"\");\n    bus.publish(concat!(\"a\", \"b\"));\n    events::emit(NAME);\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "publishes symbol:src/lib.rs::a -> name:events::emit Unknown 7-7",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 2-2",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 3-3",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 4-4",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 5-5",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 6-6",
        ]
    );
    for claim in built.claims["src/lib.rs"]
        .iter()
        .filter(|c| c.relation_type.as_str() == "publishes")
    {
        assert_eq!(claim.confidence, 0.0);
        assert!(
            claim
                .method
                .as_ref()
                .unwrap()
                .as_str()
                .ends_with(":event_dynamic")
        );
    }
}

#[test]
fn a_literal_that_is_too_long_or_has_control_characters_is_not_an_id() {
    let long = "x".repeat(300);
    let source = format!(
        "fn a() {{\n    bus.publish(\"{long}\");\n    bus.publish(\"a\u{1}b\");\n    bus.publish(\"{}\");\n}}\n",
        "y".repeat(256)
    );
    let built = run(&[("src/lib.rs", &source)]);
    let got = events(&built, "src/lib.rs");
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[0].contains("-> event:event:yyyy"), "{got:?}");
    assert!(got[1].contains("-> name:publish Unknown 2-2"), "{got:?}");
    assert!(got[2].contains("-> name:publish Unknown 3-3"), "{got:?}");
}

#[test]
fn macro_bodies_and_other_method_names_give_no_event_edges() {
    let source = "fn a() {\n    println!(\"{:?}\", bus.publish(\"x\"));\n    let v = vec![bus.emit(\"y\")];\n    bus.send(\"z\");\n    bus.listen(\"w\");\n    Publish(\"q\");\n    bus.publish();\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(events(&built, "src/lib.rs"), Vec::<String>::new());
}

#[test]
fn an_event_name_in_a_closure_belongs_to_the_enclosing_symbol() {
    let built = run(&[(
        "src/lib.rs",
        "fn a() {\n    let f = || bus.publish(\"x\");\n}\n",
    )]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        ["publishes symbol:src/lib.rs::a -> event:event:x Inferred 2-2"]
    );
}

#[test]
fn a_cache_from_before_event_detection_is_not_reused() {
    let files = [("src/lib.rs", "fn a() { bus.publish(\"x\"); }\n")];
    let tree = tree_at(REV, &files);
    let old = Config {
        config_version: 9,
        ..Config::default()
    };
    let mut cache = ParseCache::default();
    assert_eq!(build(&tree, &old, &mut cache).report.parsed, 1);
    let report = build(&tree, &Config::default(), &mut cache).report;
    assert_eq!((report.parsed, report.reused), (1, 0));
}

#[test]
fn a_name_with_an_invisible_format_character_is_not_an_id() {
    // U+202E reverses the text that follows it; U+200B and U+FEFF are invisible.
    let source = "fn a() {\n    bus.publish(\"ok\u{202e}gnp\");\n    bus.publish(\"a\u{200b}b\");\n    bus.publish(\"\u{feff}c\");\n    bus.publish(\"fine\");\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    let got = events(&built, "src/lib.rs");
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(got[0].contains("-> event:event:fine"), "{got:?}");
    assert!(
        got[1..]
            .iter()
            .all(|l| l.contains("-> name:publish Unknown"))
    );
}

#[test]
fn a_raw_string_with_a_backslash_is_not_a_plain_literal() {
    let source = "fn a() {\n    bus.publish(r\"a\\nb\");\n    bus.publish(r\"a.b\");\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "publishes symbol:src/lib.rs::a -> event:event:a.b Inferred 3-3",
            "publishes symbol:src/lib.rs::a -> name:publish Unknown 2-2",
        ]
    );
}

#[test]
fn a_callee_that_is_a_local_binding_or_a_crate_function_is_no_event_call() {
    let source = "fn emit(name: &str) {}\nfn local(publish: F) {\n    let on = |s| s;\n    publish(\"a\");\n    on(\"b\");\n}\nfn shadow() {\n    let emit = 1;\n    emit(\"c\");\n}\nfn real() {\n    emit(\"d\");\n    crate::emit(\"e\");\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(events(&built, "src/lib.rs"), Vec::<String>::new());
    // A name this crate does not define is still an event call.
    let other = run(&[("src/lib.rs", "fn real() {\n    emit(\"d\");\n}\n")]);
    assert_eq!(
        events(&other, "src/lib.rs"),
        ["publishes symbol:src/lib.rs::real -> event:event:d Inferred 2-2"]
    );
}

#[test]
fn on_with_a_name_that_is_not_a_literal_gives_no_claim_at_all() {
    let source =
        "fn a(n: &str) {\n    bus.on(n, h);\n    bus.on(\"x\", h);\n    bus.subscribe(n, h);\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "subscribes symbol:src/lib.rs::a -> event:event:x Inferred 3-3",
            "subscribes symbol:src/lib.rs::a -> name:subscribe Unknown 4-4",
        ]
    );
}

#[test]
fn a_statement_macro_in_the_function_does_not_hide_an_event_call() {
    let source = "fn a() {\n    println!(\"start\");\n    events::emit(\"order.created\");\n    emit(\"order.paid\");\n}\n";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        [
            "publishes symbol:src/lib.rs::a -> event:event:order.created Inferred 3-3",
            "publishes symbol:src/lib.rs::a -> event:event:order.paid Inferred 4-4",
        ]
    );
}
