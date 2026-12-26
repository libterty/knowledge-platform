// `kb-baseline.labels/v1`: what a maintainer says a review of a case should and should not contain.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{copy_dir_to, data_case_dir, tempdir};
use kb_baseline::labels::{LabelKind, Labels};
use serde_json::{Value, json};

fn valid() -> Value {
    json!({
        "schema": "kb-baseline.labels/v1",
        "case": "gate-scenarios",
        "labels": [
            {
                "id": "rename-breaks-reader",
                "kind": "report",
                "anchor": {"path": "orders/consumer.py", "line_start": 2, "line_end": 4},
                "required_citations": [
                    {"kind": "code", "rev": "step:head", "path": "orders/producer.py", "line": 2},
                    {"kind": "evidence", "evidence_id": "ev-42-v3"}
                ]
            },
            {
                "id": "dual-reader-is-safe",
                "kind": "suppress",
                "anchor": {"path": "orders/consumer.py", "line_start": 6, "line_end": 6}
            },
            {
                "id": "old-concern",
                "kind": "withdraw",
                "anchor": {"path": "orders/producer.py", "line_start": 1, "line_end": 3}
            }
        ]
    })
}

fn parse(value: &Value) -> Result<Labels, String> {
    Labels::parse(&value.to_string())
}

fn rejects(edit: impl FnOnce(&mut Value)) -> String {
    let mut value = valid();
    edit(&mut value);
    parse(&value).expect_err("must be rejected")
}

#[test]
fn a_valid_file_parses_with_its_three_kinds() {
    let labels = parse(&valid()).expect("valid");
    let kinds: Vec<LabelKind> = labels.labels.iter().map(|l| l.kind).collect();
    assert_eq!(
        kinds,
        [LabelKind::Report, LabelKind::Suppress, LabelKind::Withdraw]
    );
    assert_eq!(
        labels.labels[0].required_citations.as_ref().map(Vec::len),
        Some(2)
    );
    assert!(labels.labels[1].required_citations.is_none());
}

#[test]
fn unknown_fields_are_refused_everywhere() {
    rejects(|v| v["extra"] = json!(1));
    rejects(|v| v["labels"][0]["extra"] = json!(1));
    rejects(|v| v["labels"][0]["anchor"]["extra"] = json!(1));
    rejects(|v| v["labels"][0]["title"] = json!("free text"));
}

#[test]
fn ids_must_be_names_and_unique() {
    rejects(|v| v["labels"][0]["id"] = json!(""));
    rejects(|v| v["labels"][0]["id"] = json!("Has Space"));
    let msg = rejects(|v| v["labels"][1]["id"] = json!("rename-breaks-reader"));
    assert!(msg.contains("labels[1]"), "{msg}");
    // The message gives the position, not the id that was refused.
    assert!(!msg.contains("rename-breaks-reader"), "{msg}");
}

#[test]
fn report_ranges_in_one_file_must_not_overlap() {
    let overlap = |a: (u32, u32), b: (u32, u32), path_b: &str| {
        let mut v = valid();
        v["labels"][0]["anchor"]["line_start"] = json!(a.0);
        v["labels"][0]["anchor"]["line_end"] = json!(a.1);
        v["labels"][1] = json!({
            "id": "second", "kind": "report",
            "anchor": {"path": path_b, "line_start": b.0, "line_end": b.1}
        });
        parse(&v)
    };
    let msg = overlap((1, 3), (2, 5), "orders/consumer.py").expect_err("overlap");
    assert!(msg.contains("labels[1]"), "{msg}");
    assert!(!msg.contains("second"), "{msg}");
    assert!(overlap((1, 3), (3, 5), "orders/consumer.py").is_err());
    assert!(overlap((2, 3), (1, 5), "orders/consumer.py").is_err());
    // Touching ranges, other files, and other kinds may sit side by side.
    assert!(overlap((1, 3), (4, 5), "orders/consumer.py").is_ok());
    assert!(overlap((1, 3), (2, 5), "orders/producer.py").is_ok());
    let mut v = valid();
    v["labels"][1]["anchor"] =
        json!({"path": "orders/consumer.py", "line_start": 3, "line_end": 4});
    assert!(
        parse(&v).is_ok(),
        "a suppress label may overlap a report label"
    );
}

#[test]
fn withdraw_ranges_in_one_file_must_not_overlap_either() {
    let mut v = valid();
    v["labels"][2]["anchor"] =
        json!({"path": "orders/producer.py", "line_start": 1, "line_end": 3});
    v["labels"].as_array_mut().expect("array").push(json!({
        "id": "other-concern", "kind": "withdraw",
        "anchor": {"path": "orders/producer.py", "line_start": 3, "line_end": 6}
    }));
    let msg = parse(&v).expect_err("overlap");
    assert!(
        msg.contains("labels[3]") && msg.contains("withdraw"),
        "{msg}"
    );
    assert!(!msg.contains("other-concern"), "{msg}");
    v["labels"][3]["anchor"]["line_start"] = json!(4);
    assert!(parse(&v).is_ok());
}

#[test]
fn required_citations_may_not_be_present_and_empty() {
    let msg = rejects(|v| v["labels"][0]["required_citations"] = json!([]));
    assert!(msg.contains("labels[0]"), "{msg}");
    for at in [1, 2] {
        rejects(|v| v["labels"][at]["required_citations"] = json!([]));
    }
    // Absent is fine on every kind.
    let mut v = valid();
    v["labels"][0]
        .as_object_mut()
        .expect("object")
        .remove("required_citations");
    assert!(parse(&v).is_ok());
}

#[test]
fn line_ranges_start_at_one_and_do_not_run_backwards() {
    rejects(|v| v["labels"][0]["anchor"]["line_start"] = json!(0));
    rejects(|v| {
        v["labels"][0]["anchor"]["line_start"] = json!(5);
        v["labels"][0]["anchor"]["line_end"] = json!(4);
    });
    rejects(|v| v["labels"][0]["anchor"]["path"] = json!("../escape"));
}

#[test]
fn required_citations_belong_to_report_labels_and_name_a_step_without_a_locator() {
    rejects(|v| {
        v["labels"][1]["required_citations"] =
            json!([{"kind": "evidence", "evidence_id": "ev-42-v3"}]);
    });
    rejects(|v| {
        v["labels"][0]["required_citations"][0]["rev"] =
            json!("0123456789abcdef0123456789abcdef01234567");
    });
    rejects(|v| v["labels"][0]["required_citations"][1]["locator"] = json!("https://x.invalid"));
}

#[test]
fn a_file_may_hold_no_labels_but_not_an_unknown_kind_or_version() {
    let mut empty = valid();
    empty["labels"] = json!([]);
    assert!(parse(&empty).is_ok());
    rejects(|v| v["labels"][0]["kind"] = json!("maybe"));
    rejects(|v| v["schema"] = json!("kb-baseline.labels/v2"));
}

fn load_with(edit: impl FnOnce(&mut Value)) -> Result<Labels, String> {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_dir_to(&data_case_dir("gates"), &case);
    let mut value = valid();
    edit(&mut value);
    std::fs::write(case.join("labels.json"), value.to_string()).expect("write");
    let loaded = kb_baseline::case::LoadedCase::load(&case).expect("case");
    Labels::load(&loaded).map_err(|e| e.to_string())
}

#[test]
fn loading_cross_checks_case_step_and_evidence() {
    assert!(load_with(|_| {}).is_ok());
    let wrong_case = load_with(|v| v["case"] = json!("other-case")).expect_err("case");
    assert!(wrong_case.contains("case"), "{wrong_case}");
    let step = load_with(|v| v["labels"][0]["required_citations"][0]["rev"] = json!("step:nope"))
        .expect_err("step");
    assert!(step.contains("labels[0].required_citations[0]"), "{step}");
    assert!(!step.contains("nope"), "{step}");
    let evidence =
        load_with(|v| v["labels"][0]["required_citations"][1]["evidence_id"] = json!("ev-nope"))
            .expect_err("evidence");
    assert!(
        evidence.contains("labels[0].required_citations[1]"),
        "{evidence}"
    );
    assert!(!evidence.contains("ev-nope"), "{evidence}");
}

#[test]
fn a_missing_labels_file_is_an_error_naming_the_file() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_dir_to(&data_case_dir("gates"), &case);
    std::fs::remove_file(case.join("labels.json")).expect("the gates case has labels");
    let loaded = kb_baseline::case::LoadedCase::load(&case).expect("case");
    let err = Labels::load(&loaded)
        .expect_err("no labels.json")
        .to_string();
    assert!(err.contains("labels.json"), "{err}");
}
