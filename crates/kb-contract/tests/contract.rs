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
        ("checkpoint-request", CheckpointRequest::SCHEMA),
        ("checkpoint-response", CheckpointResponse::SCHEMA),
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

/// Reads `value` as its Rust type. With `exact`, writes it back and the result must equal the input.
fn round_trip<T: Record + DeserializeOwned + serde::Serialize>(
    value: &Value,
    exact: bool,
) -> Result<(), ContractError> {
    let record: T = decode(value)?;
    if exact {
        assert_eq!(
            &serde_json::to_value(&record).unwrap(),
            value,
            "round trip changed the document"
        );
    }
    Ok(())
}

fn read_as_its_type(value: &Value) -> Result<(), ContractError> {
    read_as(&kind_of(value), value, true)
}

/// Whether the Rust type of `kind` reads `value`, without checking the write-back. The kind is
/// passed in because a test may damage the `schema` field itself.
fn rust_accepts(kind: &str, value: &Value) -> bool {
    read_as(kind, value, false).is_ok()
}

fn read_as(kind: &str, value: &Value, exact: bool) -> Result<(), ContractError> {
    match kind {
        "repository" => round_trip::<Repository>(value, exact),
        "source-binding" => round_trip::<SourceBinding>(value, exact),
        "evidence" => round_trip::<Evidence>(value, exact),
        "claim" => round_trip::<Claim>(value, exact),
        "relation" => round_trip::<Relation>(value, exact),
        "snapshot" => round_trip::<Snapshot>(value, exact),
        "policy" => round_trip::<Policy>(value, exact),
        "ingest-request" => round_trip::<IngestRequest>(value, exact),
        "ingest-response" => round_trip::<IngestResponse>(value, exact),
        "query-request" => round_trip::<QueryRequest>(value, exact),
        "query-response" => round_trip::<QueryResponse>(value, exact),
        "revoke-request" => round_trip::<RevokeRequest>(value, exact),
        "revoke-response" => round_trip::<RevokeResponse>(value, exact),
        "rebuild-request" => round_trip::<RebuildRequest>(value, exact),
        "rebuild-response" => round_trip::<RebuildResponse>(value, exact),
        "checkpoint-request" => round_trip::<CheckpointRequest>(value, exact),
        "checkpoint-response" => round_trip::<CheckpointResponse>(value, exact),
        "error" => round_trip::<ErrorResponse>(value, exact),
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
    assert_eq!(east.object.native_id.as_str(), "42");
    assert_eq!(east.object.native_id, west.object.native_id);
    assert_ne!(east.evidence_id, west.evidence_id);
}

#[test]
fn evidence_ids_follow_the_published_test_vectors() {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 9);
    for case in cases {
        let scope: Scope = serde_json::from_value(case["scope"].clone()).unwrap();
        let source: Source = serde_json::from_value(case["source"].clone()).unwrap();
        let object: Object = serde_json::from_value(case["object"].clone()).unwrap();
        let bytes =
            evidence_id_preimage(&scope, &source, case["binding"].as_str().unwrap(), &object);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            case["preimage_hex"].as_str().unwrap(),
            "{}",
            case["name"]
        );
        EvidenceId::parse(case["evidence_id"].as_str().unwrap()).unwrap();
    }
    let ids: std::collections::HashSet<_> = cases.iter().map(|c| &c["evidence_id"]).collect();
    assert_eq!(ids.len(), cases.len(), "two vectors share an evidence ID");
}

#[test]
fn the_examples_carry_the_ids_and_preimages_the_vectors_give_for_their_inputs() {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let cases = vectors["cases"].as_array().unwrap();
    for (name, file) in [
        ("tracker-east issue 42", "evidence.tracker-east.json"),
        ("tracker-west issue 42", "evidence.tracker-west.json"),
        ("code file at a commit", "evidence.code.json"),
    ] {
        let case = cases.iter().find(|c| c["name"] == name).unwrap();
        let evidence: Evidence = decode(&example(file)).unwrap();
        assert_eq!(case["evidence_id"], example(file)["evidence_id"], "{file}");
        let bytes = evidence_id_preimage(
            &evidence.scope,
            &evidence.source,
            evidence.binding.as_str(),
            &evidence.object,
        );
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(case["preimage_hex"], json!(hex), "{file}");
    }
    // Every other place an example names this evidence uses the same ID.
    let east = example("evidence.tracker-east.json")["evidence_id"].clone();
    assert_eq!(
        example("ingest-response.json")["items"][0]["evidence_id"],
        east
    );
    assert_eq!(example("claim.json")["supporting_evidence"][0], east);
}

/// Every `ev-` ID written anywhere in `value`, with where it was found.
fn evidence_ids_in(value: &Value, at: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::String(s) if EvidenceId::parse(s).is_ok() => out.push((at.to_owned(), s.clone())),
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                evidence_ids_in(v, &format!("{at}/{i}"), out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                evidence_ids_in(v, &format!("{at}/{k}"), out);
            }
        }
        _ => {}
    }
}

/// Every object in `value` that is a whole `evidence/v1` record. A v2 record has a different shape,
/// so its ID is only looked up, not rebuilt.
fn evidence_records_in<'a>(value: &'a Value, out: &mut Vec<&'a Value>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| evidence_records_in(v, out)),
        Value::Object(map) => {
            let is_evidence = map
                .get("schema")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "evidence/v1");
            if is_evidence {
                out.push(value);
            }
            map.values().for_each(|v| evidence_records_in(v, out));
        }
        _ => {}
    }
}

fn preimage_hex(record: &Value) -> String {
    let scope: Scope = serde_json::from_value(record["scope"].clone()).unwrap();
    let source: Source = serde_json::from_value(record["source"].clone()).unwrap();
    let object: Object = serde_json::from_value(record["object"].clone()).unwrap();
    let bytes = evidence_id_preimage(
        &scope,
        &source,
        record["binding"].as_str().unwrap(),
        &object,
    );
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The preimage (hex) the vectors list for each evidence ID.
fn vector_preimages() -> std::collections::HashMap<String, String> {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let text = |c: &Value, key: &str| c[key].as_str().unwrap().to_owned();
    vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (text(c, "evidence_id"), text(c, "preimage_hex")))
        .collect()
}

/// The places that name evidence: the records, the two query responses, and the documents that
/// point at one.
const FILES_NAMING_EVIDENCE: [&str; 8] = [
    "evidence.code.json",
    "evidence.future-field.json",
    "evidence.v2.json",
    "query-response.onboarding.json",
    "query-response.review.json",
    "ingest-response.json",
    "claim.json",
    "relation.json",
];

/// `kb-contract` has no hash function, so an ID is checked by lookup: the vector file pairs each
/// ID with its preimage, and the preimage is rebuilt here from the record's own fields.
#[test]
fn every_evidence_id_in_every_example_is_one_the_vectors_account_for() {
    let preimages = vector_preimages();
    let (mut references, mut records) = (0, 0);
    let mut files_with_ids = std::collections::BTreeSet::new();
    for path in files_in(&contracts_dir().join("examples"), ".json") {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let doc = read_json(&path);

        let mut ids = Vec::new();
        evidence_ids_in(&doc, "", &mut ids);
        for (at, id) in &ids {
            references += 1;
            files_with_ids.insert(name.clone());
            assert!(
                preimages.contains_key(id.as_str()),
                "{name} {at}: {id} is not in the vectors"
            );
        }

        let mut found = Vec::new();
        evidence_records_in(&doc, &mut found);
        for record in found {
            records += 1;
            let id = record["evidence_id"].as_str().unwrap();
            assert_eq!(
                preimages.get(id),
                Some(&preimage_hex(record)),
                "{name}: the fields of {id} do not give the preimage the vectors list"
            );
        }
    }
    for file in FILES_NAMING_EVIDENCE {
        assert!(files_with_ids.contains(file), "{file} names no evidence ID");
    }
    assert!(references >= 10, "only {references} IDs found");
    assert!(records >= 6, "only {records} evidence records found");
}

#[test]
fn the_same_binding_and_object_on_two_source_instances_are_two_ids() {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let cases = vectors["cases"].as_array().unwrap();
    let find = |name: &str| cases.iter().find(|c| c["name"] == name).unwrap();
    let (one, other) = (
        find("tracker-east issue 42"),
        find("same binding and object on another source instance"),
    );
    for field in ["scope", "binding", "object"] {
        assert_eq!(one[field], other[field], "{field} must be the same");
    }
    assert_ne!(one["source"]["instance"], other["source"]["instance"]);
    assert_ne!(one["evidence_id"], other["evidence_id"]);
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
fn ingest_content_is_limited_in_bytes() {
    let registry = registry();
    let schema = validator("ingest-request", &registry);
    let base = example("ingest-request.json");
    let with = |content: String| {
        let mut doc = base.clone();
        doc["items"][0]["content"] = Value::String(content);
        doc
    };
    let limit = MAX_CONTENT_BYTES;
    // Text of one byte per character: schema and Rust agree on the limit.
    for (len, ok) in [(0, true), (limit, true), (limit + 1, false)] {
        let doc = with("a".repeat(len));
        assert_eq!(schema.is_valid(&doc), ok, "schema, {len} bytes");
        assert_eq!(
            decode::<IngestRequest>(&doc).is_ok(),
            ok,
            "Rust, {len} bytes"
        );
    }
    // Three bytes per character: the limit is in bytes, so Rust refuses what a character count lets through.
    let at = with("訂".repeat(limit / 3));
    assert!(decode::<IngestRequest>(&at).is_ok());
    let over = with("訂".repeat(limit / 3 + 1));
    assert!(decode::<IngestRequest>(&over).is_err());
    assert!(
        schema.is_valid(&over),
        "the schema counts characters, not bytes"
    );
    // The item that is over the limit fails the whole request, wherever it is.
    let mut last = base.clone();
    let item = base["items"][0].clone();
    last["items"] = json!([item.clone(), item]);
    last["items"][1]["content"] = Value::String("a".repeat(limit + 1));
    assert!(decode::<IngestRequest>(&last).is_err());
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
fn a_binding_lists_one_or_more_distinct_non_empty_purposes() {
    let registry = registry();
    let schema = validator("source-binding", &registry);
    let base = example("source-binding.tracker-east.json");
    for (value, ok) in [
        (json!(["review"]), true),
        (json!(["review", "onboarding"]), true),
        (json!([]), false),
        (json!(["review", "review"]), false),
        (json!([""]), false),
        (json!("review"), false),
        (json!(null), false),
    ] {
        let mut doc = base.clone();
        doc["purposes"] = value.clone();
        assert_eq!(schema.is_valid(&doc), ok, "schema {value}");
        assert_eq!(decode::<SourceBinding>(&doc).is_ok(), ok, "Rust {value}");
    }
    // The old single `purpose` is not accepted in place of the list.
    let mut old = base;
    let object = old.as_object_mut().unwrap();
    object.remove("purposes");
    object.insert("purpose".into(), json!("review"));
    assert!(!schema.is_valid(&old));
    assert!(decode::<SourceBinding>(&old).is_err());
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

/// The claims of one item, the way a connector sends them.
fn relations_doc() -> Value {
    example("ingest-request.relations.json")
}

fn both_judge(doc: &Value, ok: bool, what: &str) {
    let schema = validator("ingest-request", &registry());
    assert_eq!(schema.is_valid(doc), ok, "schema, {what}");
    assert_eq!(decode::<IngestRequest>(doc).is_ok(), ok, "Rust, {what}");
}

#[test]
fn an_ingest_item_holds_at_most_one_thousand_relation_claims() {
    let base = relations_doc();
    let claim = base["items"][0]["relations"][0].clone();
    for (count, ok) in [(0, true), (1, true), (1000, true), (1001, false)] {
        let mut doc = base.clone();
        doc["items"][0]["relations"] = Value::Array(vec![claim.clone(); count]);
        both_judge(&doc, ok, &format!("{count} claims"));
    }
    // The limit is per item: two full items are fine.
    let mut two = base.clone();
    let item = {
        let mut item = base["items"][0].clone();
        item["relations"] = Value::Array(vec![claim; 1000]);
        item
    };
    two["items"] = json!([item.clone(), item]);
    both_judge(&two, true, "two items of 1000 claims");
}

#[test]
fn a_relation_claim_breaks_the_same_rules_as_a_relation() {
    let base = relations_doc();
    let edits: [(&str, Value); 14] = [
        ("/items/0/relations/0/location/line_start", json!(0)),
        ("/items/0/relations/0/location/line_end", json!(0)),
        (
            "/items/0/relations/0/location/line_start",
            json!(4_294_967_296_u64),
        ),
        ("/items/0/relations/0/confidence", json!(1.5)),
        ("/items/0/relations/0/confidence", json!(-0.1)),
        ("/items/0/relations/0/confidence", json!("0.5")),
        ("/items/0/relations/0/resolution", json!("guess")),
        ("/items/0/relations/0/resolution", json!("Resolved")),
        ("/items/0/relations/0/type", json!("")),
        ("/items/0/relations/0/from/id", json!("")),
        ("/items/0/relations/0/to/kind", json!(null)),
        ("/items/0/relations/0/location/revision", json!("main")),
        ("/items/0/relations/0", json!(null)),
        ("/items/0/relations", json!({})),
    ];
    for (pointer, value) in edits {
        let doc = with_leaf(&base, pointer, value.clone());
        both_judge(&doc, false, &format!("{pointer} = {value}"));
    }
    for key in ["from", "to", "type", "location", "resolution", "confidence"] {
        let mut doc = base.clone();
        doc["items"][0]["relations"][0]
            .as_object_mut()
            .unwrap()
            .remove(key);
        both_judge(&doc, false, &format!("missing {key}"));
    }
    // Both ends of the confidence range, and a whole number, are values.
    for confidence in [json!(0), json!(0.0), json!(1), json!(1.0)] {
        let doc = with_leaf(&base, "/items/0/relations/0/confidence", confidence.clone());
        both_judge(&doc, true, &format!("confidence {confidence}"));
    }
}

/// The third kind of difference kept on purpose: a rule that compares two fields. The schema
/// checks each field alone, so Rust is the stricter side.
#[test]
fn rules_that_compare_fields_of_a_relation_claim_are_enforced_by_the_rust_types() {
    let schema = validator("ingest-request", &registry());
    let base = relations_doc();
    let mut backwards = base.clone();
    backwards["items"][0]["relations"][1]["location"]["line_start"] = json!(30);
    backwards["items"][0]["relations"][1]["location"]["line_end"] = json!(29);
    assert!(schema.is_valid(&backwards));
    assert!(
        decode::<IngestRequest>(&backwards).is_err(),
        "line_end < line_start"
    );

    // For code, the location revision is the object's revision.
    let mut other = base.clone();
    other["items"][0]["relations"][1]["location"]["revision"] = json!("b".repeat(40));
    assert!(schema.is_valid(&other));
    assert!(
        decode::<IngestRequest>(&other).is_err(),
        "code revision mismatch"
    );
    // The claim that is wrong fails the request, wherever it is.
    let mut first = base.clone();
    first["items"][0]["relations"][0]["location"]["revision"] = json!("c".repeat(64));
    assert!(decode::<IngestRequest>(&first).is_err());

    // Other objects keep the provider's own revision, so there is nothing to compare. A claim of
    // an issue still has to name a code revision.
    let mut issue = example("ingest-request.json");
    issue["items"][0]["relations"] = base["items"][0]["relations"].clone();
    both_judge(&issue, true, "claims of an issue at a code revision");
}

fn issue_doc() -> Value {
    example("ingest-request.relations-issue.json")
}

#[test]
fn a_claim_about_a_non_code_object_may_leave_out_its_location() {
    let base = issue_doc();
    assert!(base["items"][0]["object"]["type"] == "issue");
    assert!(base["items"][0]["relations"][0].get("location").is_none());
    both_judge(&base, true, "an issue claim without location");
    // With a location it is held to the rules of a relation, except the revision match.
    let location = relations_doc()["items"][0]["relations"][0]["location"].clone();
    let mut with = base.clone();
    with["items"][0]["relations"][0]["location"] = location;
    both_judge(&with, true, "an issue claim with a location");
    for (pointer, value) in [
        ("/items/0/relations/0/location/line_start", json!(0)),
        ("/items/0/relations/0/location/revision", json!("main")),
        ("/items/0/relations/0/location", json!(null)),
        ("/items/0/relations/0/location", json!({})),
    ] {
        let mut doc = with.clone();
        *doc.pointer_mut(pointer).unwrap() = value.clone();
        both_judge(&doc, false, &format!("{pointer} = {value}"));
    }
    let mut backwards = with.clone();
    backwards["items"][0]["relations"][0]["location"]["line_start"] = json!(30);
    backwards["items"][0]["relations"][0]["location"]["line_end"] = json!(29);
    assert!(decode::<IngestRequest>(&backwards).is_err());
}

#[test]
fn a_claim_about_a_code_object_needs_its_location() {
    // `commit`, `file` and `symbol` are the code objects (Object::is_code).
    for object_type in ["commit", "file", "symbol"] {
        let mut doc = relations_doc();
        doc["items"][0]["object"]["type"] = json!(object_type);
        if object_type == "commit" {
            // A commit is its own revision (the schema cannot compare the two fields).
            doc["items"][0]["object"]["native_id"] = doc["items"][0]["object"]["revision"].clone();
        }
        both_judge(&doc, true, object_type);
        doc["items"][0]["relations"][1]
            .as_object_mut()
            .unwrap()
            .remove("location");
        both_judge(
            &doc,
            false,
            &format!("{object_type} claim without location"),
        );
    }
    // Any other type may leave it out, even next to a claim that has one.
    let mut mixed = issue_doc();
    mixed["items"][0]["relations"] = json!([
        relations_doc()["items"][0]["relations"][0].clone(),
        issue_doc()["items"][0]["relations"][0].clone()
    ]);
    both_judge(
        &mixed,
        true,
        "an issue with one located and one unlocated claim",
    );
}

#[test]
fn an_ingested_commit_object_must_be_its_own_revision() {
    let mut doc = relations_doc();
    doc["items"][0]["object"]["type"] = json!("commit");
    // native_id is still a path: Rust refuses it, the schema cannot tell.
    assert!(
        validator("ingest-request", &registry()).is_valid(&doc),
        "the schema now refuses a commit whose id is not its revision, so the README note is out of date"
    );
    let err = decode::<IngestRequest>(&doc).expect_err("Rust refuses it");
    assert!(err.to_string().contains("native_id"), "{err}");
    let revision = doc["items"][0]["object"]["revision"].clone();
    doc["items"][0]["object"]["native_id"] = revision;
    both_judge(&doc, true, "commit whose id is its revision");
}

#[test]
fn a_conflict_error_may_name_the_item_that_conflicts() {
    let base = example("error.conflict-item.json");
    for (value, ok) in [
        (json!(0), true),
        (json!(99), true),
        (json!(4_294_967_295_u64), true),
        (json!(4_294_967_296_u64), false),
        (json!(-1), false),
        (json!("2"), false),
        (json!(null), false),
        (json!(1.5), false),
    ] {
        let mut doc = base.clone();
        doc["error"]["item"] = value.clone();
        let schema = validator("error", &registry()).is_valid(&doc);
        assert_eq!(schema, ok, "schema {value}");
        assert_eq!(decode::<ErrorResponse>(&doc).is_ok(), ok, "Rust {value}");
    }
    // Without it the error is as it was.
    let mut plain = base;
    plain["error"].as_object_mut().unwrap().remove("item");
    assert!(validator("error", &registry()).is_valid(&plain));
    assert!(decode::<ErrorResponse>(&plain).is_ok());
}

/// The service compares the confidence of a resend with the stored one by its bits. That is only
/// sound when every spelling of one number reads to the same bits. serde_json without its
/// `float_roundtrip` feature once did not promise it; this guards the version in use against the
/// standard library's correctly rounded parser, on the shortest form, 17 significant digits, the
/// exact expansion, and the cases next to a midpoint between two neighbours (where an inexact
/// parser goes wrong first).
#[test]
fn every_spelling_of_one_confidence_reads_to_the_same_bits() {
    let mut cases: Vec<String> = Vec::new();
    for v in [
        0.1_f64,
        0.3,
        0.7,
        0.9,
        0.5,
        1.0,
        0.0,
        0.055_172_241_254_906_496,
        1e-300,
    ] {
        cases.push(format!("{v}"));
        cases.push(format!("{v:.16e}"));
        cases.push(format!("{v:.60}"));
    }
    // 0.5 + 2^-54 is the midpoint between 0.5 and the next number up: it rounds to even (0.5),
    // and anything above it rounds up.
    cases.push("0.5000000000000000555111512312578270211815834045410156250".into());
    cases.push("0.50000000000000005551115123125782702118158340454101562501".into());
    cases.push("0.50000000000000005551115123125782702118158340454101562499".into());
    for text in cases {
        let from_json: f64 = serde_json::from_str(&text).unwrap();
        let from_std: f64 = text.parse().unwrap();
        assert_eq!(from_json.to_bits(), from_std.to_bits(), "{text}");
        // And through a claim.
        let mut doc = relations_doc();
        doc["items"][0]["relations"][0]["confidence"] = serde_json::from_str(&text).unwrap();
        let request: IngestRequest = decode(&doc).unwrap();
        let read = request.items[0].relations.as_ref().unwrap()[0].confidence;
        assert_eq!(read.to_bits(), from_std.to_bits(), "{text}");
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

    let mut not_a_revision = example("query-response.review.json");
    not_a_revision["revision"] = json!("main");
    assert!(!validator("query-response", &registry()).is_valid(&not_a_revision));
    assert!(decode::<QueryResponse>(&not_a_revision).is_err());

    let mut stale_nested = example("query-response.review.json");
    stale_nested["items"][0]["evidence"]["valid_to"] = json!("2026-01-01T00:00:00Z");
    assert!(decode::<QueryResponse>(&stale_nested).is_err());
}

#[test]
fn a_rebuild_request_may_leave_the_revision_out_but_not_make_one_up() {
    let mut request = example("rebuild-request.json");
    request.as_object_mut().unwrap().remove("revision");
    assert!(validator("rebuild-request", &registry()).is_valid(&request));
    let decoded: RebuildRequest = decode(&request).unwrap();
    assert!(decoded.revision.is_none());

    request["revision"] = json!("main");
    assert!(!validator("rebuild-request", &registry()).is_valid(&request));
    assert!(decode::<RebuildRequest>(&request).is_err());
}

#[test]
fn a_rebuild_request_may_say_it_is_for_the_default_branch_and_nothing_else_is_a_flag() {
    let mut request = example("rebuild-request.json");
    let decoded: RebuildRequest = decode(&request).unwrap();
    assert_eq!(decoded.default, Some(true));
    request.as_object_mut().unwrap().remove("default");
    assert!(validator("rebuild-request", &registry()).is_valid(&request));
    let decoded: RebuildRequest = decode(&request).unwrap();
    assert_eq!(decoded.default, None);

    for flag in [true, false] {
        request["default"] = json!(flag);
        assert!(validator("rebuild-request", &registry()).is_valid(&request));
        let decoded: RebuildRequest = decode(&request).unwrap();
        assert_eq!(decoded.default, Some(flag));
        assert_eq!(serde_json::to_value(&decoded).unwrap(), request);
    }
    for bad in [json!("yes"), json!(1), json!(null)] {
        request["default"] = bad;
        assert!(!validator("rebuild-request", &registry()).is_valid(&request));
        assert!(decode::<RebuildRequest>(&request).is_err());
    }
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

/// JSON pointers to every leaf of `value`: strings, numbers, booleans and nulls.
fn leaf_pointers(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => map
            .iter()
            .for_each(|(k, v)| leaf_pointers(v, &format!("{at}/{k}"), out)),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .for_each(|(i, v)| leaf_pointers(v, &format!("{at}/{i}"), out)),
        _ => out.push(at.to_owned()),
    }
}

/// Documents built from an example plus a vector, for what no example file carries.
fn variants() -> Vec<(String, Value)> {
    vec![(
        "evidence with an object fragment".to_owned(),
        fragment_variant(),
    )]
}

/// The east evidence record, rewritten to the published "with fragment" vector (which gives the
/// ID too), so a present `object.fragment` is reached by the walks that mutate every leaf.
fn fragment_variant() -> Value {
    let vectors = read_json(&contracts_dir().join("evidence-id.vectors.json"));
    let case = vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "with fragment")
        .unwrap();
    let mut doc = example("evidence.tracker-east.json");
    for key in ["evidence_id", "scope", "source", "binding", "object"] {
        doc[key] = case[key].clone();
    }
    doc
}

#[test]
fn the_fragment_variant_is_valid_on_both_sides() {
    let doc = fragment_variant();
    assert!(
        doc.pointer("/object/fragment")
            .is_some_and(Value::is_string)
    );
    assert!(validator("evidence", &registry()).is_valid(&doc));
    read_as_its_type(&doc).unwrap();
}

#[test]
fn the_empty_string_walk_reaches_the_object_fragment() {
    let leaves = leaves_where(Value::is_string);
    assert!(
        leaves
            .iter()
            .any(|(_, pointer, _)| pointer == "/object/fragment"),
        "no example or variant carries object.fragment"
    );
}

/// Every `(example, pointer)` whose leaf passes `keep`, with the document and the leaf.
fn leaves_where(keep: fn(&Value) -> bool) -> Vec<(String, String, Value)> {
    let mut found = Vec::new();
    for (name, doc) in valid_examples().into_iter().chain(variants()) {
        let mut pointers = Vec::new();
        leaf_pointers(&doc, "", &mut pointers);
        for pointer in pointers {
            if keep(doc.pointer(&pointer).unwrap()) {
                found.push((name.clone(), pointer, doc.clone()));
            }
        }
    }
    found
}

fn with_leaf(doc: &Value, pointer: &str, leaf: Value) -> Value {
    let mut changed = doc.clone();
    *changed.pointer_mut(pointer).unwrap() = leaf;
    changed
}

#[test]
fn an_empty_string_is_judged_the_same_by_the_schema_and_the_rust_types() {
    let registry = registry();
    let leaves = leaves_where(Value::is_string);
    // A floor, so a walk that silently finds nothing cannot pass.
    assert!(leaves.len() >= 250, "only {} string leaves", leaves.len());
    let mut differing = Vec::new();
    for (name, pointer, doc) in &leaves {
        let empty = with_leaf(doc, pointer, json!(""));
        let kind = kind_of(doc);
        let schema_says = validator(&kind, &registry).is_valid(&empty);
        if schema_says != rust_accepts(&kind, &empty) {
            differing.push(format!("{name} {pointer}: schema={schema_says}"));
        }
    }
    assert!(
        differing.is_empty(),
        "{} of {} paths differ:\n{}",
        differing.len(),
        leaves.len(),
        differing.join("\n")
    );
}

/// A difference between the schemas and the Rust types that is kept on purpose: JSON Schema
/// treats `5.0` as an integer, serde does not. The contract says an integer is written without a
/// fraction (contracts/README.md). A schema cannot say so (`multipleOf` and `type: integer` both
/// accept `5.0`), and the Rust side is the stricter one, so a document that passes the schema is
/// never read as something other than what the writer meant.
#[test]
fn an_integer_written_with_a_fraction_is_a_known_difference() {
    let registry = registry();
    let leaves = leaves_where(Value::is_u64);
    assert!(leaves.len() >= 20, "only {} integer leaves", leaves.len());
    for (name, pointer, doc) in &leaves {
        let n = doc.pointer(pointer).unwrap().as_u64().unwrap();
        #[allow(clippy::cast_precision_loss)]
        let fractional = with_leaf(doc, pointer, json!(n as f64));
        assert!(
            validator(&kind_of(doc), &registry).is_valid(&fractional),
            "the schema no longer accepts {name} {pointer} = {n}.0, so the README note is out of date"
        );
        assert!(
            !rust_accepts(&kind_of(doc), &fractional),
            "Rust accepted {name} {pointer} = {n}.0"
        );
    }
}

/// Largest integer a JSON validator that reads numbers as doubles still holds exactly (2^53 - 1).
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_U32: u64 = 4_294_967_295;

/// The largest value each integer field accepts. Written out here, not read from the schemas, so
/// a schema that loses its `maximum` fails instead of agreeing with itself.
fn integer_limit(field: &str) -> u64 {
    match field {
        "version" | "config_version" | "line_start" | "line_end" | "max_excerpt_chars"
        | "limit" | "deadline_ms" | "item" => MAX_U32,
        "generation"
        | "policy_epoch"
        | "epoch"
        | "max_permission_age_seconds"
        | "after"
        | "seq" => MAX_SAFE_INTEGER,
        other => panic!("integer field {other} has no limit in integer_limit"),
    }
}

fn with_integer(doc: &Value, pointer: &str, n: u64) -> Value {
    let (parent, field) = pointer.rsplit_once('/').unwrap();
    let mut changed = with_leaf(doc, pointer, json!(n));
    // `line_end` may not precede `line_start`, so a line number moves as a pair.
    if field.starts_with("line_") {
        for sibling in ["line_start", "line_end"] {
            *changed.pointer_mut(&format!("{parent}/{sibling}")).unwrap() = json!(n);
        }
    }
    changed
}

#[test]
fn every_integer_field_stops_at_the_same_limit_in_the_schema_and_in_rust() {
    let registry = registry();
    let leaves = leaves_where(Value::is_u64);
    assert!(leaves.len() >= 20, "only {} integer leaves", leaves.len());
    let mut problems = Vec::new();
    for (name, pointer, doc) in &leaves {
        let field = pointer.rsplit('/').next().unwrap();
        let limit = integer_limit(field);
        let kind = kind_of(doc);
        let schema = validator(&kind, &registry);
        for (n, ok) in [(limit, true), (limit + 1, false)] {
            let changed = with_integer(doc, pointer, n);
            let (schema_says, rust_says) =
                (schema.is_valid(&changed), rust_accepts(&kind, &changed));
            if schema_says != ok || rust_says != ok {
                problems.push(format!(
                    "{name} {pointer} = {n}: want {ok}, schema={schema_says}, rust={rust_says}"
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Integer fields the examples do not carry are still bounded: every `integer` in every schema
/// names a `maximum`, so a new field cannot slip in without one.
#[test]
fn every_integer_in_every_schema_has_a_maximum() {
    fn walk(value: &Value, at: &str, missing: &mut Vec<String>, seen: &mut usize) {
        match value {
            Value::Object(map) => {
                if map.get("type") == Some(&json!("integer")) {
                    *seen += 1;
                    if !map.contains_key("maximum") {
                        missing.push(at.to_owned());
                    }
                }
                for (k, v) in map {
                    walk(v, &format!("{at}/{k}"), missing, seen);
                }
            }
            Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    walk(v, &format!("{at}/{i}"), missing, seen);
                }
            }
            _ => {}
        }
    }
    let (mut missing, mut seen) = (Vec::new(), 0);
    for path in files_in(&contracts_dir(), ".schema.json") {
        walk(
            &read_json(&path),
            &path.display().to_string(),
            &mut missing,
            &mut seen,
        );
    }
    assert!(seen >= 15, "only {seen} integer schemas found");
    assert!(missing.is_empty(), "no maximum: {missing:?}");
}

/// `(name, text, accepted)` for `retrieved_at`: edges where the schema pattern, its `date-time`
/// format and the hand-written parser are easy to get out of step.
const TIME_EDGES: [(&str, &str, bool); 4] = [
    ("leap second", "2026-01-04T23:59:60Z", false),
    ("last second", "2026-01-04T23:59:59Z", true),
    ("second 61", "2026-01-04T23:59:61Z", false),
    ("lowercase t and z", "2026-01-04t08:00:00z", false),
];

/// `(name, text, accepted)` for `locator`.
const LOCATOR_EDGES: [(&str, &str, bool); 8] = [
    ("bom in path", "https://a.example/\u{feff}", false),
    ("bom as host", "https://\u{feff}/", false),
    ("line separator", "https://a.example/\u{2028}", false),
    ("no-break space", "https://a.example/\u{a0}", false),
    ("next line", "https://a.example/\u{85}", false),
    ("zero width space", "https://a.example/\u{200b}", true),
    ("empty path", "https://a.example", true),
    ("upper-case scheme", "HTTPS://a.example/", false),
];

/// Inputs both sides must judge alike.
#[test]
fn schema_and_rust_agree_on_time_and_locator_edges() {
    let registry = registry();
    let schema = validator("evidence", &registry);
    let times = TIME_EDGES
        .iter()
        .map(|&(n, t, ok)| (n, "retrieved_at", t, ok));
    let locators = LOCATOR_EDGES
        .iter()
        .map(|&(n, t, ok)| (n, "locator", t, ok));
    for (name, field, text, ok) in times.chain(locators) {
        let doc = mutate(&[field], Some(json!(text)));
        assert_eq!(schema.is_valid(&doc), ok, "schema: {name}");
        assert_eq!(decode::<Evidence>(&doc).is_ok(), ok, "Rust: {name}");
    }
}

#[test]
fn a_query_may_pin_a_snapshot_and_set_a_deadline() {
    let registry = registry();
    let schema = validator("query-request", &registry);
    let pinned = example("query-request.review.json");
    assert_eq!(pinned["snapshot"], json!({"generation": 8}));
    assert_eq!(pinned["deadline_ms"], json!(650));
    let request: QueryRequest = decode(&pinned).unwrap();
    assert_eq!(request.snapshot, Some(SnapshotRef { generation: 8 }));
    assert_eq!(
        request.deadline_ms.map(std::num::NonZeroU32::get),
        Some(650)
    );

    let mut optional = pinned.clone();
    let fields = optional.as_object_mut().unwrap();
    fields.remove("snapshot");
    fields.remove("deadline_ms");
    assert!(schema.is_valid(&optional) && decode::<QueryRequest>(&optional).is_ok());

    for (field, value) in [
        ("deadline_ms", json!(0)),
        ("deadline_ms", json!(-1)),
        ("deadline_ms", json!("650")),
        ("snapshot", json!({"generation": -1})),
        ("snapshot", json!({})),
        ("snapshot", json!("repo-17/g8")),
    ] {
        let mut doc = pinned.clone();
        doc[field] = value.clone();
        assert!(!schema.is_valid(&doc), "schema accepted {field} = {value}");
        assert!(
            decode::<QueryRequest>(&doc).is_err(),
            "Rust accepted {field} = {value}"
        );
    }
}

// ---- an optional field that is present may not be null ----

/// Follows a `$ref` such as `common.schema.json#/$defs/object` to the schema it names.
fn resolve_ref(reference: &str) -> Value {
    let (file, fragment) = reference.split_once('#').unwrap_or((reference, ""));
    let document = read_json(&contracts_dir().join(file));
    if fragment.is_empty() {
        document
    } else {
        document.pointer(fragment).unwrap().clone()
    }
}

/// `(instance pointer of the object, property)` for every property of `schema` that is not
/// required, following `$ref` and the first element of every array. Such a property may be left
/// out, and the schemas give it no `null` type, so writing `null` is an error.
fn optional_properties(schema: &Value, at: &str, out: &mut Vec<(String, String)>) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return optional_properties(&resolve_ref(reference), at, out);
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for (name, property) in properties {
            if !required.contains(&name.as_str()) {
                out.push((at.to_owned(), name.clone()));
            }
            optional_properties(property, &format!("{at}/{name}"), out);
        }
    }
    if let Some(items) = schema.get("items") {
        optional_properties(items, &format!("{at}/0"), out);
    }
}

/// Sets `parent/field` to null in `doc`; the schema and the Rust types must both refuse it.
fn assert_null_refused_by_both(
    kind: &str,
    registry: &Registry,
    doc: &Value,
    parent: &str,
    field: &str,
) {
    let mut with_null = doc.clone();
    with_null
        .pointer_mut(parent)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert(field.to_owned(), Value::Null);
    let schema_says = validator(kind, registry).is_valid(&with_null);
    let rust_says = rust_accepts(kind, &with_null);
    assert_eq!(
        schema_says, rust_says,
        "{kind} {parent}/{field} = null: schema={schema_says}, rust={rust_says}"
    );
    assert!(
        !schema_says,
        "{kind} {parent}/{field}: the schema accepts null"
    );
}

#[test]
fn an_optional_field_written_as_null_is_refused_by_the_schema_and_by_the_rust_types() {
    let registry = registry();
    let mut checked = Vec::new();
    let mut unreachable = Vec::new();
    for (kind, _) in kinds() {
        let schema = read_json(&contracts_dir().join(format!("{kind}.schema.json")));
        let mut fields = Vec::new();
        optional_properties(&schema, "", &mut fields);
        let documents: Vec<Value> = valid_examples()
            .into_iter()
            .chain(variants())
            .map(|(_, doc)| doc)
            .filter(|doc| kind_of(doc) == kind)
            .collect();
        for (parent, field) in fields {
            let reachable = documents.iter().find(|doc| {
                doc.pointer(&parent).is_some_and(Value::is_object)
                    && doc
                        .pointer(&format!("{parent}/{field}"))
                        .is_none_or(|v| !v.is_null())
            });
            let Some(doc) = reachable else {
                unreachable.push(format!("{kind} {parent}/{field}"));
                continue;
            };
            assert_null_refused_by_both(kind, &registry, doc, &parent, &field);
            checked.push(format!("{kind} {parent}/{field}"));
        }
    }
    assert!(
        unreachable.is_empty(),
        "no example reaches: {unreachable:?}"
    );
    // A floor, so a walk that silently finds nothing cannot pass.
    assert!(
        checked.len() >= 30,
        "only {} optional fields: {checked:?}",
        checked.len()
    );
}

/// The second kind of difference kept on purpose. Draft 2020-12 has no keyword that compares two
/// fields, so the schemas can only bound each field alone. Rust checks the pair.
#[test]
fn a_range_that_ends_before_it_starts_is_a_known_difference() {
    let evidence = mutate(&["valid_to"], Some(json!("2026-01-01T00:00:00Z")));
    assert!(validator("evidence", &registry()).is_valid(&evidence));
    assert!(decode::<Evidence>(&evidence).is_err());

    let mut doc = example("relation.json");
    doc["location"]["line_start"] = json!(20);
    doc["location"]["line_end"] = json!(10);
    assert!(
        validator("relation", &registry()).is_valid(&doc),
        "the schema now refuses line_end < line_start, so the README note is out of date"
    );
    assert!(decode::<Relation>(&doc).is_err());
}

/// `method` is optional, never null, and the schema and the Rust types hold the same pattern.
#[test]
fn a_relation_method_is_optional_and_follows_one_pattern() {
    let base = relations_doc();
    let pointer = "/items/0/relations/0/method";
    let long_ok = format!("a{}", "b".repeat(127));
    let long_bad = format!("a{}", "b".repeat(128));
    let good = [
        "text",
        "indexer:scip-rust",
        "tree-sitter/rust@0.24.2:use_alias",
        "0",
        long_ok.as_str(),
    ];
    for method in good {
        both_judge(&with_leaf(&base, pointer, json!(method)), true, method);
    }
    let bad = [
        json!(""),
        json!("Text"),
        json!("-text"),
        json!(".x"),
        json!("a b"),
        json!("a\n"),
        json!("tëxt"),
        json!("a+b"),
        json!(long_bad),
        json!(null),
        json!(1),
    ];
    for method in bad {
        let doc = with_leaf(&base, pointer, method.clone());
        both_judge(&doc, false, &method.to_string());
    }
    let mut without = base.clone();
    without["items"][0]["relations"][0]
        .as_object_mut()
        .unwrap()
        .remove("method");
    both_judge(&without, true, "no method");
}

#[test]
fn a_relation_method_is_checked_on_a_relation_too() {
    let registry = registry();
    let schema = validator("relation", &registry);
    let base = example("relation.json");
    assert!(schema.is_valid(&base) && decode::<Relation>(&base).is_ok());
    for method in [json!("Bad"), json!(""), json!(null)] {
        let mut doc = base.clone();
        doc["method"] = method.clone();
        assert!(!schema.is_valid(&doc), "schema {method}");
        assert!(decode::<Relation>(&doc).is_err(), "Rust {method}");
    }
    let mut doc = base;
    doc.as_object_mut().unwrap().remove("method");
    assert!(schema.is_valid(&doc) && decode::<Relation>(&doc).is_ok());
}

// ---- sync cursor (#6) ----

const MAX_POSITION_BYTES: usize = 1024;

/// Where a cursor position appears, as (example, pointer to the position, kind).
const POSITION_PLACES: [(&str, &str); 3] = [
    ("ingest-request.checkpoint.json", "/checkpoint/advance_to"),
    ("ingest-response.checkpoint.json", "/checkpoint/position"),
    ("checkpoint-response.json", "/position"),
];

#[test]
fn a_cursor_position_is_one_to_one_thousand_and_twenty_four_bytes() {
    let registry = registry();
    for (file, pointer) in POSITION_PLACES {
        let base = example(file);
        let kind = kind_of(&base);
        let schema = validator(&kind, &registry);
        assert!(base.pointer(pointer).is_some(), "{file} has no {pointer}");
        // One byte per character: schema and Rust agree on both limits.
        for (len, ok) in [
            (0, false),
            (1, true),
            (MAX_POSITION_BYTES, true),
            (MAX_POSITION_BYTES + 1, false),
        ] {
            let doc = with_leaf(&base, pointer, json!("p".repeat(len)));
            assert_eq!(schema.is_valid(&doc), ok, "schema, {file}, {len} bytes");
            assert_eq!(rust_accepts(&kind, &doc), ok, "Rust, {file}, {len} bytes");
        }
        // Three bytes per character: the limit is in bytes, so Rust refuses what a character
        // count lets through. Same kind of difference as ingest `content`.
        let at = with_leaf(&base, pointer, json!("訂".repeat(MAX_POSITION_BYTES / 3)));
        assert!(rust_accepts(&kind, &at), "{file}: 1023 bytes");
        let over = with_leaf(
            &base,
            pointer,
            json!("訂".repeat(MAX_POSITION_BYTES / 3 + 1)),
        );
        assert!(!rust_accepts(&kind, &over), "{file}: 1026 bytes");
        assert!(
            schema.is_valid(&over),
            "{file}: the schema counts characters"
        );
        // A position is text: nothing else reads as one.
        for bad in [json!(7), json!(true), json!(["a"]), json!({"a": 1})] {
            let doc = with_leaf(&base, pointer, bad.clone());
            assert!(!schema.is_valid(&doc), "schema {file} {bad}");
            assert!(!rust_accepts(&kind, &doc), "Rust {file} {bad}");
        }
    }
}

#[test]
fn a_checkpoint_needs_after_and_a_cursor_needs_seq() {
    let registry = registry();
    for (file, parent, field) in [
        ("ingest-request.checkpoint.json", "/checkpoint", "after"),
        ("ingest-response.checkpoint.json", "/checkpoint", "seq"),
        ("checkpoint-response.json", "", "seq"),
    ] {
        let base = example(file);
        let kind = kind_of(&base);
        let mut doc = base.clone();
        let holder = if parent.is_empty() {
            &mut doc
        } else {
            doc.pointer_mut(parent).unwrap()
        };
        holder.as_object_mut().unwrap().remove(field);
        assert!(!validator(&kind, &registry).is_valid(&doc), "schema {file}");
        assert!(!rust_accepts(&kind, &doc), "Rust {file}");
        // A number is the only thing they are: not text, not a fraction, not negative.
        for bad in [json!("3"), json!(-1), json!(1.5), json!(null)] {
            let pointer = format!("{parent}/{field}");
            let doc = with_leaf(&base, &pointer, bad.clone());
            assert!(!validator(&kind, &registry).is_valid(&doc), "{file} {bad}");
            assert!(!rust_accepts(&kind, &doc), "Rust {file} {bad}");
        }
    }
}

#[test]
fn after_zero_means_no_cursor_yet_and_advance_to_is_optional() {
    let registry = registry();
    let base = example("ingest-request.checkpoint.json");
    let schema = validator("ingest-request", &registry);
    let mut first = base.clone();
    first["checkpoint"] = json!({"after": 0, "advance_to": "page-1"});
    assert!(schema.is_valid(&first));
    let request: IngestRequest = decode(&first).unwrap();
    let checkpoint = request.checkpoint.unwrap();
    assert_eq!(checkpoint.after, 0);
    assert_eq!(checkpoint.advance_to.unwrap().as_str(), "page-1");
    // Without advance_to the request is a fence check only.
    let mut fence = base;
    fence["checkpoint"] = json!({"after": 4});
    assert!(schema.is_valid(&fence));
    let request: IngestRequest = decode(&fence).unwrap();
    assert!(request.checkpoint.unwrap().advance_to.is_none());
    assert_eq!(
        serde_json::to_value(decode::<IngestRequest>(&fence).unwrap()).unwrap(),
        fence
    );
}

#[test]
fn a_request_without_a_checkpoint_is_written_without_one() {
    let request: IngestRequest = decode(&example("ingest-request.json")).unwrap();
    assert!(request.checkpoint.is_none());
    assert!(
        serde_json::to_value(&request)
            .unwrap()
            .get("checkpoint")
            .is_none()
    );
    let response: IngestResponse = decode(&example("ingest-response.json")).unwrap();
    assert!(response.checkpoint.is_none());
    assert!(
        serde_json::to_value(&response)
            .unwrap()
            .get("checkpoint")
            .is_none()
    );
}

/// An older connector and an older server know neither field. The document with a checkpoint must
/// still read for a reader that only knows `schema` and `items`, and the same document without
/// the field must stay valid: the change is a minor one.
#[derive(Debug, Deserialize)]
struct OldIngestResponse {
    schema: String,
    items: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct OldIngestRequest {
    schema: String,
    items: Vec<Value>,
}

#[test]
fn a_reader_that_does_not_know_checkpoints_reads_a_document_that_has_one() {
    let response = example("ingest-response.checkpoint.json");
    let old: OldIngestResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(old.schema, "ingest-response/v1");
    assert_eq!(old.items.len(), 1);
    let request = example("ingest-request.checkpoint.json");
    let old: OldIngestRequest = serde_json::from_value(request.clone()).unwrap();
    assert_eq!(old.schema, "ingest-request/v1");
    assert_eq!(old.items.len(), request["items"].as_array().unwrap().len());
    // Without the field both documents are the v1 they always were.
    for (doc, kind) in [(response, "ingest-response"), (request, "ingest-request")] {
        let mut without = doc;
        without.as_object_mut().unwrap().remove("checkpoint");
        assert!(validator(kind, &registry()).is_valid(&without), "{kind}");
        assert!(rust_accepts(kind, &without), "{kind}");
    }
}

#[test]
fn a_checkpoint_request_names_nothing_but_its_schema() {
    let doc = example("checkpoint-request.json");
    assert_eq!(doc, json!({"schema": "checkpoint-request/v1"}));
    assert!(validator("checkpoint-request", &registry()).is_valid(&doc));
    assert!(decode::<CheckpointRequest>(&doc).is_ok());
    // Other fields are ignored, as everywhere in v1.
    let mut extra = doc;
    extra["binding"] = json!("another-binding");
    assert!(validator("checkpoint-request", &registry()).is_valid(&extra));
    assert!(decode::<CheckpointRequest>(&extra).is_ok());
}

#[test]
fn a_cursor_that_was_never_advanced_has_seq_zero_and_no_position() {
    let doc = json!({"schema": "checkpoint-response/v1", "seq": 0});
    assert!(validator("checkpoint-response", &registry()).is_valid(&doc));
    let response: CheckpointResponse = decode(&doc).unwrap();
    assert_eq!((response.seq, response.position), (0, None));
}

#[test]
fn a_checkpoint_conflict_is_a_conflict_without_an_item() {
    let doc = example("error.conflict-checkpoint.json");
    assert_eq!(doc["error"]["code"], "conflict");
    assert!(doc["error"].get("item").is_none());
    assert!(validator("error", &registry()).is_valid(&doc));
    assert!(decode::<ErrorResponse>(&doc).is_ok());
}

fn holder<'a>(doc: &'a mut Value, parent: &str) -> &'a mut Map<String, Value> {
    if parent.is_empty() {
        doc.as_object_mut().unwrap()
    } else {
        doc.pointer_mut(parent).unwrap().as_object_mut().unwrap()
    }
}

/// A cursor has a position exactly when it has advanced: seq 0 and no position, or seq 1 or more
/// and a position. The schema says it with if/then/else and Rust checks it, so both agree.
#[test]
fn a_cursor_has_a_position_exactly_when_its_seq_is_above_zero() {
    let registry = registry();
    for (file, parent) in [
        ("ingest-response.checkpoint.json", "/checkpoint"),
        ("checkpoint-response.json", ""),
    ] {
        let base = example(file);
        let kind = kind_of(&base);
        let schema = validator(&kind, &registry);
        // seq above 0 with a position: as the example is. Without it: refused.
        let mut without = base.clone();
        holder(&mut without, parent).remove("position");
        assert!(
            !schema.is_valid(&without),
            "schema {file}: seq > 0, no position"
        );
        assert!(
            !rust_accepts(&kind, &without),
            "Rust {file}: seq > 0, no position"
        );
        // seq 0 without a position: fine. With one: refused.
        let mut never = without.clone();
        holder(&mut never, parent).insert("seq".into(), json!(0));
        assert!(schema.is_valid(&never), "schema {file}: seq 0");
        assert!(rust_accepts(&kind, &never), "Rust {file}: seq 0");
        let mut odd = base.clone();
        holder(&mut odd, parent).insert("seq".into(), json!(0));
        assert!(
            !schema.is_valid(&odd),
            "schema {file}: seq 0 with a position"
        );
        assert!(
            !rust_accepts(&kind, &odd),
            "Rust {file}: seq 0 with a position"
        );
    }
}

// ---- snapshot sources (#6) ----

/// Where a list of snapshot sources appears, as (example, pointer to the list).
const SOURCES_PLACES: [(&str, &str); 2] = [
    ("snapshot.json", "/sources"),
    ("rebuild-response.json", "/sources"),
];

#[test]
fn a_source_of_a_snapshot_names_the_binding_its_position_and_its_seq() {
    for (file, pointer) in SOURCES_PLACES {
        let doc = example(file);
        let sources = doc.pointer(pointer).and_then(Value::as_array).unwrap();
        assert!(!sources.is_empty(), "{file} lists no source");
        for source in sources {
            assert!(source["seq"].as_u64().unwrap() >= 1, "{file}");
        }
        assert!(
            validator(&kind_of(&doc), &registry()).is_valid(&doc),
            "{file}"
        );
        assert!(rust_accepts(&kind_of(&doc), &doc), "{file}");
    }
    let snapshot: Snapshot = decode(&example("snapshot.json")).unwrap();
    let first = &snapshot.sources[0];
    assert_eq!(first.binding.as_str(), "scm-main");
    assert_eq!(first.checkpoint.as_str(), "cursor-100");
    assert_eq!(first.seq.map(std::num::NonZeroU64::get), Some(12));
}

#[test]
fn a_source_seq_is_an_integer_from_one_to_two_to_the_fifty_third_minus_one() {
    let registry = registry();
    for (file, list) in SOURCES_PLACES {
        let base = example(file);
        let kind = kind_of(&base);
        let schema = validator(&kind, &registry);
        let pointer = format!("{list}/0/seq");
        for (leaf, ok) in [
            (json!(1), true),
            (json!(9_007_199_254_740_991_u64), true),
            (json!(0), false),
            (json!(9_007_199_254_740_992_u64), false),
            (json!(-1), false),
            (json!(1.5), false),
            (json!("3"), false),
            (json!(null), false),
        ] {
            let doc = with_leaf(&base, &pointer, leaf.clone());
            assert_eq!(schema.is_valid(&doc), ok, "schema {file} {leaf}");
            assert_eq!(rust_accepts(&kind, &doc), ok, "Rust {file} {leaf}");
        }
    }
}

/// `seq` was added to a source as a minor change: a document written before it, and one that is
/// written again without it, are both valid.
#[test]
fn a_source_without_a_seq_is_still_read_and_written_back_without_one() {
    let mut doc = example("snapshot.json");
    for source in doc["sources"].as_array_mut().unwrap() {
        source.as_object_mut().unwrap().remove("seq");
    }
    assert!(validator("snapshot", &registry()).is_valid(&doc));
    let snapshot: Snapshot = decode(&doc).unwrap();
    assert!(snapshot.sources.iter().all(|source| source.seq.is_none()));
    assert_eq!(serde_json::to_value(&snapshot).unwrap(), doc);
}

#[test]
fn a_rebuild_response_may_leave_the_sources_out_and_an_empty_list_is_not_the_same() {
    let mut doc = example("rebuild-response.json");
    let with = doc.clone();
    doc.as_object_mut().unwrap().remove("sources");
    assert!(validator("rebuild-response", &registry()).is_valid(&doc));
    let response: RebuildResponse = decode(&doc).unwrap();
    assert!(response.sources.is_none());
    assert_eq!(serde_json::to_value(&response).unwrap(), doc);

    doc["sources"] = json!([]);
    assert!(validator("rebuild-response", &registry()).is_valid(&doc));
    let response: RebuildResponse = decode(&doc).unwrap();
    assert_eq!(response.sources, Some(Vec::new()));
    assert_eq!(serde_json::to_value(&response).unwrap(), doc);

    let response: RebuildResponse = decode(&with).unwrap();
    assert_eq!(response.sources.unwrap().len(), 2);
    for bad in [json!(null), json!("scm-main"), json!({})] {
        doc["sources"] = bad.clone();
        assert!(
            !validator("rebuild-response", &registry()).is_valid(&doc),
            "{bad}"
        );
        assert!(decode::<RebuildResponse>(&doc).is_err(), "{bad}");
    }
}

// ---- delete tombstones (#148) ----

#[test]
fn a_delete_names_an_object_without_a_revision_and_the_time_it_was_seen_gone() {
    let registry = registry();
    let schema = validator("ingest-request", &registry);
    let base = example("ingest-request.delete.json");
    assert!(schema.is_valid(&base));
    let request: IngestRequest = decode(&base).unwrap();
    let deletes = request.deletes.unwrap();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].object.native_id.as_str(), "42");
    for field in ["binding", "source", "object", "observed_at"] {
        let mut doc = base.clone();
        doc["deletes"][0].as_object_mut().unwrap().remove(field);
        assert!(!schema.is_valid(&doc), "schema without {field}");
        assert!(
            !rust_accepts("ingest-request", &doc),
            "Rust without {field}"
        );
    }
    for field in ["type", "native_id"] {
        let mut doc = base.clone();
        doc["deletes"][0]["object"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(!schema.is_valid(&doc), "schema without object.{field}");
        assert!(
            !rust_accepts("ingest-request", &doc),
            "Rust without object.{field}"
        );
    }
    // A fragment is optional; a revision is not part of what a delete names and is ignored.
    let mut doc = base.clone();
    doc["deletes"][0]["object"]["fragment"] = json!("comment-3");
    assert!(schema.is_valid(&doc) && rust_accepts("ingest-request", &doc));
    doc["deletes"][0]["object"]["revision"] = json!("9");
    assert!(schema.is_valid(&doc) && rust_accepts("ingest-request", &doc));
    let written = serde_json::to_value(decode::<IngestRequest>(&doc).unwrap()).unwrap();
    assert!(written["deletes"][0]["object"].get("revision").is_none());
}

#[test]
fn items_and_deletes_together_hold_one_to_one_hundred_entries() {
    let registry = registry();
    let schema = validator("ingest-request", &registry);
    let item = example("ingest-request.json")["items"][0].clone();
    let delete = example("ingest-request.delete.json")["deletes"][0].clone();
    let build = |items: usize, deletes: Option<usize>| {
        let mut doc = example("ingest-request.delete.json");
        // This test is about the lists, not the cursor: an advance-only batch has its own test.
        doc.as_object_mut().unwrap().remove("checkpoint");
        doc["items"] = Value::Array(vec![item.clone(); items]);
        match deletes {
            Some(n) => doc["deletes"] = Value::Array(vec![delete.clone(); n]),
            None => {
                doc.as_object_mut().unwrap().remove("deletes");
            }
        }
        doc
    };
    // (items, deletes, valid in Rust).
    for (items, deletes, ok) in [
        (0, Some(1), true),
        (0, Some(100), true),
        (1, Some(1), true),
        (0, None, false),
        (0, Some(0), false),
        (1, None, true),
        (50, Some(50), true),
        (100, Some(1), false),
        (1, Some(100), false),
        (0, Some(101), false),
    ] {
        assert_eq!(
            rust_accepts("ingest-request", &build(items, deletes)),
            ok,
            "Rust, {items} items {deletes:?} deletes"
        );
    }
    // Each list alone is bounded by the schema too, and an empty request never is valid.
    for (items, deletes, ok) in [
        (0, None, false),
        (0, Some(0), false),
        (0, Some(101), false),
        (101, None, false),
        (0, Some(100), true),
    ] {
        assert_eq!(
            schema.is_valid(&build(items, deletes)),
            ok,
            "schema, {items} items {deletes:?} deletes"
        );
    }
    // The one place the schema is looser than Rust: two lists that are fine alone and too long
    // together. JSON Schema cannot add two lengths.
    let over = build(100, Some(1));
    assert!(schema.is_valid(&over));
    assert!(!rust_accepts("ingest-request", &over));
}

#[test]
fn a_delete_result_is_deleted_or_unchanged_and_present_only_with_deletes() {
    let registry = registry();
    let schema = validator("ingest-response", &registry);
    let base = example("ingest-response.delete.json");
    assert!(schema.is_valid(&base) && rust_accepts("ingest-response", &base));
    for status in ["unchanged", "deleted"] {
        let doc = with_leaf(&base, "/deletes/0/status", json!(status));
        assert!(schema.is_valid(&doc) && rust_accepts("ingest-response", &doc));
    }
    for status in [json!("created"), json!(""), json!(null), json!(1)] {
        let doc = with_leaf(&base, "/deletes/0/status", status.clone());
        assert!(!schema.is_valid(&doc), "schema {status}");
        assert!(!rust_accepts("ingest-response", &doc), "Rust {status}");
    }
    // A request without deletes is answered without the field: it is not written as an empty list.
    let response: IngestResponse = decode(&example("ingest-response.json")).unwrap();
    assert!(response.deletes.is_none());
    assert!(
        serde_json::to_value(&response)
            .unwrap()
            .get("deletes")
            .is_none()
    );
}

/// An older connector and an older server know no `deletes`. Both documents still read for a
/// reader that only knows `schema` and `items`: the change is a minor one.
#[test]
fn a_reader_that_does_not_know_deletes_reads_a_document_that_has_them() {
    let request = example("ingest-request.delete.json");
    let old: OldIngestRequest = serde_json::from_value(request.clone()).unwrap();
    assert_eq!(old.schema, "ingest-request/v1");
    assert!(old.items.is_empty());
    let response = example("ingest-response.delete.json");
    let old: OldIngestResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(old.schema, "ingest-response/v1");
    let mut without = response;
    without.as_object_mut().unwrap().remove("deletes");
    assert!(validator("ingest-response", &registry()).is_valid(&without));
    // A v1 request with items and without the field stays valid, with it too.
    let mut plain = example("ingest-request.json");
    plain["deletes"] = request["deletes"].clone();
    assert!(validator("ingest-request", &registry()).is_valid(&plain));
    plain.as_object_mut().unwrap().remove("deletes");
    assert!(validator("ingest-request", &registry()).is_valid(&plain));
}

#[test]
fn a_response_with_deletes_holds_one_to_one_hundred_of_them_in_both_readers() {
    let registry = registry();
    let schema = validator("ingest-response", &registry);
    let base = example("ingest-response.delete.json");
    let one = base["deletes"][0].clone();
    for (count, ok) in [(0, false), (1, true), (100, true), (101, false)] {
        let mut doc = base.clone();
        doc["deletes"] = Value::Array(vec![one.clone(); count]);
        assert_eq!(schema.is_valid(&doc), ok, "schema, {count}");
        assert_eq!(rust_accepts("ingest-response", &doc), ok, "Rust, {count}");
    }
}

// ---- advance-only batches (#147) ----

#[test]
fn a_batch_with_nothing_in_it_needs_a_checkpoint_that_advances() {
    let registry = registry();
    let schema = validator("ingest-request", &registry);
    let both = |doc: &Value| (schema.is_valid(doc), rust_accepts("ingest-request", doc));

    // A poll that found nothing still moves the cursor: no items, no deletes, `advance_to`.
    let advance_only = example("ingest-request.advance-only.json");
    assert_eq!(both(&advance_only), (true, true));

    // No checkpoint, or one that only checks the fence, is still an empty request.
    let mut no_checkpoint = advance_only.clone();
    no_checkpoint.as_object_mut().unwrap().remove("checkpoint");
    let mut fence_only = advance_only.clone();
    fence_only["checkpoint"]
        .as_object_mut()
        .unwrap()
        .remove("advance_to");
    let mut empty_deletes = advance_only.clone();
    empty_deletes["deletes"] = json!([]);
    for (why, doc) in [
        ("no checkpoint", no_checkpoint),
        ("fence only", fence_only),
        ("empty deletes list", empty_deletes),
    ] {
        assert_eq!(both(&doc), (false, false), "{why}");
    }

    // With an item or a delete the checkpoint is as it was: optional, and the fence alone is fine.
    let mut with_item = example("ingest-request.json");
    with_item["checkpoint"] = json!({"after": 0});
    assert_eq!(both(&with_item), (true, true));
    assert_eq!(both(&example("ingest-request.delete.json")), (true, true));

    // It round-trips exactly as written.
    let request: IngestRequest = serde_json::from_value(advance_only.clone()).unwrap();
    assert!(request.items.is_empty() && request.deletes.is_none());
    assert_eq!(serde_json::to_value(&request).unwrap(), advance_only);
}
