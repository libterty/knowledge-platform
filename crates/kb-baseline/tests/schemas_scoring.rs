// The JSON Schema files of labels and thresholds describe the same formats as the Rust parsers.
// Rust also checks what a schema cannot: unique label ids, line_end not before line_start, and the
// ceiling of 1 on the bound of a rate. Those are listed in each schema's description.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{case_dir, crate_dir, data_case_dir, read_json};
use kb_baseline::labels::Labels;
use kb_baseline::thresholds::Thresholds;
use serde_json::{Value, json};

fn schema_for(kind: &str) -> jsonschema::Validator {
    let schema = read_json(&crate_dir().join(format!("schemas/{kind}.v1.json")));
    jsonschema::validator_for(&schema).expect("schema compiles")
}

fn rust_accepts(kind: &str, value: &Value) -> bool {
    let text = value.to_string();
    match kind {
        "labels" => Labels::parse(&text).is_ok(),
        "thresholds" => Thresholds::parse(&text).is_ok(),
        other => panic!("unknown kind {other}"),
    }
}

fn labels_fixture() -> Value {
    read_json(&data_case_dir("gates").join("labels.json"))
}

fn thresholds_fixture() -> Value {
    read_json(&crate_dir().join("tests/data/report/thresholds.json"))
}

#[test]
fn fixture_files_pass_schema_and_parse() {
    let files = [
        ("labels", labels_fixture()),
        (
            "labels",
            read_json(&case_dir("event-dual-reader").join("labels.json")),
        ),
        ("thresholds", thresholds_fixture()),
        (
            "thresholds",
            read_json(&crate_dir().join("fixtures/thresholds.example.json")),
        ),
    ];
    for (kind, value) in files {
        assert!(schema_for(kind).is_valid(&value), "{kind}: schema");
        assert!(rust_accepts(kind, &value), "{kind}: parser");
    }
}

#[test]
fn schema_and_parser_both_accept_alternatives_with_or_without_anchor() {
    let alternative = json!([{"path": "a.py", "line_start": 1, "line_end": 2}]);
    let mut both = labels_fixture();
    both["labels"][0]["anchors"] = alternative.clone();
    let mut only = both.clone();
    only["labels"][0]
        .as_object_mut()
        .expect("object")
        .remove("anchor");
    for (name, value) in [("both", both), ("only anchors", only)] {
        assert!(schema_for("labels").is_valid(&value), "{name}: schema");
        assert!(rust_accepts("labels", &value), "{name}: parser");
    }
}

type Mutation = (&'static str, fn(&mut Value));

fn alternative_mutations() -> Vec<Mutation> {
    vec![
        ("empty anchors", |v| v["labels"][0]["anchors"] = json!([])),
        ("null anchor beside valid anchors", |v| {
            v["labels"][0]["anchor"] = json!(null);
            v["labels"][0]["anchors"] = json!([{"path": "a.py", "line_start": 1, "line_end": 2}]);
        }),
        ("null anchors", |v| v["labels"][0]["anchors"] = json!(null)),
        ("null required_citations", |v| {
            v["labels"][0]["required_citations"] = json!(null)
        }),
        ("no anchor and no anchors", |v| {
            v["labels"][0]
                .as_object_mut()
                .expect("object")
                .remove("anchor");
        }),
        ("unknown field in an alternative", |v| {
            v["labels"][0]["anchors"] =
                json!([{"path": "a.py", "line_start": 1, "line_end": 1, "extra": 1}]);
        }),
        ("line_start 0 in an alternative", |v| {
            v["labels"][0]["anchors"] = json!([{"path": "a.py", "line_start": 0, "line_end": 1}]);
        }),
        ("escaping path in an alternative", |v| {
            v["labels"][0]["anchors"] = json!([{"path": "../x", "line_start": 1, "line_end": 1}]);
        }),
    ]
}

fn keyword_mutations() -> Vec<Mutation> {
    vec![
        ("report label without keywords", |v| {
            v["labels"][0]
                .as_object_mut()
                .expect("object")
                .remove("keywords");
        }),
        ("empty keywords", |v| v["labels"][0]["keywords"] = json!([])),
        ("null keywords", |v| {
            v["labels"][0]["keywords"] = json!(null)
        }),
        ("empty keyword", |v| {
            v["labels"][0]["keywords"] = json!([""])
        }),
        ("blank keyword", |v| {
            v["labels"][0]["keywords"] = json!([" "])
        }),
        ("keyword that is not text", |v| {
            v["labels"][0]["keywords"] = json!([1])
        }),
        ("keyword with a non-ASCII letter", |v| {
            v["labels"][0]["keywords"] = json!(["caf\u{e9}"])
        }),
        ("keyword with a control character", |v| {
            v["labels"][0]["keywords"] = json!(["a\tb"])
        }),
        ("keywords on a suppress label", |v| {
            v["labels"][1]["kind"] = json!("suppress");
            v["labels"][1]["keywords"] = json!(["x"]);
        }),
        ("keywords on a withdraw label", |v| {
            v["labels"][1]["keywords"] = json!(["x"])
        }),
    ]
}

fn labels_mutations() -> Vec<Mutation> {
    let own: Vec<Mutation> = vec![
        ("unknown field", |v| v["extra"] = json!(1)),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.labels/v2")
        }),
        ("other kind", |v| v["schema"] = json!("kb-baseline.case/v1")),
        ("missing case", |v| {
            v.as_object_mut().expect("object").remove("case");
        }),
        ("unknown label field", |v| {
            v["labels"][0]["extra"] = json!(1)
        }),
        ("unknown kind", |v| v["labels"][0]["kind"] = json!("maybe")),
        ("uppercase id", |v| v["labels"][0]["id"] = json!("Bad Id")),
        ("empty id", |v| v["labels"][0]["id"] = json!("")),
        ("line_start 0", |v| {
            v["labels"][0]["anchor"]["line_start"] = json!(0)
        }),
        ("unknown anchor field", |v| {
            v["labels"][0]["anchor"]["extra"] = json!(1)
        }),
        ("escaping path", |v| {
            v["labels"][0]["anchor"]["path"] = json!("../x")
        }),
        ("citations on a withdraw label", |v| {
            v["labels"][1]["required_citations"] =
                json!([{"kind": "evidence", "evidence_id": "ev-42-v3"}]);
        }),
        ("empty required_citations", |v| {
            v["labels"][0]["required_citations"] = json!([])
        }),
        ("empty required_citations on a suppress label", |v| {
            v["labels"][1]["required_citations"] = json!([]);
        }),
        ("sha in a label citation", |v| {
            v["labels"][0]["required_citations"][0]["rev"] =
                json!("0123456789abcdef0123456789abcdef01234567");
        }),
        ("locator in a label citation", |v| {
            v["labels"][0]["required_citations"][1]["locator"] = json!("https://x.invalid");
        }),
    ];
    own.into_iter()
        .chain(keyword_mutations())
        .chain(alternative_mutations())
        .collect()
}

fn thresholds_mutations() -> Vec<Mutation> {
    vec![
        ("unknown field", |v| v["extra"] = json!(1)),
        ("major version 2", |v| {
            v["schema"] = json!("kb-baseline.thresholds/v2")
        }),
        ("confidence 0.8", |v| v["confidence"] = json!(0.8)),
        ("confidence as text", |v| v["confidence"] = json!("0.95")),
        ("missing confidence", |v| {
            v.as_object_mut().expect("object").remove("confidence");
        }),
        ("unknown rule field", |v| v["rules"][0]["extra"] = json!(1)),
        ("unknown metric", |v| {
            v["rules"][0]["metric"] = json!("vibes")
        }),
        ("unknown setup", |v| {
            v["rules"][0]["setup"] = json!("remote")
        }),
        ("no bound", |v| {
            v["rules"][0]
                .as_object_mut()
                .expect("object")
                .remove("at_least");
        }),
        ("two bounds", |v| v["rules"][0]["at_most"] = json!(0.9)),
        ("negative bound", |v| {
            v["rules"][0]["at_least"] = json!(-0.1)
        }),
        ("negative max_regressed", |v| v["max_regressed"] = json!(-1)),
        ("fractional max_regressed", |v| {
            v["max_regressed"] = json!(0.5)
        }),
    ]
}

#[test]
fn schema_and_parser_reject_the_same_mutations() {
    let groups = [
        ("labels", labels_fixture(), labels_mutations()),
        ("thresholds", thresholds_fixture(), thresholds_mutations()),
    ];
    for (kind, fixture, mutations) in groups {
        for (label, mutate) in mutations {
            let mut value = fixture.clone();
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
