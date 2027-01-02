//! Contracts as nodes (#136): JSON Schema files in the tree, and the Rust code that names them.
//! Every text here is made up.

// Test code: see tests/build.rs for why the lints are relaxed here.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, MAX_RELATIONS_PER_ITEM};
use kb_graph::{Build, Config, ParseCache, ParseFailure, SourceFile, Tree, build};

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn tree_of(files: &[(&str, &str)]) -> Tree {
    Tree {
        revision: CodeRevision::parse(REV).unwrap(),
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
        &tree_of(files),
        &Config::default(),
        &mut ParseCache::default(),
    )
}

/// `type from -> to resolution lines` of the `references` claims of `path`.
fn refs(built: &Build, path: &str) -> Vec<String> {
    built.claims[path]
        .iter()
        .filter(|c| c.relation_type.as_str() == "references")
        .map(|c| {
            let at = c.location.as_ref().unwrap();
            format!(
                "{}:{} -> {}:{} {:?} {}-{}",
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

const ORDER: &str = "{\n  \"$id\": \"https://example.invalid/order\",\n  \"type\": \"object\"\n}\n";

#[test]
fn a_schema_json_file_is_a_contract_even_when_it_is_nearly_empty() {
    let built = run(&[("schemas/order.schema.json", "{}")]);
    assert_eq!(built.claims["schemas/order.schema.json"], []);
    assert_eq!(built.report.parsed, 1);
    assert!(built.contracts.contains("schemas/order.schema.json"));
}

#[test]
fn a_json_file_with_a_schema_or_id_string_at_the_top_is_a_contract() {
    let built = run(&[
        (
            "a.json",
            "{\"$schema\": \"http://json-schema.org/draft-07/schema#\", \"type\": \"object\"}",
        ),
        ("b.json", "{\"$id\": \"urn:b\"}"),
        ("c.json", "{\"name\": \"plain\"}"),
        ("d.json", "[1, 2]"),
        ("e.json", "{\"$id\": 5}"),
        ("f.json", "{\"nested\": {\"$schema\": \"x\"}}"),
        ("g.json", "\"text\""),
    ]);
    let found: Vec<&str> = built.claims.keys().map(String::as_str).collect();
    assert_eq!(found, ["a.json", "b.json"]);
    let contracts: Vec<&str> = built.contracts.iter().map(String::as_str).collect();
    assert_eq!(contracts, ["a.json", "b.json"]);
    // Plain JSON is valid data we read and left alone: not an error, not a gap.
    assert!(built.report.parse_errors.is_empty());
    assert_eq!(
        built.report.not_contracts,
        ["c.json", "d.json", "e.json", "f.json", "g.json"]
    );
}

#[test]
fn invalid_json_too_large_json_and_non_utf8_json_are_skipped_and_reported() {
    let big = format!(
        "{{\"$id\": \"urn:x\", \"pad\": \"{}\"}}",
        "x".repeat(MAX_CONTENT_BYTES)
    );
    let mut tree = tree_of(&[
        ("bad.schema.json", "{\"a\": "),
        ("trailing.schema.json", "{} {}"),
        ("big.schema.json", &big),
        ("ok.schema.json", "{}"),
    ]);
    tree.files.push(SourceFile {
        path: "latin.schema.json".to_owned(),
        bytes: vec![b'{', 0xff, b'}'],
    });
    let built = build(&tree, &Config::default(), &mut ParseCache::default());
    assert_eq!(built.report.skipped_too_large, ["big.schema.json"]);
    let errors: Vec<(&str, ParseFailure)> = built
        .report
        .parse_errors
        .iter()
        .map(|e| (e.path.as_str(), e.reason))
        .collect();
    assert_eq!(
        errors,
        [
            ("bad.schema.json", ParseFailure::InvalidJson),
            ("latin.schema.json", ParseFailure::NotUtf8),
            ("trailing.schema.json", ParseFailure::InvalidJson),
        ]
    );
    let found: Vec<&str> = built.claims.keys().map(String::as_str).collect();
    assert_eq!(found, ["ok.schema.json"]);
}

#[test]
fn a_literal_equal_to_a_contract_path_is_an_inferred_reference_from_the_symbol() {
    let source = "const NAME: &str = \"schemas/order.schema.json\";\nfn load() {\n    read(\"schemas/order.schema.json\");\n}\n";
    let built = run(&[("src/lib.rs", source), ("schemas/order.schema.json", ORDER)]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        [
            "file:src/lib.rs -> file:schemas/order.schema.json Inferred 1-1",
            "symbol:src/lib.rs::load -> file:schemas/order.schema.json Inferred 3-3",
        ]
    );
    let claim = built.claims["src/lib.rs"]
        .iter()
        .find(|c| c.relation_type.as_str() == "references")
        .unwrap();
    assert!(claim.confidence > 0.0 && claim.confidence < 1.0);
    assert_eq!(
        claim.method.as_ref().unwrap().as_str(),
        "tree-sitter/rust@0.24.2:contract_literal"
    );
    assert_eq!(claim.location.as_ref().unwrap().revision.as_str(), REV);
}

#[test]
fn a_raw_literal_counts_and_a_literal_with_an_escape_or_extra_text_does_not() {
    let source = "fn f() {\n    a(r#\"schemas/order.schema.json\"#);\n    b(\"schemas/order.schema.json \");\n    c(\"schemas/order\\x2eschema.json\");\n    d(b\"schemas/order.schema.json\");\n}\n";
    let built = run(&[("src/lib.rs", source), ("schemas/order.schema.json", ORDER)]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::f -> file:schemas/order.schema.json Inferred 2-2"]
    );
}

#[test]
fn a_file_name_names_the_contract_only_when_it_is_unique() {
    let source = "fn f() {\n    a(\"order.schema.json\");\n    b(\"item.schema.json\");\n}\n";
    let built = run(&[
        ("src/lib.rs", source),
        ("one/order.schema.json", "{}"),
        ("two/order.schema.json", "{}"),
        ("one/item.schema.json", "{}"),
    ]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::f -> file:one/item.schema.json Inferred 3-3"]
    );
}

#[test]
fn a_path_beats_a_file_name_and_gives_one_edge_per_literal() {
    let source = "fn f() {\n    a(\"x.schema.json\");\n}\n";
    let built = run(&[
        ("src/lib.rs", source),
        ("x.schema.json", "{}"),
        ("deep/x.schema.json", "{}"),
    ]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::f -> file:x.schema.json Inferred 2-2"]
    );
}

#[test]
fn a_literal_equal_to_an_id_names_the_contract_when_the_id_is_unique() {
    let source = "fn f() {\n    a(\"https://example.invalid/order\");\n    b(\"https://example.invalid/twice\");\n}\n";
    let twice = "{\"$id\": \"https://example.invalid/twice\"}";
    let built = run(&[
        ("src/lib.rs", source),
        ("schemas/order.schema.json", ORDER),
        ("schemas/t1.schema.json", twice),
        ("schemas/t2.schema.json", twice),
    ]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::f -> file:schemas/order.schema.json Inferred 2-2"]
    );
}

#[test]
fn an_id_with_an_empty_fragment_matches_without_it() {
    let order = "{\"$id\": \"https://example.invalid/order#\"}";
    let built = run(&[
        (
            "src/lib.rs",
            "fn f() { a(\"https://example.invalid/order\"); }\n",
        ),
        ("order.schema.json", order),
    ]);
    assert_eq!(refs(&built, "src/lib.rs").len(), 1);
}

#[test]
fn an_invalid_id_is_no_alias_but_the_file_is_still_a_contract() {
    let long = format!("{{\"$id\": \"{}\"}}", "x".repeat(300));
    let control = "{\"$id\": \"a\\u0001b\"}";
    let source = format!(
        "fn f() {{\n    a(\"{}\");\n    a(\"a\u{1}b\");\n}}\n",
        "x".repeat(300)
    );
    let built = run(&[
        ("src/lib.rs", &source),
        ("long.json", &long),
        ("control.json", control),
    ]);
    assert!(built.contracts.contains("long.json"));
    assert!(built.contracts.contains("control.json"));
    assert_eq!(refs(&built, "src/lib.rs"), Vec::<String>::new());
}

#[test]
fn include_str_and_include_bytes_resolve_against_the_directory_of_the_file() {
    let source = "const A: &str = include_str!(\"../schemas/order.schema.json\");\nfn f() -> &'static [u8] {\n    include_bytes!(\"./data/x.schema.json\")\n}\nfn g() {\n    let s = include_str!(\"../../outside.schema.json\");\n    let t = include_str!(\"/schemas/order.schema.json\");\n    let u = include_str!(\"schemas/order.schema.json\");\n}\n";
    let built = run(&[
        ("src/lib.rs", source),
        ("schemas/order.schema.json", ORDER),
        ("src/data/x.schema.json", "{}"),
        ("outside.schema.json", "{}"),
    ]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        [
            "file:src/lib.rs -> file:schemas/order.schema.json Inferred 1-1",
            "symbol:src/lib.rs::f -> file:src/data/x.schema.json Inferred 3-3",
        ]
    );
    for claim in built.claims["src/lib.rs"]
        .iter()
        .filter(|c| c.relation_type.as_str() == "references")
    {
        let method = claim.method.as_ref().unwrap().as_str();
        assert!(method.ends_with(":contract_literal"), "{method}");
    }
}

#[test]
fn an_include_path_is_not_read_as_a_tree_path_or_a_file_name() {
    // `include_str!("order.schema.json")` is src/order.schema.json, which is not a contract.
    let source = "fn f() {\n    let s = include_str!(\"order.schema.json\");\n}\n";
    let built = run(&[("src/lib.rs", source), ("order.schema.json", "{}")]);
    assert_eq!(refs(&built, "src/lib.rs"), Vec::<String>::new());
}

#[test]
fn a_literal_in_another_macro_or_an_attribute_is_no_reference() {
    let source = "#[doc = \"x.schema.json\"]\nfn f() {\n    println!(\"x.schema.json\");\n    let v = vec![\"x.schema.json\"];\n    let s = concat!(\"x.schema\", \".json\");\n}\n#[cfg(feature = \"x.schema.json\")]\nfn g() {}\n";
    let built = run(&[("src/lib.rs", source), ("x.schema.json", "{}")]);
    assert_eq!(refs(&built, "src/lib.rs"), Vec::<String>::new());
}

#[test]
fn a_ref_to_another_contract_in_the_tree_is_an_inferred_edge_between_contracts() {
    let a = "{\n  \"properties\": {\n    \"b\": {\"$ref\": \"b.schema.json\"},\n    \"c\": {\"$ref\": \"../shared/c.schema.json#/$defs/x\"},\n    \"d\": {\"$ref\": \"https://example.invalid/order\"},\n    \"e\": {\"$ref\": \"#/$defs/local\"},\n    \"f\": {\"$ref\": \"https://example.invalid/absent\"},\n    \"g\": {\"$ref\": \"missing.schema.json\"},\n    \"h\": {\"$ref\": \"../../outside.schema.json\"},\n    \"i\": {\"$ref\": \"/abs/b.schema.json\"}\n  }\n}\n";
    let built = run(&[
        ("schemas/a.schema.json", a),
        ("schemas/b.schema.json", "{}"),
        ("shared/c.schema.json", "{}"),
        ("schemas/order.schema.json", ORDER),
    ]);
    assert_eq!(
        refs(&built, "schemas/a.schema.json"),
        [
            "file:schemas/a.schema.json -> file:schemas/b.schema.json Inferred 3-3",
            "file:schemas/a.schema.json -> file:schemas/order.schema.json Inferred 5-5",
            "file:schemas/a.schema.json -> file:shared/c.schema.json Inferred 4-4",
        ]
    );
    let claim = &built.claims["schemas/a.schema.json"][0];
    assert_eq!(
        claim.method.as_ref().unwrap().as_str(),
        "json/schema:contract_ref"
    );
}

#[test]
fn a_ref_is_read_only_where_it_is_a_schema_keyword() {
    let a = "{\n  \"enum\": [{\"$ref\": \"b.schema.json\"}],\n  \"const\": {\"$ref\": \"b.schema.json\"},\n  \"examples\": [{\"$ref\": \"b.schema.json\"}],\n  \"default\": {\"$ref\": \"b.schema.json\"},\n  \"properties\": {\"$ref\": {\"type\": \"string\"}, \"enum\": {\"$ref\": \"c.schema.json\"}},\n  \"note\": \"$ref\",\n  \"allOf\": [{\"$ref\": \"d.schema.json\"}],\n  \"$defs\": {\"x\": {\"items\": {\"$ref\": \"e.schema.json\"}}}\n}\n";
    let built = run(&[
        ("a.schema.json", a),
        ("b.schema.json", "{}"),
        ("c.schema.json", "{}"),
        ("d.schema.json", "{}"),
        ("e.schema.json", "{}"),
    ]);
    let targets: Vec<String> = refs(&built, "a.schema.json")
        .into_iter()
        .map(|line| line.split(" -> ").nth(1).unwrap().to_owned())
        .collect();
    assert_eq!(
        targets,
        [
            "file:c.schema.json Inferred 6-6",
            "file:d.schema.json Inferred 8-8",
            "file:e.schema.json Inferred 9-9",
        ]
    );
}

#[test]
fn a_ref_to_an_id_in_the_tree_and_a_self_ref_are_handled() {
    let a = "{\n  \"$id\": \"https://example.invalid/a\",\n  \"properties\": {\n    \"o\": {\"$ref\": \"https://example.invalid/order#/properties/x\"},\n    \"me\": {\"$ref\": \"a.schema.json\"},\n    \"me2\": {\"$ref\": \"https://example.invalid/a\"}\n  }\n}\n";
    let built = run(&[("a.schema.json", a), ("order.schema.json", ORDER)]);
    assert_eq!(
        refs(&built, "a.schema.json"),
        ["file:a.schema.json -> file:order.schema.json Inferred 4-4"]
    );
}

#[test]
fn the_json_text_of_a_ref_is_data_and_escapes_are_decoded() {
    // `\u0062` is `b`; a key written with an escape is still `$ref`.
    let a = "{\"\\u0024ref\": \"\\u0062.schema.json\"}";
    let built = run(&[("a.schema.json", a), ("b.schema.json", "{}")]);
    assert_eq!(refs(&built, "a.schema.json").len(), 1);
}

#[test]
fn a_deeply_nested_schema_is_refused_not_overflowed() {
    let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    let built = run(&[("deep.schema.json", &deep)]);
    assert_eq!(built.report.parse_errors.len(), 1);
    assert_eq!(
        built.report.parse_errors[0].reason,
        ParseFailure::InvalidJson
    );
}

#[test]
fn many_refs_to_one_contract_on_one_line_are_one_edge() {
    let one = "{\"$ref\": \"b.schema.json\"}";
    let list = vec![one; MAX_RELATIONS_PER_ITEM + 1].join(",");
    let many = format!("{{\"allOf\": [{list}]}}");
    let built = run(&[("a.schema.json", &many), ("b.schema.json", "{}")]);
    // Every ref is on line 1: the claims are the same edge and collapse to one.
    assert_eq!(built.claims["a.schema.json"].len(), 1);
}

#[test]
fn a_cache_hit_reuses_the_facts_of_a_contract_and_a_cold_build_equals_a_warm_one() {
    let files = [
        (
            "src/lib.rs",
            "fn f() { a(\"schemas/order.schema.json\"); }\n",
        ),
        ("schemas/order.schema.json", ORDER),
        (
            "schemas/other.schema.json",
            "{\"$ref\": \"order.schema.json\"}",
        ),
        ("notes.json", "{\"plain\": true}"),
    ];
    let tree = tree_of(&files);
    let mut cache = ParseCache::default();
    let cold = build(&tree, &Config::default(), &mut cache);
    assert_eq!((cold.report.parsed, cold.report.reused), (4, 0));
    let warm = build(&tree, &Config::default(), &mut cache);
    assert_eq!((warm.report.parsed, warm.report.reused), (0, 4));
    assert_eq!(cold.claims, warm.claims);
    assert_eq!(cold.shapes, warm.shapes);
    assert_eq!(cold.contracts, warm.contracts);
    assert_eq!(cold.report.not_contracts, warm.report.not_contracts);
    assert_eq!(cache.len(), 4);
}

#[test]
fn linking_reruns_when_only_the_contract_changes() {
    let rust = (
        "src/lib.rs",
        "fn f() { a(\"https://example.invalid/order\"); }\n",
    );
    let mut cache = ParseCache::default();
    let with = build(
        &tree_of(&[rust, ("order.schema.json", ORDER)]),
        &Config::default(),
        &mut cache,
    );
    assert_eq!(refs(&with, "src/lib.rs").len(), 1);
    let renamed = "{\"$id\": \"https://example.invalid/renamed\"}";
    let without = build(
        &tree_of(&[rust, ("order.schema.json", renamed)]),
        &Config::default(),
        &mut cache,
    );
    assert_eq!((without.report.parsed, without.report.reused), (1, 1));
    assert_eq!(refs(&without, "src/lib.rs"), Vec::<String>::new());
    // The same tree from an empty cache gives the same claims.
    let fresh = build(
        &tree_of(&[rust, ("order.schema.json", renamed)]),
        &Config::default(),
        &mut ParseCache::default(),
    );
    assert_eq!(fresh, without_reuse(without));
}

/// A build as an empty cache would have reported it.
fn without_reuse(mut built: Build) -> Build {
    built.report.parsed += built.report.reused;
    built.report.reused = 0;
    built
}

#[test]
fn a_cache_from_before_contracts_is_not_reused() {
    let files = [("src/lib.rs", "fn a() {}\n")];
    let tree = tree_of(&files);
    let old = Config {
        config_version: 12,
        ..Config::default()
    };
    let mut cache = ParseCache::default();
    assert_eq!(build(&tree, &old, &mut cache).report.parsed, 1);
    let report = build(&tree, &Config::default(), &mut cache).report;
    assert_eq!((report.parsed, report.reused), (1, 0));
}

#[test]
fn a_json_file_and_a_rust_file_with_the_same_bytes_are_not_the_same_cache_entry() {
    // Valid JSON that is not Rust: if the key ignored the language, `b.rs` would be a hit on
    // the entry of the JSON file and would seem to parse.
    let tree = tree_of(&[("a.schema.json", "{\"a\": 1}"), ("b.rs", "{\"a\": 1}")]);
    let built = build(&tree, &Config::default(), &mut ParseCache::default());
    assert_eq!(built.report.parse_errors.len(), 1);
    assert_eq!(built.report.parse_errors[0].path, "b.rs");
    assert!(built.claims.contains_key("a.schema.json"));
}

#[test]
fn a_literal_in_test_code_is_still_a_reference_and_a_file_in_a_cfg_test_module_too() {
    let source = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        a(\"x.schema.json\");\n    }\n}\n";
    let built = run(&[("src/lib.rs", source), ("x.schema.json", "{}")]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::tests::t -> file:x.schema.json Inferred 5-5"]
    );
}

#[test]
fn a_schema_key_alone_does_not_make_a_data_file_a_contract() {
    let renovate = "{\n  \"$schema\": \"https://docs.renovatebot.com/renovate-schema.json\",\n  \"extends\": [\"config:base\"]\n}\n";
    let built = run(&[
        ("renovate.json", renovate),
        (
            "only.json",
            "{\"$schema\": \"http://json-schema.org/draft-07/schema#\"}",
        ),
        (
            "typed.json",
            "{\"$schema\": \"http://json-schema.org/draft-07/schema#\", \"type\": \"object\"}",
        ),
        ("props.json", "{\"$schema\": \"x\", \"properties\": {}}"),
        ("ref.json", "{\"$schema\": \"x\", \"$ref\": \"typed.json\"}"),
        (
            "nested.json",
            "{\"$schema\": \"x\", \"a\": {\"type\": \"object\"}}",
        ),
        ("id.json", "{\"$id\": \"urn:x\"}"),
    ]);
    let contracts: Vec<&str> = built.contracts.iter().map(String::as_str).collect();
    assert_eq!(
        contracts,
        ["id.json", "props.json", "ref.json", "typed.json"]
    );
    assert_eq!(
        built.report.not_contracts,
        ["nested.json", "only.json", "renovate.json"]
    );
}

#[test]
fn invalid_or_oversize_json_is_a_gap_only_when_it_may_be_a_contract() {
    let big = format!("{{\"pad\": \"{}\"}}", "x".repeat(MAX_CONTENT_BYTES));
    let mut tree = tree_of(&[
        ("tsconfig.json", "{\n  // comment\n  \"a\": 1,\n}\n"),
        (
            "hinted.json",
            "{\n  \"$schema\" : \"x\",\n  // comment\n}\n",
        ),
        ("hinted_id.json", "{ \"$id\": \"x\", }"),
        ("not_a_key.json", "{ \"note\": \"$id\", }"),
        ("bad.schema.json", "{"),
        ("package-lock.json", &big),
        ("big.schema.json", &big),
    ]);
    tree.files.push(SourceFile {
        path: "latin.json".to_owned(),
        bytes: vec![b'{', 0xff, b'}'],
    });
    tree.files.push(SourceFile {
        path: "latin_id.json".to_owned(),
        bytes: b"{\"$id\": \"\xff\"}".to_vec(),
    });
    let built = build(&tree, &Config::default(), &mut ParseCache::default());
    let errors: Vec<&str> = built
        .report
        .parse_errors
        .iter()
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        errors,
        [
            "bad.schema.json",
            "hinted.json",
            "hinted_id.json",
            "latin_id.json"
        ]
    );
    assert_eq!(
        built.report.invalid_plain_json,
        ["latin.json", "not_a_key.json", "tsconfig.json"]
    );
    assert_eq!(built.report.large_plain_json, ["package-lock.json"]);
    assert_eq!(built.report.skipped_too_large, ["big.schema.json"]);
    assert!(built.report.is_plain_json("tsconfig.json"));
    assert!(built.report.is_plain_json("package-lock.json"));
    assert!(!built.report.is_plain_json("bad.schema.json"));
}

#[test]
fn only_known_subschema_keywords_are_searched_for_refs() {
    let a = "{\n  \"x-note\": {\"$ref\": \"b.schema.json\"},\n  \"example\": {\"$ref\": \"b.schema.json\"},\n  \"if\": {\"$ref\": \"c.schema.json\"},\n  \"additionalProperties\": {\"$ref\": \"d.schema.json\"},\n  \"not\": {\"anyOf\": [{\"$ref\": \"e.schema.json\"}]}\n}\n";
    let built = run(&[
        ("a.schema.json", a),
        ("b.schema.json", "{}"),
        ("c.schema.json", "{}"),
        ("d.schema.json", "{}"),
        ("e.schema.json", "{}"),
    ]);
    let targets: Vec<String> = refs(&built, "a.schema.json")
        .into_iter()
        .map(|line| line.split(" -> ").nth(1).unwrap().to_owned())
        .collect();
    assert_eq!(
        targets,
        [
            "file:c.schema.json Inferred 4-4",
            "file:d.schema.json Inferred 5-5",
            "file:e.schema.json Inferred 6-6",
        ]
    );
}

#[test]
fn any_schema_applicator_or_validation_keyword_at_the_top_is_evidence_for_a_schema_key() {
    let with = |keyword: &str| format!("{{\"$schema\": \"x\", \"{keyword}\": 1}}");
    let mut files: Vec<(String, String)> = Vec::new();
    for keyword in [
        "additionalProperties",
        "patternProperties",
        "not",
        "if",
        "propertyNames",
        "prefixItems",
        "contains",
        "dependentSchemas",
        "unevaluatedProperties",
        "minimum",
        "pattern",
        "format",
        "minLength",
        "uniqueItems",
        "$dynamicRef",
    ] {
        files.push((format!("{keyword}.json"), with(keyword)));
    }
    for keyword in ["title", "description", "default", "examples", "x-note"] {
        files.push((format!("no_{keyword}.json"), with(keyword)));
    }
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let built = run(&refs);
    for (path, _) in &refs {
        assert_eq!(
            built.contracts.contains(*path),
            !path.starts_with("no_"),
            "{path}"
        );
    }
}

#[test]
fn the_facts_of_a_file_do_not_grow_with_the_length_of_the_name_of_its_function() {
    let size = |name: &str| {
        let literals: String = (0..3000)
            .map(|i| format!("    let _ = \"s{i}\";\n"))
            .collect();
        let source = format!("fn {name}() {{\n{literals}}}\n");
        let mut cache = ParseCache::default();
        let tree = tree_of(&[("src/lib.rs", &source)]);
        let built = build(&tree, &Config::default(), &mut cache);
        assert_eq!(built.report.parsed, 1);
        let key = kb_graph::CacheKey::new(
            source.as_bytes(),
            kb_graph::Language::Rust.grammar_version(),
            Config::default().config_version,
            Config::default().limits.max_depth,
        );
        cache.encode(&key).unwrap().len()
    };
    let (short, long) = (size("f"), size(&"n".repeat(200)));
    // The name is kept once, not once per literal.
    assert!(long - short < 2_000, "{short} {long}");
}

#[test]
fn a_literal_in_a_macro_rules_definition_is_no_reference() {
    let source = "macro_rules! m {\n    (\"x.schema.json\") => { read(\"x.schema.json\") };\n    () => { \"x.schema.json\" };\n}\nfn f() {\n    a(\"x.schema.json\");\n}\n";
    let built = run(&[("src/lib.rs", source), ("x.schema.json", "{}")]);
    assert_eq!(
        refs(&built, "src/lib.rs"),
        ["symbol:src/lib.rs::f -> file:x.schema.json Inferred 6-6"]
    );
}

#[test]
fn a_long_json_pointer_after_the_hash_does_not_hide_the_ref() {
    let pointer = "p".repeat(400);
    let a = format!("{{\"$ref\": \"b.schema.json#/$defs/{pointer}\"}}");
    let built = run(&[("a.schema.json", &a), ("b.schema.json", "{}")]);
    assert_eq!(
        refs(&built, "a.schema.json"),
        ["file:a.schema.json -> file:b.schema.json Inferred 1-1"]
    );
    // The part before the hash is still bounded.
    let long = format!("{{\"$ref\": \"{}.json#/x\"}}", "q".repeat(400));
    let built = run(&[("a.schema.json", &long)]);
    assert_eq!(refs(&built, "a.schema.json"), Vec::<String>::new());
}
