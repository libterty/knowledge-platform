// The JSON Schema files and the Rust types describe the same formats. These tests keep them in step.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{case_dir, crate_dir, read_json};
use kb_baseline::case::Case;
use kb_baseline::external::External;
use kb_baseline::history::History;
use serde_json::{Value, json};

const CASE: &str = "event-dual-reader";

fn schema_for(kind: &str) -> jsonschema::Validator {
    let schema = read_json(&crate_dir().join(format!("schemas/{kind}.v1.json")));
    jsonschema::validator_for(&schema).expect("schema compiles")
}

/// Whether the Rust parser accepts `value` for `kind`.
fn rust_accepts(kind: &str, value: &Value) -> bool {
    let text = value.to_string();
    match kind {
        "case" => Case::parse(&text).is_ok(),
        "history" => History::parse(&text).is_ok(),
        "external" => External::parse(&text).is_ok(),
        other => panic!("unknown kind {other}"),
    }
}

fn fixture(kind: &str) -> Value {
    read_json(&case_dir(CASE).join(format!("{kind}.json")))
}

#[test]
fn fixture_files_pass_schema_and_parse() {
    for kind in ["case", "history", "external"] {
        let value = fixture(kind);
        assert!(
            schema_for(kind).is_valid(&value),
            "{kind}.json fails its schema"
        );
        assert!(rust_accepts(kind, &value), "{kind}.json fails to parse");
    }
}

type Mutate = fn(&mut Value);
type Mutation = (&'static str, Mutate);

fn case_mutations() -> Vec<Mutation> {
    vec![
        ("unknown field", |v| v["extra"] = json!(1)),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.case/v2")
        }),
        ("other kind", |v| {
            v["schema"] = json!("kb-baseline.history/v1")
        }),
        ("offset time", |v| {
            v["as_of"] = json!("2026-01-05T00:00:00+08:00")
        }),
        ("year 2100 as_of", |v| {
            v["as_of"] = json!("2100-01-01T00:00:00Z")
        }),
        ("missing head", |v| {
            v.as_object_mut().expect("object").remove("head");
        }),
    ]
}

fn history_mutations() -> Vec<Mutation> {
    let mut all: Vec<Mutation> = vec![
        ("unknown step field", |v| {
            v["steps"][0]["extra"] = json!(true)
        }),
        ("unknown author field", |v| {
            v["author"]["extra"] = json!(true)
        }),
        ("escaping write path", |v| {
            v["steps"][0]["write"] = json!({"../evil": "files/producer.v1.py"});
        }),
        ("git internals", |v| {
            v["steps"][0]["write"] = json!({".git/config": "files/producer.v1.py"});
        }),
        ("source outside files", |v| {
            v["steps"][0]["write"] = json!({"a.py": "producer.v1.py"});
        }),
        ("short sha", |v| {
            v["steps"][0]["expected_sha"] = json!("abc123")
        }),
        ("no steps", |v| v["steps"] = json!([])),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.history/v2")
        }),
    ];
    all.extend(history_text_mutations());
    all.extend(history_git_name_mutations());
    all
}

/// Author, branch, message and path rules that the schema and Rust must agree on.
fn history_text_mutations() -> Vec<Mutation> {
    vec![
        ("missing parent", |v| {
            v["steps"][1]
                .as_object_mut()
                .expect("object")
                .remove("parent");
        }),
        ("message with NUL", |v| {
            v["steps"][0]["message"] = json!("a\u{0}b")
        }),
        ("path with DEL", |v| {
            v["steps"][0]["write"] = json!({"a\u{7f}.py": "files/producer.v1.py"});
        }),
        ("path with C1 control", |v| {
            v["steps"][0]["write"] = json!({"a\u{85}.py": "files/producer.v1.py"});
        }),
        ("path with non-ASCII", |v| {
            v["steps"][0]["write"] = json!({"caf\u{e9}.py": "files/producer.v1.py"});
        }),
        ("path with NFD letters", |v| {
            v["steps"][0]["write"] = json!({"cafe\u{301}.py": "files/producer.v1.py"});
        }),
        ("delete path with DEL", |v| {
            v["steps"][0]["delete"] = json!(["a\u{7f}"]);
        }),
        ("year 2100", |v| {
            v["steps"][0]["date"] = json!("2100-01-01T00:00:00Z")
        }),
    ]
}

/// Author and branch names, including the ones git refuses although they look plausible.
fn history_git_name_mutations() -> Vec<Mutation> {
    vec![
        ("author name with <", |v| v["author"]["name"] = json!("a<b")),
        ("author name with >", |v| v["author"]["name"] = json!("a>b")),
        ("author email with newline", |v| {
            v["author"]["email"] = json!("a\nb@example.invalid")
        }),
        ("author name with NUL", |v| {
            v["author"]["name"] = json!("a\u{0}b")
        }),
        ("author name only spaces", |v| {
            v["author"]["name"] = json!("   ")
        }),
        ("author name only separators", |v| {
            v["author"]["name"] = json!(" ,; ")
        }),
        ("branch HEAD", |v| v["steps"][0]["branch"] = json!("HEAD")),
        ("branch a.lock/b", |v| {
            v["steps"][0]["branch"] = json!("a.lock/b")
        }),
        ("branch a/b.lock/c", |v| {
            v["steps"][0]["branch"] = json!("a/b.lock/c")
        }),
        ("branch a..b", |v| v["steps"][0]["branch"] = json!("a..b")),
        ("branch x.lock", |v| {
            v["steps"][0]["branch"] = json!("x.lock")
        }),
        ("branch a/", |v| v["steps"][0]["branch"] = json!("a/")),
        ("branch a//b", |v| v["steps"][0]["branch"] = json!("a//b")),
        ("branch a/.b", |v| v["steps"][0]["branch"] = json!("a/.b")),
        ("branch ending in dot", |v| {
            v["steps"][0]["branch"] = json!("a.")
        }),
    ]
}

fn external_mutations() -> Vec<Mutation> {
    vec![
        ("unknown wrapper field", |v| v["extra"] = json!(1)),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.external/v2")
        }),
        ("string scope", |v| {
            v["evidence"][0]["scope"] = json!("tenant-a")
        }),
        ("array object", |v| {
            v["evidence"][0]["object"] = json!(["issue", "42"])
        }),
        ("bad recorded_at", |v| {
            v["evidence"][0]["recorded_at"] = json!("yesterday")
        }),
        ("null fragment", |v| {
            v["evidence"][0]["object"]["fragment"] = json!(null)
        }),
        ("empty fragment", |v| {
            v["evidence"][0]["object"]["fragment"] = json!("")
        }),
        ("year 2100 valid_from", |v| {
            v["evidence"][0]["valid_from"] = json!("2100-01-01T00:00:00Z")
        }),
        ("missing policy_epoch", |v| {
            v["evidence"][0]
                .as_object_mut()
                .expect("object")
                .remove("policy_epoch");
        }),
    ]
}

#[test]
fn schema_and_parser_reject_the_same_mutations() {
    let groups = [
        ("case", case_mutations()),
        ("history", history_mutations()),
        ("external", external_mutations()),
    ];
    for (kind, mutations) in groups {
        for (label, mutate) in mutations {
            let mut value = fixture(kind);
            mutate(&mut value);
            assert!(
                !schema_for(kind).is_valid(&value),
                "{kind}/{label}: schema accepted it"
            );
            assert!(
                !rust_accepts(kind, &value),
                "{kind}/{label}: parser accepted it"
            );
        }
    }
}

#[test]
fn unknown_major_version_error_names_the_major_version() {
    let err = Case::parse(&json!({"schema": "kb-baseline.case/v2"}).to_string())
        .expect_err("v2 must be rejected");
    let text = err.to_string();
    assert!(text.contains("major version"), "{text}");
    assert!(text.contains("2"), "{text}");
}

#[test]
fn evidence_inner_fields_may_grow() {
    let mut value = fixture("external");
    value["evidence"][0]["content_digest"] = json!("sha1:0000");
    value["evidence"][0]["scope"]["region"] = json!("eu");
    assert!(schema_for("external").is_valid(&value));
    assert!(rust_accepts("external", &value));
}

#[test]
fn optional_fragment_may_be_absent() {
    let value = fixture("external");
    assert!(value["evidence"][1]["object"].get("fragment").is_none());
    let parsed = External::parse(&value.to_string()).expect("parses");
    assert_eq!(parsed.evidence.len(), 2);
    assert_eq!(
        parsed.evidence[0].object.fragment.as_deref(),
        Some("acceptance")
    );
    assert_eq!(parsed.evidence[1].object.fragment, None);
}
