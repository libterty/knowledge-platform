//! Contract tests: the JSON Schemas, the synthetic examples and the Rust types must agree.

// Test code. clippy.toml's allow-*-in-tests covers #[test] functions but not the helper functions
// of an integration test, so the same lints are relaxed for this file only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use jsonschema::{Registry, Validator};
use kb_contract::error::ContractError;
use kb_contract::schema_tag::{Record, decode};
use kb_contract::*;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn contracts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/v1")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn files_in(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(suffix))
        })
        .collect();
    files.sort();
    files
}

fn example(name: &str) -> Value {
    read_json(&contracts_dir().join("examples").join(name))
}

/// Every `<kind>.schema.json` with its Rust schema tag, one row per type.
fn kinds() -> Vec<(&'static str, &'static str)> {
    vec![
        ("repository", Repository::SCHEMA),
        ("source-binding", SourceBinding::SCHEMA),
        ("evidence", Evidence::SCHEMA),
        ("claim", Claim::SCHEMA),
        ("relation", Relation::SCHEMA),
        ("snapshot", Snapshot::SCHEMA),
        ("policy", Policy::SCHEMA),
        ("ingest-request", IngestRequest::SCHEMA),
        ("ingest-response", IngestResponse::SCHEMA),
        ("query-request", QueryRequest::SCHEMA),
        ("query-response", QueryResponse::SCHEMA),
        ("revoke-request", RevokeRequest::SCHEMA),
        ("revoke-response", RevokeResponse::SCHEMA),
        ("rebuild-request", RebuildRequest::SCHEMA),
        ("rebuild-response", RebuildResponse::SCHEMA),
        ("error", ErrorResponse::SCHEMA),
    ]
}

fn registry() -> Registry<'static> {
    let mut registry = Registry::new();
    let mut files = files_in(&contracts_dir(), ".schema.json");
    files.sort();
    for path in files {
        let schema = read_json(&path);
        let id = schema["$id"]
            .as_str()
            .unwrap_or_else(|| panic!("{} has no $id", path.display()))
            .to_owned();
        registry = registry.add(&id, schema).unwrap();
    }
    registry.prepare().unwrap()
}

fn validator(kind: &str, registry: &Registry<'_>) -> Validator {
    let schema = read_json(&contracts_dir().join(format!("{kind}.schema.json")));
    jsonschema::options()
        .with_registry(registry)
        .should_validate_formats(true)
        .build(&schema)
        .unwrap_or_else(|e| panic!("{kind} schema does not compile: {e}"))
}

fn kind_of(value: &Value) -> String {
    let tag = value["schema"].as_str().expect("example has a schema tag");
    tag.split('/').next().unwrap().to_owned()
}

/// Reads `value` as its Rust type and writes it back. The result must equal the input.
fn round_trip<T: Record + DeserializeOwned + serde::Serialize>(
    value: &Value,
) -> Result<(), ContractError> {
    let record: T = decode(value)?;
    assert_eq!(
        &serde_json::to_value(&record).unwrap(),
        value,
        "round trip changed the document"
    );
    Ok(())
}

fn read_as_its_type(value: &Value) -> Result<(), ContractError> {
    match kind_of(value).as_str() {
        "repository" => round_trip::<Repository>(value),
        "source-binding" => round_trip::<SourceBinding>(value),
        "evidence" => round_trip::<Evidence>(value),
        "claim" => round_trip::<Claim>(value),
        "relation" => round_trip::<Relation>(value),
        "snapshot" => round_trip::<Snapshot>(value),
        "policy" => round_trip::<Policy>(value),
        "ingest-request" => round_trip::<IngestRequest>(value),
        "ingest-response" => round_trip::<IngestResponse>(value),
        "query-request" => round_trip::<QueryRequest>(value),
        "query-response" => round_trip::<QueryResponse>(value),
        "revoke-request" => round_trip::<RevokeRequest>(value),
        "revoke-response" => round_trip::<RevokeResponse>(value),
        "rebuild-request" => round_trip::<RebuildRequest>(value),
        "rebuild-response" => round_trip::<RebuildResponse>(value),
        "error" => round_trip::<ErrorResponse>(value),
        other => panic!("no Rust type for kind {other}"),
    }
}

/// Examples that are valid v1 documents. `*.v2.json` is the deliberate exception.
fn valid_examples() -> Vec<(String, Value)> {
    files_in(&contracts_dir().join("examples"), ".json")
        .into_iter()
        .filter(|p| !p.to_string_lossy().ends_with(".v2.json"))
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                read_json(&p),
            )
        })
        .collect()
}

#[test]
fn every_kind_has_a_schema_file_and_at_least_one_example() {
    let examples = valid_examples();
    for (kind, _) in kinds() {
        assert!(
            contracts_dir()
                .join(format!("{kind}.schema.json"))
                .is_file(),
            "{kind}.schema.json"
        );
        assert!(
            examples.iter().any(|(_, v)| kind_of(v) == kind),
            "no example for {kind}"
        );
    }
    assert!(contracts_dir().join("common.schema.json").is_file());
}

#[test]
fn every_example_validates_against_its_schema_with_formats_on() {
    let registry = registry();
    for (name, value) in valid_examples() {
        let errors: Vec<String> = validator(&kind_of(&value), &registry)
            .iter_errors(&value)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect();
        assert!(errors.is_empty(), "{name}: {errors:?}");
    }
}

#[test]
fn every_example_survives_a_round_trip_through_its_rust_type() {
    for (name, value) in valid_examples()
        .into_iter()
        .filter(|(n, _)| n != "evidence.future-field.json")
    {
        read_as_its_type(&value).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn a_field_this_version_does_not_know_is_dropped_on_write_not_kept() {
    let future = example("evidence.future-field.json");
    let evidence: Evidence = decode(&future).unwrap();
    assert_eq!(
        serde_json::to_value(&evidence).unwrap(),
        example("evidence.tracker-east.json")
    );
}

#[test]
fn a_document_with_an_added_field_is_still_read() {
    let value = example("evidence.future-field.json");
    let known = example("evidence.tracker-east.json");
    assert!(value.as_object().unwrap().len() > known.as_object().unwrap().len());
    let evidence: Evidence = decode(&value).unwrap();
    assert_eq!(
        evidence.evidence_id.as_str(),
        known["evidence_id"].as_str().unwrap()
    );
    // The schema does not forbid extra fields either.
    assert!(validator("evidence", &registry()).is_valid(&value));
}

/// An old client that only knows a few fields. It must still read a newer document.
#[derive(Debug, Deserialize)]
struct MinimalEvidence {
    schema: String,
    evidence_id: String,
    locator: String,
}

#[test]
fn an_old_client_with_fewer_fields_reads_current_and_future_documents() {
    for name in ["evidence.tracker-east.json", "evidence.future-field.json"] {
        let value = example(name);
        let minimal: MinimalEvidence = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(minimal.schema, "evidence/v1");
        assert_eq!(minimal.evidence_id, value["evidence_id"].as_str().unwrap());
        assert!(minimal.locator.starts_with("https://"));
    }
}

#[test]
fn an_unknown_major_version_is_a_clear_error() {
    let value = example("evidence.v2.json");
    assert_eq!(
        decode::<Evidence>(&value).unwrap_err(),
        ContractError::UnsupportedMajor {
            kind: "evidence".into(),
            major: 2
        }
    );
    assert!(!validator("evidence", &registry()).is_valid(&value));
}

#[test]
fn a_foreign_kind_and_a_missing_tag_are_errors() {
    let claim = example("claim.json");
    assert!(matches!(
        decode::<Evidence>(&claim),
        Err(ContractError::WrongKind { .. })
    ));
    let mut no_tag = example("evidence.tracker-east.json");
    no_tag.as_object_mut().unwrap().remove("schema");
    assert_eq!(
        decode::<Evidence>(&no_tag).unwrap_err(),
        ContractError::MissingSchema
    );
    assert!(!validator("evidence", &registry()).is_valid(&no_tag));
}

#[test]
fn each_schema_pins_the_tag_its_rust_type_writes() {
    for (kind, tag) in kinds() {
        let schema = read_json(&contracts_dir().join(format!("{kind}.schema.json")));
        assert_eq!(
            schema["properties"]["schema"]["const"],
            json!(tag),
            "{kind}"
        );
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("schema")),
            "{kind} must require the schema tag"
        );
    }
}

fn property_names(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(props)) = map.get("properties") {
                out.extend(props.keys().cloned());
            }
            map.values().for_each(|v| property_names(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| property_names(v, out)),
        _ => {}
    }
}

#[test]
fn evidence_has_no_pull_request_fields() {
    let mut names = Vec::new();
    property_names(
        &read_json(&contracts_dir().join("evidence.schema.json")),
        &mut names,
    );
    property_names(
        &read_json(&contracts_dir().join("common.schema.json")),
        &mut names,
    );
    assert!(
        names.iter().any(|n| n == "evidence_id"),
        "the walk found the properties"
    );
    for name in names {
        assert!(
            !name.starts_with("pr_") && !name.contains("pull_request"),
            "{name}"
        );
    }
    let evidence = example("evidence.tracker-east.json");
    for key in evidence.as_object().unwrap().keys() {
        assert!(
            !key.starts_with("pr_") && !key.contains("pull_request"),
            "{key}"
        );
    }
}

#[test]
fn review_and_onboarding_queries_return_the_same_evidence() {
    let review_request = example("query-request.review.json");
    let onboarding_request = example("query-request.onboarding.json");
    assert!(review_request.get("revision").is_some());
    assert!(onboarding_request.get("revision").is_none());
    let onboarding_text = onboarding_request.to_string();
    assert!(!onboarding_text.contains("pr_") && !onboarding_text.contains("pull_request"));

    let review = example("query-response.review.json");
    let onboarding = example("query-response.onboarding.json");
    assert_eq!(
        review["items"][0]["evidence"],
        onboarding["items"][0]["evidence"]
    );
    assert_eq!(
        review["items"][0]["evidence"],
        example("evidence.tracker-east.json")
    );
}

#[test]
fn the_same_issue_number_in_two_bindings_is_two_pieces_of_evidence() {
    let east: Evidence = decode(&example("evidence.tracker-east.json")).unwrap();
    let west: Evidence = decode(&example("evidence.tracker-west.json")).unwrap();
    assert_eq!(
        (east.binding.as_str(), west.binding.as_str()),
        ("tracker-east", "tracker-west")
    );
    assert_eq!(east.object.native_id, "42");
    assert_eq!(east.object.native_id, west.object.native_id);
    assert_ne!(east.evidence_id, west.evidence_id);
}

#[test]
fn evidence_ids_follow_the_published_test_vectors() {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let scope: Scope = serde_json::from_value(case["scope"].clone()).unwrap();
        let object: Object = serde_json::from_value(case["object"].clone()).unwrap();
        let bytes = evidence_id_preimage(&scope, case["binding"].as_str().unwrap(), &object);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            case["preimage_hex"].as_str().unwrap(),
            "{}",
            case["name"]
        );
        EvidenceId::parse(case["evidence_id"].as_str().unwrap()).unwrap();
    }
    // The examples carry the IDs the vectors give for their inputs.
    for (name, file) in [
        ("tracker-east issue 42", "evidence.tracker-east.json"),
        ("tracker-west issue 42", "evidence.tracker-west.json"),
    ] {
        let case = cases.iter().find(|c| c["name"] == name).unwrap();
        assert_eq!(case["evidence_id"], example(file)["evidence_id"], "{file}");
    }
}

fn mutate(path: &[&str], value: Option<Value>) -> Value {
    let mut doc = example("evidence.tracker-east.json");
    let mut node = &mut doc;
    for key in &path[..path.len() - 1] {
        node = node.get_mut(*key).unwrap();
    }
    let map: &mut Map<String, Value> = node.as_object_mut().unwrap();
    match value {
        Some(v) => map.insert((*path.last().unwrap()).to_owned(), v),
        None => map.remove(*path.last().unwrap()),
    };
    doc
}

/// `(name, path to the field, new value)`. `Value::Null` removes the field.
type Edit = (&'static str, &'static [&'static str], Value);

fn bad_evidence() -> Vec<Edit> {
    let code = |rev: String| json!({"type": "file", "native_id": "a.rs", "revision": rev});
    let long = format!("https://a.example/{}", "x".repeat(2048));
    let upper = format!("sha256:{}", "A".repeat(64));
    vec![
        (
            "javascript locator",
            &["locator"],
            json!("javascript:alert(1)"),
        ),
        ("ftp locator", &["locator"], json!("ftp://a.example/x")),
        (
            "userinfo locator",
            &["locator"],
            json!("https://user@a.example/x"),
        ),
        (
            "space in locator",
            &["locator"],
            json!("https://a.example/a b"),
        ),
        (
            "control in locator",
            &["locator"],
            json!("https://a.example/a\u{1}b"),
        ),
        ("long locator", &["locator"], json!(long)),
        ("sha1 digest", &["content_digest"], json!("sha1:abc")),
        ("upper digest", &["content_digest"], json!(upper)),
        ("short evidence id", &["evidence_id"], json!("ev-42")),
        (
            "offset time",
            &["retrieved_at"],
            json!("2026-01-04T08:00:00+00:00"),
        ),
        ("date only", &["recorded_at"], json!("2026-01-04")),
        ("negative epoch", &["policy_epoch"], json!(-1)),
        ("missing binding", &["binding"], Value::Null),
        ("missing acl time", &["acl_checked_at"], Value::Null),
        ("missing event time", &["event_time"], Value::Null),
        ("short code revision", &["object"], code("a".repeat(39))),
        ("upper code revision", &["object"], code("A".repeat(40))),
        ("empty fragment", &["object", "fragment"], json!("")),
        ("sensitivity not text", &["sensitivity"], json!(3)),
    ]
}

#[test]
fn schema_and_rust_types_reject_the_same_bad_evidence() {
    let registry = registry();
    let schema = validator("evidence", &registry);
    for (name, path, value) in bad_evidence() {
        let doc = mutate(path, (!value.is_null()).then_some(value));
        assert!(!schema.is_valid(&doc), "schema accepted: {name}");
        assert!(
            decode::<Evidence>(&doc).is_err(),
            "Rust type accepted: {name}"
        );
    }
}

#[test]
fn rules_json_schema_cannot_express_are_enforced_by_the_rust_types() {
    let doc = mutate(&["valid_to"], Some(json!("2026-01-01T00:00:00Z")));
    assert!(decode::<Evidence>(&doc).is_err());
}

#[test]
fn an_unknown_sensitivity_value_is_accepted_and_read_as_restricted() {
    let doc = mutate(&["sensitivity"], Some(json!("eyes-only")));
    assert!(validator("evidence", &registry()).is_valid(&doc));
    let evidence: Evidence = decode(&doc).unwrap();
    assert_eq!(evidence.sensitivity.effective(), Sensitivity::Restricted);
}

#[test]
fn an_unknown_claim_state_is_accepted_and_does_not_apply() {
    let mut doc = example("claim.json");
    doc["state"] = json!("quarantined");
    assert!(validator("claim", &registry()).is_valid(&doc));
    let claim: Claim = decode(&doc).unwrap();
    assert_eq!(claim.state, ClaimState::Unknown);
    assert!(!claim.state.applies());
    assert!(ClaimState::Approved.applies());
}

#[test]
fn ingest_batches_hold_one_to_one_hundred_items() {
    let registry = registry();
    let schema = validator("ingest-request", &registry);
    let valid = example("ingest-request.json");
    let item = valid["items"][0].clone();
    for (count, ok) in [(0, false), (1, true), (100, true), (101, false)] {
        let mut doc = valid.clone();
        doc["items"] = Value::Array(vec![item.clone(); count]);
        assert_eq!(schema.is_valid(&doc), ok, "schema, {count} items");
        assert_eq!(
            decode::<IngestRequest>(&doc).is_ok(),
            ok,
            "Rust, {count} items"
        );
    }
}

#[test]
fn a_binding_needs_a_positive_permission_age() {
    let registry = registry();
    let schema = validator("source-binding", &registry);
    let base = example("source-binding.tracker-east.json");
    for (value, ok) in [(json!(1), true), (json!(0), false), (json!(-5), false)] {
        let mut doc = base.clone();
        doc["max_permission_age_seconds"] = value.clone();
        assert_eq!(schema.is_valid(&doc), ok, "schema {value}");
        assert_eq!(decode::<SourceBinding>(&doc).is_ok(), ok, "Rust {value}");
    }
    let mut missing = base;
    missing
        .as_object_mut()
        .unwrap()
        .remove("max_permission_age_seconds");
    assert!(!schema.is_valid(&missing));
    assert!(decode::<SourceBinding>(&missing).is_err());
}

#[test]
fn relation_lines_start_at_one_and_confidence_is_a_fraction() {
    let registry = registry();
    let schema = validator("relation", &registry);
    let base = example("relation.json");
    let edits: [(&str, &str, Value); 4] = [
        ("location", "line_start", json!(0)),
        ("location", "line_end", json!(0)),
        ("", "confidence", json!(1.5)),
        ("", "confidence", json!(-0.1)),
    ];
    for (parent, key, value) in edits {
        let mut doc = base.clone();
        let target = if parent.is_empty() {
            &mut doc
        } else {
            &mut doc[parent]
        };
        target[key] = value;
        assert!(!schema.is_valid(&doc), "schema {key}");
        assert!(decode::<Relation>(&doc).is_err(), "Rust {key}");
    }
}

#[test]
fn error_codes_are_the_eight_documented_ones() {
    for code in [
        "unauthorized",
        "forbidden",
        "not_found",
        "invalid_request",
        "unsupported_schema_version",
        "conflict",
        "payload_too_large",
        "unsupported_audience",
    ] {
        let doc = json!({"schema": "error/v1", "error": {"code": code, "message": "m"}});
        assert!(
            validator("error", &registry()).is_valid(&doc),
            "schema {code}"
        );
        assert!(decode::<ErrorResponse>(&doc).is_ok(), "Rust {code}");
    }
    let doc = json!({"schema": "error/v1", "error": {"code": "teapot", "message": "m"}});
    assert!(decode::<ErrorResponse>(&doc).is_err());
}

#[test]
fn a_revoke_names_an_object_exactly_when_the_target_is_an_object() {
    let registry = registry();
    let schema = validator("revoke-request", &registry);
    let with_object = example("revoke-request.json");
    let mut binding_with_object = with_object.clone();
    binding_with_object["target"] = json!("binding");
    let mut object_without_object = with_object.clone();
    object_without_object
        .as_object_mut()
        .unwrap()
        .remove("object");
    let mut binding_only = binding_with_object.clone();
    binding_only.as_object_mut().unwrap().remove("object");
    for (doc, ok) in [
        (with_object, true),
        (binding_only, true),
        (binding_with_object, false),
        (object_without_object, false),
    ] {
        assert_eq!(schema.is_valid(&doc), ok, "schema: {doc}");
        assert_eq!(decode::<RevokeRequest>(&doc).is_ok(), ok, "Rust: {doc}");
    }
}

#[test]
fn queries_and_responses_check_what_they_carry() {
    let mut request = example("query-request.review.json");
    request["revision"] = json!("A".repeat(40));
    assert!(!validator("query-request", &registry()).is_valid(&request));
    assert!(decode::<QueryRequest>(&request).is_err());

    let mut response = example("query-response.review.json");
    response["items"][0]["evidence"]["locator"] = json!("javascript:alert(1)");
    assert!(!validator("query-response", &registry()).is_valid(&response));
    assert!(decode::<QueryResponse>(&response).is_err());

    let mut stale_nested = example("query-response.review.json");
    stale_nested["items"][0]["evidence"]["valid_to"] = json!("2026-01-01T00:00:00Z");
    assert!(decode::<QueryResponse>(&stale_nested).is_err());
}

#[test]
fn an_absent_snapshot_is_written_as_null() {
    let mut doc = example("query-response.onboarding.json");
    doc["snapshot"] = Value::Null;
    assert!(validator("query-response", &registry()).is_valid(&doc));
    let response: QueryResponse = decode(&doc).unwrap();
    assert!(response.snapshot.is_none());
    assert_eq!(serde_json::to_value(&response).unwrap(), doc);
}
