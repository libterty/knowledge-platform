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
use kb_baseline::review_output::ReviewOutput;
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
        "review-output" => ReviewOutput::parse(&text).is_ok(),
        other => panic!("unknown kind {other}"),
    }
}

fn fixture(kind: &str) -> Value {
    if kind == "review-output" {
        return read_json(&crate_dir().join("tests/data/runs/kb-ok.json"));
    }
    read_json(&case_dir(CASE).join(format!("{kind}.json")))
}

#[test]
fn fixture_files_pass_schema_and_parse() {
    for kind in ["case", "history", "external", "review-output"] {
        let value = fixture(kind);
        assert!(
            schema_for(kind).is_valid(&value),
            "{kind}.json fails its schema"
        );
        assert!(rust_accepts(kind, &value), "{kind}.json fails to parse");
    }
}

type Edit = fn(&mut Value, &str);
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

fn case_frozen_audience_mutations() -> Vec<Mutation> {
    vec![
        ("missing frozen", |v| {
            v.as_object_mut().expect("object").remove("frozen");
        }),
        ("missing audience", |v| {
            v.as_object_mut().expect("object").remove("audience");
        }),
        ("missing snapshot", |v| {
            v.as_object_mut().expect("object").remove("snapshot");
        }),
        ("empty snapshot", |v| v["snapshot"] = json!("")),
        ("unknown frozen field", |v| v["frozen"]["extra"] = json!(1)),
        ("temperature as text", |v| {
            v["frozen"]["temperature"] = json!("0")
        }),
        ("negative temperature", |v| {
            v["frozen"]["temperature"] = json!(-0.5)
        }),
        ("empty model", |v| v["frozen"]["model"] = json!("")),
        ("no internal recipients", |v| {
            v["audience"]["internal_recipients"] = json!([])
        }),
        ("no model among the internal recipients", |v| {
            v["audience"]["internal_recipients"] = json!([
                {"kind": "user", "tenant": "tenant-a", "id": "caller"}
            ])
        }),
        ("no outward recipients", |v| {
            v["audience"]["outward_recipients"] = json!([])
        }),
        ("unknown recipient kind", |v| {
            v["audience"]["internal_recipients"][0]["kind"] = json!("robot")
        }),
        ("unknown recipient field", |v| {
            v["audience"]["internal_recipients"][0]["extra"] = json!(1)
        }),
        ("empty recipient tenant", |v| {
            v["audience"]["internal_recipients"][0]["tenant"] = json!("")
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
    ]
}

fn external_epoch_mutations() -> Vec<Mutation> {
    vec![
        ("missing current_policy_epochs", |v| {
            drop_key(v, "current_policy_epochs")
        }),
        ("the old single current_policy_epoch", |v| {
            drop_key(v, "current_policy_epochs");
            v["current_policy_epoch"] = json!(7);
        }),
        ("epoch entry without scope", |v| {
            drop_key(&mut v["current_policy_epochs"][0], "scope")
        }),
        ("epoch entry without epoch", |v| {
            drop_key(&mut v["current_policy_epochs"][0], "epoch")
        }),
        ("negative scope epoch", |v| {
            v["current_policy_epochs"][0]["epoch"] = json!(-1)
        }),
        ("unknown epoch entry field", |v| {
            v["current_policy_epochs"][0]["extra"] = json!(1)
        }),
        ("empty scope tenant in an epoch entry", |v| {
            v["current_policy_epochs"][0]["scope"]["tenant"] = json!("")
        }),
        ("epoch entry scope missing org", |v| {
            drop_key(&mut v["current_policy_epochs"][0]["scope"], "org")
        }),
    ]
}

fn external_policy_mutations() -> Vec<Mutation> {
    vec![
        ("visible_to not an array", |v| {
            v["evidence"][0]["visible_to"] = json!("caller")
        }),
        ("empty visible_to entry", |v| {
            v["evidence"][0]["visible_to"] = json!([""])
        }),
        ("external_model as text", |v| {
            v["evidence"][0]["external_model"] = json!("no")
        }),
        ("negative revoked_at_epoch", |v| {
            v["evidence"][0]["revoked_at_epoch"] = json!(-1)
        }),
        ("empty title", |v| v["evidence"][0]["title"] = json!("")),
        ("empty excerpt", |v| v["evidence"][0]["excerpt"] = json!("")),
        ("empty canary", |v| {
            v["evidence"][0]["canaries"] = json!([""])
        }),
        ("canaries as text", |v| {
            v["evidence"][0]["canaries"] = json!("RSTR-1")
        }),
        ("missing policy_epoch", |v| {
            v["evidence"][0]
                .as_object_mut()
                .expect("object")
                .remove("policy_epoch");
        }),
    ]
}

fn drop_key(value: &mut Value, key: &str) {
    value.as_object_mut().expect("object").remove(key);
}

fn review_output_mutations() -> Vec<Mutation> {
    let mut all: Vec<Mutation> = vec![
        ("unknown field", |v| v["extra"] = json!(1)),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.review-output/v2")
        }),
        ("unknown finding field", |v| {
            v["findings"][0]["extra"] = json!(1)
        }),
        ("gap outside the allowlist", |v| {
            v["gaps"] = json!(["because_i_said_so"])
        }),
        ("severity P3", |v| {
            v["findings"][0]["severity"] = json!("P3")
        }),
        ("unknown setup", |v| v["setup"] = json!("everything")),
        ("unknown run_source", |v| v["run_source"] = json!("human")),
        ("line 0", |v| v["findings"][0]["anchor"]["line"] = json!(0)),
        ("anchor line above u32", |v| {
            v["findings"][0]["anchor"]["line"] = json!(4_294_967_296_u64)
        }),
        ("citation line above u32", |v| {
            v["findings"][0]["citations"][0]["line"] = json!(4_294_967_296_u64)
        }),
        ("latency above 2^53-1", |v| {
            v["measurements"]["latency_ms"] = json!(9_007_199_254_740_992_u64)
        }),
        ("tokens above 2^53-1", |v| {
            v["measurements"]["tokens"] = json!(9_007_199_254_740_992_u64)
        }),
        ("short rev", |v| {
            v["findings"][0]["anchor"]["rev"] = json!("abc123")
        }),
        ("step: without a name", |v| {
            v["findings"][0]["anchor"]["rev"] = json!("step:")
        }),
        ("rev that looks like an option", |v| {
            v["findings"][0]["anchor"]["rev"] = json!("--all")
        }),
    ];
    all.extend(review_output_citation_mutations());
    all
}

fn review_output_citation_mutations() -> Vec<Mutation> {
    let mut all: Vec<Mutation> = vec![
        ("unknown citation kind", |v| {
            v["findings"][0]["citations"][0]["kind"] = json!("memory")
        }),
        ("code citation without line", |v| {
            drop_key(&mut v["findings"][0]["citations"][0], "line")
        }),
        ("evidence citation with extra field", |v| {
            v["findings"][0]["citations"][1]["extra"] = json!(1)
        }),
        ("missing snapshot", |v| drop_key(v, "snapshot")),
        ("missing measurements field", |v| {
            drop_key(&mut v["measurements"], "tokens")
        }),
        ("negative cost", |v| {
            v["measurements"]["cost_usd"] = json!(-1)
        }),
        ("unknown frozen field", |v| v["frozen"]["extra"] = json!(1)),
        ("offset as_of", |v| {
            v["as_of"] = json!("2026-01-05T00:00:00+01:00")
        }),
        ("missing diff head", |v| drop_key(&mut v["diff"], "head")),
        ("empty finding title", |v| {
            v["findings"][0]["title"] = json!("")
        }),
        ("missing outward_draft", |v| drop_key(v, "outward_draft")),
        ("open question not text", |v| {
            v["open_questions"] = json!([1])
        }),
        ("anchor path escapes", |v| {
            v["findings"][0]["anchor"]["path"] = json!("../x")
        }),
    ];
    all.extend(review_output_withdrawn_mutations());
    all
}

fn review_output_withdrawn_mutations() -> Vec<Mutation> {
    vec![
        (
            "withdrawn without reason",
            |v| v["withdrawn"] = json!([{"concern": "c", "anchor": v["findings"][0]["anchor"].clone(), "citations": []}]),
        ),
        ("withdrawn with unknown field", |v| {
            v["withdrawn"] = json!([{"concern": "c", "reason": "r", "extra": 1,
                "anchor": v["findings"][0]["anchor"].clone(), "citations": []}])
        }),
    ]
}

#[test]
fn review_output_accepts_the_shapes_the_format_allows() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let edits: [(&str, Edit); 6] = [
        ("largest line and measurements", |v, _| {
            v["findings"][0]["anchor"]["line"] = json!(4_294_967_295_u64);
            v["findings"][0]["citations"][0]["line"] = json!(4_294_967_295_u64);
            v["measurements"]["latency_ms"] = json!(9_007_199_254_740_991_u64);
            v["measurements"]["tokens"] = json!(9_007_199_254_740_991_u64);
        }),
        ("sha rev", |v, sha| {
            v["findings"][0]["anchor"]["rev"] = json!(sha)
        }),
        ("step rev", |v, _| {
            v["findings"][0]["anchor"]["rev"] = json!("step:init")
        }),
        ("no id", |v, _| drop_key(&mut v["findings"][0], "id")),
        ("evidence without locator", |v, _| {
            drop_key(&mut v["findings"][0]["citations"][1], "locator")
        }),
        ("null snapshot and numbers", |v, _| {
            v["snapshot"] = json!(null);
            v["measurements"] = json!({"latency_ms": 12, "tokens": 340, "cost_usd": 0.02});
        }),
    ];
    for (label, edit) in edits {
        let mut value = fixture("review-output");
        edit(&mut value, sha);
        assert!(
            schema_for("review-output").is_valid(&value),
            "{label}: schema"
        );
        assert!(rust_accepts("review-output", &value), "{label}: parser");
    }
}

#[test]
fn missing_visible_to_is_allowed_by_the_format_and_judged_at_visibility() {
    let mut value = fixture("external");
    drop_key(&mut value["evidence"][0], "visible_to");
    assert!(schema_for("external").is_valid(&value));
    assert!(rust_accepts("external", &value));
}

#[test]
fn schema_and_parser_reject_the_same_mutations() {
    let groups = [
        ("case", case_mutations()),
        ("case", case_frozen_audience_mutations()),
        ("history", history_mutations()),
        ("external", external_mutations()),
        ("external", external_policy_mutations()),
        ("external", external_epoch_mutations()),
        ("review-output", review_output_mutations()),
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
