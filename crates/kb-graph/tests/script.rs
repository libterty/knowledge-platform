//! JavaScript and TypeScript in `kb_graph::build`, on synthetic trees (#150). Every source text
//! here is made up.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, MAX_RELATIONS_PER_ITEM, Object};
use kb_graph::{Build, CacheKey, Config, Language, ParseCache, SourceFile, Tree, build};
use serde_json::json;
use std::time::Duration;

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REV2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn tree_at(revision: &str, files: &[(&str, &str)]) -> Tree {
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

fn run(files: &[(&str, &str)]) -> Build {
    build(
        &tree_at(REV, files),
        &Config::default(),
        &mut ParseCache::default(),
    )
}

/// `type from -> to resolution lines` of the claims of `path` whose type is in `types`.
fn claims(build: &Build, path: &str, types: &[&str]) -> Vec<String> {
    build.claims[path]
        .iter()
        .filter(|c| types.contains(&c.relation_type.as_str()))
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

fn calls(build: &Build, path: &str) -> Vec<String> {
    claims(build, path, &["calls"])
}

fn events(build: &Build, path: &str) -> Vec<String> {
    claims(build, path, &["publishes", "subscribes"])
}

fn methods(build: &Build, path: &str, types: &[&str]) -> Vec<String> {
    build.claims[path]
        .iter()
        .filter(|c| types.contains(&c.relation_type.as_str()))
        .map(|c| c.method.as_ref().unwrap().as_str().to_owned())
        .collect()
}

#[test]
fn definitions_cover_functions_classes_methods_and_types_with_one_based_spans() {
    let source = "/** Charges. */\nexport function charge(): void {\n}\nconst pay = (x: number) => x;\nexport const refund = async () => {};\nclass Invoice {\n  total(): number { return 1; }\n  static make() {}\n  hook = () => {};\n  plain = 3;\n}\nenum Kind { A }\ninterface Shape { a: string }\ntype Id = string;\nconst value = 5;\n";
    let built = run(&[("src/a.ts", source)]);
    assert_eq!(
        claims(&built, "src/a.ts", &["defines"]),
        [
            "defines file:src/a.ts -> symbol:src/a.ts::Id Resolved 14-14",
            "defines file:src/a.ts -> symbol:src/a.ts::Invoice Resolved 6-11",
            "defines file:src/a.ts -> symbol:src/a.ts::Invoice::hook Resolved 9-9",
            "defines file:src/a.ts -> symbol:src/a.ts::Invoice::make Resolved 8-8",
            "defines file:src/a.ts -> symbol:src/a.ts::Invoice::total Resolved 7-7",
            "defines file:src/a.ts -> symbol:src/a.ts::Kind Resolved 12-12",
            "defines file:src/a.ts -> symbol:src/a.ts::Shape Resolved 13-13",
            "defines file:src/a.ts -> symbol:src/a.ts::charge Resolved 2-3",
            "defines file:src/a.ts -> symbol:src/a.ts::pay Resolved 4-4",
            "defines file:src/a.ts -> symbol:src/a.ts::refund Resolved 5-5",
        ]
    );
    let shape = &built.shapes["src/a.ts"];
    let charge = shape
        .symbols
        .iter()
        .find(|s| s.symbol.ends_with("::charge"))
        .unwrap();
    // The doc comment above belongs to the function.
    assert_eq!((charge.range.start, charge.range.end), (1, 3));
}

#[test]
fn every_extension_is_read_and_jsx_goes_through_the_tsx_grammar() {
    let built = run(&[
        ("a.js", "function f() {}\n"),
        ("b.mjs", "export function f() {}\n"),
        ("c.cjs", "function f() {}\n"),
        ("d.ts", "function f(): void {}\n"),
        ("e.tsx", "const f = () => <div />;\n"),
        ("f.jsx", "const f = () => <div />;\n"),
        ("g.js", "const f = () => <div />;\n"),
    ]);
    assert!(built.report.parse_errors.is_empty(), "{:?}", built.report);
    assert_eq!(built.claims.len(), 7);
    // Equal bytes under one parser are one parse: `a.js` and `c.cjs`, `e.tsx` and `f.jsx`.
    assert_eq!((built.report.parsed, built.report.reused), (5, 2));
}

#[test]
fn a_call_of_a_function_in_the_same_file_resolves_and_member_calls_stay_unknown() {
    let source = "function a() {\n  b();\n  this.b();\n  obj.b();\n  setTimeout(b, 1);\n}\nfunction b() {}\nclass C {\n  m() { b(); this.n(); }\n  n() {}\n}\nb();\n";
    let built = run(&[("src/a.ts", source)]);
    assert_eq!(
        calls(&built, "src/a.ts"),
        [
            "calls file:src/a.ts -> symbol:src/a.ts::b Resolved 12-12",
            "calls symbol:src/a.ts::C::m -> name:n Unknown 9-9",
            "calls symbol:src/a.ts::C::m -> symbol:src/a.ts::b Resolved 9-9",
            "calls symbol:src/a.ts::a -> name:b Unknown 3-3",
            "calls symbol:src/a.ts::a -> name:b Unknown 4-4",
            "calls symbol:src/a.ts::a -> name:setTimeout Unknown 5-5",
            "calls symbol:src/a.ts::a -> symbol:src/a.ts::b Resolved 2-2",
        ]
    );
}

#[test]
fn a_name_that_code_rebinds_is_not_followed() {
    let source = "function f() {}\nfunction g(f) { f(); }\nfunction h() { const f = () => 1; f(); }\nfunction i() { try {} catch (f) { f(); } }\nfunction j() { for (const f of list) { f(); } }\nfunction k() { const { f } = obj; f(); }\nfunction l() { function f() {} f(); }\nfunction m() { f(); }\nconst n = () => (f) => f();\n";
    let built = run(&[("a.js", source)]);
    let got = calls(&built, "a.js");
    let resolved: Vec<&String> = got.iter().filter(|l| l.contains("Resolved")).collect();
    assert_eq!(
        resolved,
        ["calls symbol:a.js::m -> symbol:a.js::f Resolved 8-8"]
    );
    assert_eq!(got.len(), 8);
}

#[test]
fn a_function_that_is_assigned_or_declared_twice_is_not_followed() {
    let assigned = "function f() {}\nfunction g() { f = other; }\nfunction h() { f(); }\n";
    let twice = "function f() {}\nfunction f() {}\nfunction h() { f(); }\n";
    let value = "function f() {}\nvar f = 1;\nfunction h() { f(); }\n";
    for source in [assigned, twice, value] {
        let built = run(&[("a.js", source)]);
        assert!(
            !calls(&built, "a.js").iter().any(|l| l.contains("Resolved")),
            "{source}"
        );
    }
}

#[test]
fn a_nested_declaration_in_a_block_is_not_a_definition() {
    let source = "if (x) {\n  function f() {}\n  f();\n}\nf();\n";
    let built = run(&[("a.js", source)]);
    assert!(claims(&built, "a.js", &["defines"]).is_empty());
    assert!(!calls(&built, "a.js").iter().any(|l| l.contains("Resolved")));
}

const BILLING: &str = "export function charge() {}\nfunction hidden() {}\nexport { hidden as shown };\nexport default function main() {}\nexport const refund = () => {};\nexport class Acme {}\n";

#[test]
fn an_imported_function_resolves_through_the_exporting_file() {
    let app = "import { charge, shown as s, refund } from './billing';\nimport run from './billing';\nimport * as bill from './billing.ts';\nimport { Acme, missing } from './billing';\nfunction go() {\n  charge();\n  s();\n  refund();\n  run();\n  bill.charge();\n  bill.nothing();\n  Acme();\n  missing();\n}\n";
    let built = run(&[("src/billing.ts", BILLING), ("src/app.ts", app)]);
    assert_eq!(
        calls(&built, "src/app.ts"),
        [
            "calls symbol:src/app.ts::go -> name:Acme Unknown 12-12",
            "calls symbol:src/app.ts::go -> name:missing Unknown 13-13",
            "calls symbol:src/app.ts::go -> name:nothing Unknown 11-11",
            "calls symbol:src/app.ts::go -> symbol:src/billing.ts::charge Resolved 6-6",
            "calls symbol:src/app.ts::go -> symbol:src/billing.ts::charge Resolved 10-10",
            "calls symbol:src/app.ts::go -> symbol:src/billing.ts::hidden Resolved 7-7",
            "calls symbol:src/app.ts::go -> symbol:src/billing.ts::main Resolved 9-9",
            "calls symbol:src/app.ts::go -> symbol:src/billing.ts::refund Resolved 8-8",
        ]
    );
    assert_eq!(
        claims(&built, "src/app.ts", &["imports"]),
        [
            "imports file:src/app.ts -> module:src/billing.ts Resolved 1-1",
            "imports file:src/app.ts -> module:src/billing.ts Resolved 2-2",
            "imports file:src/app.ts -> module:src/billing.ts Resolved 3-3",
            "imports file:src/app.ts -> module:src/billing.ts Resolved 4-4",
        ]
    );
}

#[test]
fn a_function_that_the_file_does_not_export_is_not_reachable() {
    let lib = "function secret() {}\nexport function open() {}\nmodule.exports = { secret };\n";
    let app = "import { secret } from './lib';\nsecret();\n";
    let built = run(&[("lib.js", lib), ("app.js", app)]);
    assert_eq!(
        calls(&built, "app.js"),
        ["calls file:app.js -> name:secret Unknown 2-2"]
    );
}

#[test]
fn a_function_exported_by_a_file_that_also_reassigns_it_is_not_reachable() {
    let lib = "export function f() {}\nfunction g() { f = 1; }\n";
    let app = "import { f } from './lib';\nf();\n";
    let built = run(&[("lib.js", lib), ("app.js", app)]);
    assert_eq!(
        calls(&built, "app.js"),
        ["calls file:app.js -> name:f Unknown 2-2"]
    );
}

#[test]
fn a_re_export_is_not_followed() {
    let built = run(&[
        ("a.ts", "export function f() {}\n"),
        (
            "index.ts",
            "export { f } from './a';\nexport * from './a';\n",
        ),
        ("app.ts", "import { f } from './index';\nf();\n"),
    ]);
    assert_eq!(
        calls(&built, "app.ts"),
        ["calls file:app.ts -> name:f Unknown 2-2"]
    );
    assert_eq!(
        claims(&built, "index.ts", &["imports"]),
        [
            "imports file:index.ts -> module:a.ts Resolved 1-1",
            "imports file:index.ts -> module:a.ts Resolved 2-2",
        ]
    );
}

#[test]
fn specifiers_find_files_by_extension_index_and_the_typescript_js_convention() {
    let built = run(&[
        ("src/util/index.ts", "export function u() {}\n"),
        ("src/a.tsx", "export function a() {}\n"),
        ("src/b.ts", "export function b() {}\n"),
        ("src/c.js", "export function c() {}\n"),
        ("src/d.ts", "export function d() {}\n"),
        ("src/d.js", "export function d() {}\n"),
        (
            "src/main.ts",
            "import { u } from './util';\nimport { a } from './a';\nimport { b } from './b.js';\nimport { c } from './c.js';\nimport { d } from './d';\nimport { e } from '../nowhere';\nimport { f } from './nope';\nimport React from 'react';\nimport 'node:fs';\n",
        ),
    ]);
    assert_eq!(
        claims(&built, "src/main.ts", &["imports"]),
        [
            "imports file:src/main.ts -> external:node:fs Unknown 9-9",
            "imports file:src/main.ts -> external:react Unknown 8-8",
            "imports file:src/main.ts -> module:src/a.tsx Resolved 2-2",
            "imports file:src/main.ts -> module:src/b.ts Resolved 3-3",
            "imports file:src/main.ts -> module:src/c.js Resolved 4-4",
            "imports file:src/main.ts -> module:src/util/index.ts Resolved 1-1",
            "imports file:src/main.ts -> name:../nowhere Unknown 6-6",
            "imports file:src/main.ts -> name:./d Unknown 5-5",
            "imports file:src/main.ts -> name:./nope Unknown 7-7",
        ]
    );
}

#[test]
fn a_call_of_an_external_import_is_unknown_with_the_package_in_its_path() {
    let app = "import { debounce } from 'lodash';\nimport * as fs from 'node:fs';\nimport d from 'dep';\ndebounce();\nfs.readFile();\nd();\n";
    let built = run(&[("app.js", app)]);
    assert_eq!(
        calls(&built, "app.js"),
        [
            "calls file:app.js -> external:dep::default Unknown 6-6",
            "calls file:app.js -> external:lodash::debounce Unknown 4-4",
            "calls file:app.js -> external:node:fs::readFile Unknown 5-5",
        ]
    );
}

#[test]
fn a_name_imported_twice_or_also_defined_is_not_followed() {
    let lib = "export function f() {}\n";
    let two = "import { f } from './lib';\nimport { f } from './lib';\nf();\n";
    let both = "import { f } from './lib';\nfunction f() {}\nf();\n";
    for source in [two, both] {
        let built = run(&[("lib.js", lib), ("app.ts", source)]);
        assert!(
            !calls(&built, "app.ts")
                .iter()
                .any(|l| l.contains("Resolved")),
            "{source}"
        );
    }
}

#[test]
fn require_and_dynamic_import_with_a_literal_are_imports_with_nothing_bound() {
    let app = "const lib = require('./lib');\nasync function go() { await import('./lib'); require(name); }\n";
    let built = run(&[("lib.js", "module.exports = {};\n"), ("app.js", app)]);
    assert_eq!(
        claims(&built, "app.js", &["imports"]),
        [
            "imports file:app.js -> module:lib.js Resolved 1-1",
            "imports file:app.js -> module:lib.js Resolved 2-2",
        ]
    );
    assert_eq!(
        calls(&built, "app.js"),
        ["calls symbol:app.js::go -> name:require Unknown 2-2"]
    );
}

#[test]
fn a_literal_event_name_gives_an_inferred_edge_to_an_event_node() {
    let source = "function start(bus: Bus) {\n  bus.emit('order.created', 1);\n  bus.on(\"order.paid\", handle);\n  bus.once(`order.done`, handle);\n  bus.publish('a').subscribe('b');\n}\nemitter.on('top.level', () => {});\n";
    let built = run(&[("src/a.ts", source)]);
    assert_eq!(
        events(&built, "src/a.ts"),
        [
            "publishes symbol:src/a.ts::start -> event:event:a Inferred 5-5",
            "publishes symbol:src/a.ts::start -> event:event:order.created Inferred 2-2",
            "subscribes file:src/a.ts -> event:event:top.level Inferred 7-7",
            "subscribes symbol:src/a.ts::start -> event:event:b Inferred 5-5",
            "subscribes symbol:src/a.ts::start -> event:event:order.done Inferred 4-4",
            "subscribes symbol:src/a.ts::start -> event:event:order.paid Inferred 3-3",
        ]
    );
    let claim = built.claims["src/a.ts"]
        .iter()
        .find(|c| c.relation_type.as_str() == "publishes")
        .unwrap();
    assert!(claim.confidence > 0.0 && claim.confidence < 1.0);
    assert_eq!(
        claim.method.as_ref().unwrap().as_str(),
        "tree-sitter/typescript@0.23.2:event_literal"
    );
}

#[test]
fn an_event_name_that_is_not_a_plain_literal_is_unknown_and_on_gives_nothing() {
    let source = "function f(bus, name) {\n  bus.emit(name);\n  bus.emit(`a.${name}`);\n  bus.emit('a\\nb');\n  bus.on(name, h);\n  bus.once(name, h);\n  bus.emit();\n  bus.subscribe(...args);\n}\n";
    let built = run(&[("a.js", source)]);
    assert_eq!(
        events(&built, "a.js"),
        [
            "publishes symbol:a.js::f -> name:emit Unknown 2-2",
            "publishes symbol:a.js::f -> name:emit Unknown 3-3",
            "publishes symbol:a.js::f -> name:emit Unknown 4-4",
            "subscribes symbol:a.js::f -> name:subscribe Unknown 8-8",
        ]
    );
}

#[test]
fn an_event_call_of_a_function_of_the_tree_or_a_local_binding_is_no_event() {
    let bus = "export function emit(name) {}\n";
    let app = "import { emit } from './bus';\nfunction f(on) {\n  emit('a');\n  on('b');\n}\nfunction g(emit) {\n  emit('c');\n}\nfunction h() {\n  const publish = make();\n  publish('d');\n}\nimport { emit as send } from 'elsewhere';\nsend('e');\n";
    let built = run(&[("bus.js", bus), ("app.js", app)]);
    assert!(
        events(&built, "app.js").is_empty(),
        "{:?}",
        events(&built, "app.js")
    );
}

#[test]
fn a_rust_publisher_and_a_typescript_subscriber_meet_at_one_event_node() {
    let built = run(&[
        (
            "src/lib.rs",
            "fn pay(bus: Bus) {\n    bus.publish(\"order.paid\");\n}\n",
        ),
        (
            "web/src/listener.ts",
            "export function wire(bus: Bus) {\n  bus.on('order.paid', () => {});\n}\n",
        ),
    ]);
    let rust = events(&built, "src/lib.rs");
    let script = events(&built, "web/src/listener.ts");
    assert_eq!(
        rust,
        ["publishes symbol:src/lib.rs::pay -> event:event:order.paid Inferred 2-2"]
    );
    assert_eq!(
        script,
        ["subscribes symbol:web/src/listener.ts::wire -> event:event:order.paid Inferred 2-2"]
    );
}

#[test]
fn test_blocks_and_test_files_are_shaped_as_tests() {
    let source = "import { f } from './f';\ndescribe('f', () => {\n  it('works', () => {\n    f();\n  });\n});\ntest('top', () => {});\nfunction helper() {}\n";
    let built = run(&[
        ("src/f.test.ts", source),
        ("src/f.ts", "export function f() {}\n"),
    ]);
    let tests: Vec<(u32, u32)> = built.shapes["src/f.test.ts"]
        .tests
        .iter()
        .map(|r| (r.start, r.end))
        .collect();
    assert_eq!(tests, [(2, 6), (7, 7)]);
    assert!(
        calls(&built, "src/f.test.ts")
            .contains(&"calls file:src/f.test.ts -> symbol:src/f.ts::f Resolved 4-4".to_owned())
    );
}

#[test]
fn the_method_names_the_grammar_of_the_language_of_the_file() {
    let source = "function a() { b(); }\nfunction b() {}\n";
    let built = run(&[
        ("a.js", source),
        ("b.ts", source),
        ("c.tsx", source),
        ("d.jsx", source),
        ("e.mjs", source),
    ]);
    let first = |path: &str| methods(&built, path, &["calls"])[0].clone();
    assert_eq!(first("a.js"), "tree-sitter/javascript@0.25.0:same_module");
    assert_eq!(first("e.mjs"), "tree-sitter/javascript@0.25.0:same_module");
    assert_eq!(first("b.ts"), "tree-sitter/typescript@0.23.2:same_module");
    assert_eq!(first("c.tsx"), "tree-sitter/typescript@0.23.2:same_module");
    assert_eq!(first("d.jsx"), "tree-sitter/typescript@0.23.2:same_module");
}

fn file_object(path: &str) -> Object {
    serde_json::from_value(json!({"type": "file", "native_id": path, "revision": REV})).unwrap()
}

#[test]
fn every_claim_passes_the_contract_rules_for_its_file() {
    let built = run(&MIXED);
    assert!(built.claims.len() >= 4);
    for (path, found) in &built.claims {
        for claim in found {
            claim.validate(&file_object(path)).unwrap();
            assert_eq!(claim.location.as_ref().unwrap().path.as_str(), path);
        }
    }
}

#[test]
fn a_syntax_error_gives_no_claims_and_is_reported_by_path_and_reason_only() {
    let built = run(&[
        ("a.ts", "function secret_marker( {\n"),
        ("b.js", "function ok() {}\n"),
        ("c.tsx", "const x = <div>;\n"),
    ]);
    for path in ["a.ts", "c.tsx"] {
        assert!(!built.claims.contains_key(path));
        assert!(
            built
                .report
                .parse_errors
                .iter()
                .any(|e| e.path == path && e.reason.as_str() == "syntax")
        );
    }
    assert!(built.claims.contains_key("b.js"));
    assert!(!format!("{:?}", built.report).contains("secret_marker"));
}

#[test]
fn a_parse_that_runs_out_of_time_or_is_too_deep_gives_no_claims() {
    let source = "function f() {}\n".repeat(5000);
    let mut slow = Config::default();
    slow.limits.parse_timeout = Duration::ZERO;
    let built = build(
        &tree_at(REV, &[("a.ts", &source)]),
        &slow,
        &mut ParseCache::default(),
    );
    assert!(
        built
            .report
            .parse_errors
            .iter()
            .any(|e| e.reason.as_str() == "timeout")
    );
    let mut shallow = Config::default();
    shallow.limits.max_depth = 4;
    let built = build(
        &tree_at(REV, &[("a.js", "function f() { if (x) { g(); } }\n")]),
        &shallow,
        &mut ParseCache::default(),
    );
    assert!(
        built
            .report
            .parse_errors
            .iter()
            .any(|e| e.reason.as_str() == "too_deep")
    );
}

#[test]
fn an_oversize_file_is_skipped_and_a_file_with_too_many_claims_is_an_overflow_gap() {
    let big = format!("// {}\nfunction f() {{}}\n", "x".repeat(MAX_CONTENT_BYTES));
    let many = "function f() {}\n".repeat(MAX_RELATIONS_PER_ITEM + 1);
    let built = run(&[("big.ts", &big), ("many.js", &many)]);
    assert_eq!(built.report.skipped_too_large, ["big.ts"]);
    assert_eq!(built.report.overflow, ["many.js"]);
    assert!(built.claims.is_empty());
}

#[test]
fn the_facts_of_a_file_do_not_grow_with_the_length_of_the_name_of_its_function() {
    let size = |name: &str| {
        let calls: String = (0..3000).map(|i| format!("  c{i}();\n")).collect();
        let source = format!("function {name}() {{\n{calls}}}\n");
        let mut cache = ParseCache::default();
        let built = build(
            &tree_at(REV, &[("a.ts", &source)]),
            &Config::default(),
            &mut cache,
        );
        assert_eq!(built.report.parsed, 1);
        let key = CacheKey::of_file(
            &SourceFile {
                path: "a.ts".into(),
                bytes: source.as_bytes().to_vec(),
            },
            &Config::default(),
        )
        .unwrap();
        cache.encode(&key).unwrap().len()
    };
    let (short, long) = (size("f"), size(&"n".repeat(200)));
    assert!(long - short < 2_000, "{short} {long}");
}

#[test]
fn the_cache_is_partitioned_by_language_and_grammar() {
    let source = "function a() {}\n";
    let config = Config::default();
    let key = |path: &str| {
        CacheKey::of_file(
            &SourceFile {
                path: path.into(),
                bytes: source.as_bytes().to_vec(),
            },
            &config,
        )
        .unwrap()
    };
    // The same bytes under four parsers are four entries; `.jsx` and `.tsx` share one parser.
    assert_ne!(key("a.js"), key("a.ts"));
    assert_ne!(key("a.ts"), key("a.tsx"));
    assert_ne!(key("a.js"), key("a.rs"));
    assert_eq!(key("a.tsx"), key("b.jsx"));
    assert_eq!(key("a.js"), key("b.mjs"));
    assert_ne!(key("a.js").file_stem(), key("a.ts").file_stem());
    assert_eq!(Language::of("a.tsx"), Some(Language::Tsx));
    assert_eq!(Language::of("a.txt"), None);

    let mut cache = ParseCache::default();
    let tree = tree_at(
        REV,
        &[("a.js", source), ("a.ts", source), ("a.tsx", source)],
    );
    assert_eq!(build(&tree, &config, &mut cache).report.parsed, 3);
    assert_eq!(build(&tree, &config, &mut cache).report.reused, 3);
    let mut next = config.clone();
    next.config_version += 1;
    assert_eq!(build(&tree, &next, &mut cache).report.reused, 0);
}

const MIXED: [(&str, &str); 6] = [
    (
        "src/lib.rs",
        "mod billing;\npub fn pay(bus: Bus) {\n    billing::charge();\n    bus.publish(\"order.paid\");\n}\n",
    ),
    ("src/billing.rs", "pub fn charge() {}\n"),
    (
        "web/src/ui.ts",
        "import { render } from './render';\nexport function boot(bus: Bus) {\n  bus.on('order.paid', render);\n  render();\n}\n",
    ),
    ("web/src/render.ts", "export function render() {}\n"),
    (
        "web/src/legacy.js",
        "const { boot } = require('./ui');\nfunction start() { boot(); }\n",
    ),
    ("schema/order.schema.json", "{\"$id\": \"order\"}"),
];

fn tree_for(files: &[(&str, &str)], revision: &str) -> Tree {
    tree_at(revision, files)
}

#[test]
fn an_incremental_build_equals_a_full_build_over_rust_and_typescript() {
    let config = Config::default();
    let mut warm = ParseCache::default();
    let first = build(&tree_for(&MIXED, REV), &config, &mut warm);
    assert_eq!(first.report.parsed, 6);

    // Next commit: one TypeScript file changes, one is renamed, one is deleted, one is added.
    let next: Vec<(&str, &str)> = vec![
        MIXED[0],
        MIXED[1],
        (
            "web/src/ui.ts",
            "import { render } from './view';\nexport function boot(bus: Bus) {\n  bus.on('order.paid', render);\n  render();\n}\n",
        ),
        ("web/src/view.ts", "export function render() {}\n"),
        ("web/src/extra.tsx", "export const Extra = () => <b />;\n"),
        MIXED[5],
    ];
    let incremental = build(&tree_for(&next, REV2), &config, &mut warm);
    let full = build(&tree_for(&next, REV2), &config, &mut ParseCache::default());
    assert_eq!(
        serde_json::to_string(&incremental.claims).unwrap(),
        serde_json::to_string(&full.claims).unwrap()
    );
    assert_eq!(incremental.claims, full.claims);
    assert_eq!(incremental.shapes, full.shapes);
    // Only the files whose bytes are new were parsed: ui.ts, view.ts (same bytes as render.ts
    // before, so a hit) and extra.tsx.
    assert_eq!(
        (incremental.report.parsed, incremental.report.reused),
        (2, 4)
    );
    assert_eq!((full.report.parsed, full.report.reused), (6, 0));
    // The moved function is followed at its new place; nothing points at the old one.
    assert!(
        calls(&incremental, "web/src/ui.ts").contains(
            &"calls symbol:web/src/ui.ts::boot -> symbol:web/src/view.ts::render Resolved 4-4"
                .to_owned()
        )
    );
}

#[test]
fn the_same_literal_event_meets_across_the_languages_of_a_mixed_tree() {
    let built = run(&MIXED);
    let publishes = events(&built, "src/lib.rs");
    let subscribes = events(&built, "web/src/ui.ts");
    assert_eq!(
        publishes,
        ["publishes symbol:src/lib.rs::pay -> event:event:order.paid Inferred 4-4"]
    );
    assert_eq!(
        subscribes,
        ["subscribes symbol:web/src/ui.ts::boot -> event:event:order.paid Inferred 3-3"]
    );
    assert_eq!(
        calls(&built, "web/src/legacy.js"),
        ["calls symbol:web/src/legacy.js::start -> name:boot Unknown 2-2"]
    );
}

#[test]
fn reordering_the_files_gives_the_same_json() {
    let first = serde_json::to_string(&run(&MIXED).claims).unwrap();
    let mut reversed = MIXED;
    reversed.reverse();
    assert_eq!(
        first,
        serde_json::to_string(&run(&reversed).claims).unwrap()
    );
}

fn no_resolved_call(built: &Build, path: &str) {
    assert!(
        !calls(built, path).iter().any(|l| l.contains("Resolved")),
        "{:?}",
        calls(built, path)
    );
}

#[test]
fn a_for_loop_or_parenthesised_target_without_a_declaration_assigns_the_name() {
    for body in [
        "for (f of xs) {}",
        "for (f in xs) {}",
        "(f) = g;",
        "(f)++;",
        "[f] = xs;",
    ] {
        let source = format!("function f() {{}}\nfunction g() {{ {body} }}\nf();\n");
        let built = run(&[("a.js", &source)]);
        no_resolved_call(&built, "a.js");
        // A declaring loop binds a new name and leaves the outer one alone.
        let declared = "function f() {}\nfunction g() { for (const f of xs) {} }\nf();\n";
        let built = run(&[("a.js", declared)]);
        assert!(calls(&built, "a.js").iter().any(|l| l.contains("Resolved")));
    }
    let lib = "export function f() {}\nfunction g() { for (f of xs) {} }\n";
    let built = run(&[
        ("lib.js", lib),
        ("app.js", "import { f } from './lib';\nf();\n"),
    ]);
    no_resolved_call(&built, "app.js");
}

#[test]
fn a_specifier_that_names_a_directory_only_reaches_its_index() {
    let app = "import { f } from '..';\nimport { g } from './';\nimport { h } from '../lib/.';\n";
    let files = [
        ("src/app/main.ts", app),
        ("src/app.ts", "export function f() {}\n"),
        ("src/app/x.ts", "export function x() {}\n"),
        ("src/lib.ts", "export function h() {}\n"),
    ];
    let built = run(&files);
    let imports = claims(&built, "src/app/main.ts", &["imports"]);
    assert!(imports.iter().all(|l| l.contains("Unknown")), "{imports:?}");
    let with_index = run(&[
        ("src/app/main.ts", "import { f } from '..';\nf();\n"),
        ("src/index.ts", "export function f() {}\n"),
    ]);
    assert_eq!(
        calls(&with_index, "src/app/main.ts"),
        ["calls file:src/app/main.ts -> symbol:src/index.ts::f Resolved 2-2"]
    );
}

#[test]
fn a_file_that_failed_to_parse_still_makes_its_specifier_ambiguous() {
    let built = run(&[
        ("a.ts", "function broken( {\n"),
        ("a/index.ts", "export function f() {}\n"),
        ("app.ts", "import { f } from './a';\nf();\n"),
    ]);
    assert_eq!(
        claims(&built, "app.ts", &["imports"]),
        ["imports file:app.ts -> name:./a Unknown 1-1"]
    );
    no_resolved_call(&built, "app.ts");
}

#[test]
fn mjs_and_cjs_specifiers_do_not_reach_typescript_files() {
    let built = run(&[
        ("a.ts", "export function f() {}\n"),
        ("b.tsx", "export function g() {}\n"),
        (
            "app.ts",
            "import { f } from './a.mjs';\nimport { f as f2 } from './a.cjs';\nimport { g } from './b.jsx';\nimport { f as f3 } from './a.js';\n",
        ),
    ]);
    assert_eq!(
        claims(&built, "app.ts", &["imports"]),
        [
            "imports file:app.ts -> module:a.ts Resolved 4-4",
            "imports file:app.ts -> module:b.tsx Resolved 3-3",
            "imports file:app.ts -> name:./a.cjs Unknown 2-2",
            "imports file:app.ts -> name:./a.mjs Unknown 1-1",
        ]
    );
}

#[test]
fn a_long_var_of_arrow_functions_is_read_in_linear_time() {
    let declarators: Vec<String> = (0..20_000).map(|i| format!("a{i}=()=>{{}}")).collect();
    let source = format!("var {};\n", declarators.join(","));
    assert!(source.len() < MAX_CONTENT_BYTES);
    // The parse limit depends on the machine and is not what is tested here: lift it, so a busy
    // machine cannot fail the test. A quadratic walk would take minutes, not seconds.
    let mut config = Config::default();
    config.limits.parse_timeout = Duration::from_secs(120);
    let started = std::time::Instant::now();
    let built = build(
        &tree_at(REV, &[("min.js", &source)]),
        &config,
        &mut ParseCache::default(),
    );
    assert_eq!(built.report.parsed, 1, "{:?}", built.report);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    // Over the claim cap, so it is a gap; what matters is that every declarator was read.
    assert_eq!(built.report.overflow, ["min.js"]);
}

#[test]
fn a_directory_specifier_can_reach_an_index_at_the_repository_root() {
    let built = run(&[
        (
            "src/main.ts",
            "import { f } from '..';\nimport { g } from '../';\nf();\n",
        ),
        ("index.ts", "export function f() {}\n"),
    ]);
    assert_eq!(
        claims(&built, "src/main.ts", &["imports"]),
        [
            "imports file:src/main.ts -> module:index.ts Resolved 1-1",
            "imports file:src/main.ts -> module:index.ts Resolved 2-2",
        ]
    );
    assert_eq!(
        calls(&built, "src/main.ts"),
        ["calls file:src/main.ts -> symbol:index.ts::f Resolved 3-3"]
    );
    // From a file at the root, `.` is the root too.
    let at_root = run(&[
        ("main.ts", "import { f } from '.';\n"),
        ("index.ts", "export function f() {}\n"),
    ]);
    assert_eq!(
        claims(&at_root, "main.ts", &["imports"]),
        ["imports file:main.ts -> module:index.ts Resolved 1-1"]
    );
}

#[test]
fn type_only_imports_and_exports_bind_and_offer_nothing() {
    let lib = "export function a() {}\nexport function b() {}\nexport function c() {}\nexport function d() {}\nfunction e() {}\nfunction h() {}\nexport type { e };\nexport { type h };\nexport { type h as i };\n";
    let app = "import type { a } from './lib';\nimport { type b, c } from './lib';\nimport type d from './lib';\nimport { e } from './lib';\nimport { h, i } from './lib';\na(); b(); c(); d(); e(); h(); i();\n";
    let built = run(&[("lib.ts", lib), ("app.ts", app)]);
    assert_eq!(
        calls(&built, "app.ts"),
        [
            "calls file:app.ts -> name:a Unknown 6-6",
            "calls file:app.ts -> name:b Unknown 6-6",
            "calls file:app.ts -> name:d Unknown 6-6",
            "calls file:app.ts -> name:e Unknown 6-6",
            "calls file:app.ts -> name:h Unknown 6-6",
            "calls file:app.ts -> name:i Unknown 6-6",
            "calls file:app.ts -> symbol:lib.ts::c Resolved 6-6",
        ]
    );
    // Each is still a dependency on the module.
    assert_eq!(claims(&built, "app.ts", &["imports"]).len(), 5);
}

#[test]
fn a_script_that_the_caller_did_not_give_still_blocks_the_specifier() {
    let mut tree = tree_at(
        REV,
        &[
            ("lib/api/index.ts", "export function f() {}\n"),
            ("lib/use.ts", "import { f } from './api';\nf();\n"),
        ],
    );
    let given = build(&tree, &Config::default(), &mut ParseCache::default());
    assert!(calls(&given, "lib/use.ts")[0].contains("Resolved"));
    tree.unread = vec!["lib/api.js".to_owned()];
    let blocked = build(&tree, &Config::default(), &mut ParseCache::default());
    assert_eq!(
        claims(&blocked, "lib/use.ts", &["imports"]),
        ["imports file:lib/use.ts -> name:./api Unknown 1-1"]
    );
    no_resolved_call(&blocked, "lib/use.ts");
}

#[test]
fn only_message_is_an_event_on_a_bus_imported_from_the_tree() {
    let source = "import { bus } from './bus';\nimport { socket } from 'ws';\nfunction f(stream) {\n  stream.on('error', h);\n  stream.once('data', h);\n  stream.addListener('close', h);\n  process.on('exit', h);\n  process.stdout.on('drain', h);\n  socket.on('message', h);\n  this.bus.emit('message');\n  bus.emit('exit');\n  bus.on('message', h);\n  bus.on('error', h);\n  bus.on('order.created', h);\n  stream.on(name, h);\n  bus.emit(name);\n  emit('finish');\n  emit('message');\n  stream.on('message', h);\n}\n";
    let built = run(&[("a.js", source), ("bus.js", "export const bus = 1;\n")]);
    assert_eq!(
        events(&built, "a.js"),
        [
            "publishes symbol:a.js::f -> event:event:message Inferred 18-18",
            "publishes symbol:a.js::f -> name:emit Unknown 16-16",
            "subscribes symbol:a.js::f -> event:event:message Inferred 12-12",
            "subscribes symbol:a.js::f -> event:event:order.created Inferred 14-14",
        ]
    );
}

#[test]
fn a_stream_name_on_an_imported_object_is_no_event() {
    // `./db` may export a pool, a client or a server: `error` and `close` are theirs.
    let source =
        "import { db } from './db';\ndb.on('error', h);\ndb.on('close', h);\ndb.emit('end');\n";
    let built = run(&[("a.js", source), ("db.js", "export const db = 1;\n")]);
    assert_eq!(events(&built, "a.js"), Vec::<String>::new());
}

#[test]
fn a_built_in_event_name_on_an_imported_name_that_code_rebinds_is_no_event() {
    let shadowed = "import { bus } from './bus';\nfunction f(bus) { bus.on('message', h); }\n";
    let twice =
        "import { bus } from './bus';\nimport { bus } from './other';\nbus.on('message', h);\n";
    let assigned = "import { bus } from './bus';\nbus = 1;\nbus.on('message', h);\n";
    for source in [shadowed, twice, assigned] {
        let built = run(&[("a.js", source)]);
        assert_eq!(events(&built, "a.js"), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn a_rust_publisher_and_a_script_subscriber_meet_at_a_built_in_event_name() {
    let rust = "pub fn send(bus: Bus) {\n    bus.publish(\"message\");\n}\n";
    let script = "import { bus } from './bus';\nbus.on('message', () => {});\n";
    let built = run(&[("src/lib.rs", rust), ("web/a.ts", script)]);
    assert_eq!(
        events(&built, "src/lib.rs"),
        ["publishes symbol:src/lib.rs::send -> event:event:message Inferred 2-2"]
    );
    assert_eq!(
        events(&built, "web/a.ts"),
        ["subscribes file:web/a.ts -> event:event:message Inferred 2-2"]
    );
}

const ORDER_SCHEMA: (&str, &str) = (
    "schemas/order.schema.json",
    "{\n  \"$id\": \"https://example.invalid/order\",\n  \"type\": \"object\"\n}\n",
);

fn references(build: &Build, path: &str) -> Vec<String> {
    claims(build, path, &["references"])
}

#[test]
fn an_import_a_require_and_a_ref_or_path_literal_reach_the_contract() {
    let source = "import order from '../schemas/order.schema.json';\nconst again = require('../schemas/order.schema.json');\nfunction load() {\n  read('schemas/order.schema.json');\n  const a = { $ref: '../schemas/order.schema.json#/defs/x' };\n  const b = { \"$ref\": 'https://example.invalid/order' };\n  return import('../schemas/order.schema.json');\n}\nexport { x } from '../schemas/order.schema.json';\n";
    let built = run(&[ORDER_SCHEMA, ("web/a.ts", source)]);
    let to = "-> file:schemas/order.schema.json Inferred";
    assert_eq!(
        references(&built, "web/a.ts"),
        [
            format!("references file:web/a.ts {to} 1-1"),
            format!("references file:web/a.ts {to} 2-2"),
            format!("references file:web/a.ts {to} 9-9"),
            format!("references symbol:web/a.ts::load {to} 4-4"),
            format!("references symbol:web/a.ts::load {to} 5-5"),
            format!("references symbol:web/a.ts::load {to} 6-6"),
            format!("references symbol:web/a.ts::load {to} 7-7"),
        ]
    );
    assert_eq!(
        methods(&built, "web/a.ts", &["references"])[0],
        "tree-sitter/typescript@0.23.2:contract_literal"
    );
}

#[test]
fn a_literal_that_does_not_name_a_contract_of_the_tree_gives_no_reference() {
    let source = "import a from 'order.schema.json';\nimport b from './missing.schema.json';\nimport c from '../schemas/order.schema.json\\u0041';\nconst d = require(`../schemas/${name}.schema.json`);\nconst e = '../schemas/order.schema.json';\nconst f = { $ref: '#/defs/x' };\nconst g = { other: './order.schema.json#/x' };\ntype T = 'schemas/order.schema.json';\n";
    let built = run(&[ORDER_SCHEMA, ("web/a.ts", source)]);
    assert_eq!(references(&built, "web/a.ts"), Vec::<String>::new());
}

#[test]
fn a_javascript_file_and_a_file_name_literal_reach_the_contract_too() {
    let built = run(&[
        ORDER_SCHEMA,
        ("a.js", "const x = load('order.schema.json');\n"),
        (
            "src/b.js",
            "const s = require('../schemas/order.schema.json');\n",
        ),
    ]);
    assert_eq!(
        references(&built, "a.js"),
        ["references file:a.js -> file:schemas/order.schema.json Inferred 1-1"]
    );
    assert_eq!(
        references(&built, "src/b.js"),
        ["references file:src/b.js -> file:schemas/order.schema.json Inferred 1-1"]
    );
}

fn reference_targets(build: &Build, path: &str) -> Vec<String> {
    references(build, path)
        .iter()
        .filter_map(|l| l.split("-> file:").nth(1))
        .map(|t| t.split(' ').next().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn a_scheme_less_ref_is_a_path_from_its_own_file() {
    let source = "const a = { $ref: 'schemas/order.schema.json' };\n";
    let root = ORDER_SCHEMA;
    let near = (
        "packages/web/schemas/order.schema.json",
        "{\"type\": \"object\"}\n",
    );
    // Two schemas of the same name: the one next to the file.
    let built = run(&[root, near, ("packages/web/a.ts", source)]);
    assert_eq!(
        reference_targets(&built, "packages/web/a.ts"),
        ["packages/web/schemas/order.schema.json"]
    );
    // Only the one at the root of the tree: not a path from the file, and no guess.
    let built = run(&[root, ("packages/web/a.ts", source)]);
    assert_eq!(
        references(&built, "packages/web/a.ts"),
        Vec::<String>::new()
    );
    // Nor is a bare file name guessed for a `$ref`.
    let bare = "const a = { $ref: 'order.schema.json' };\n";
    let built = run(&[root, ("packages/web/a.ts", bare)]);
    assert_eq!(
        references(&built, "packages/web/a.ts"),
        Vec::<String>::new()
    );
    // A `$ref` with a scheme names an `$id`.
    let by_id = "const a = { $ref: 'https://example.invalid/order#/x' };\n";
    let built = run(&[root, near, ("packages/web/a.ts", by_id)]);
    assert_eq!(
        reference_targets(&built, "packages/web/a.ts"),
        ["schemas/order.schema.json"]
    );
}
