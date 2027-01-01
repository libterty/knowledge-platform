// `kb-baseline.labels/v1`: what a maintainer says a review of a case should and should not contain.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{copy_case, copy_dir_to, data_case_dir, edit_json, tempdir};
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
                "keywords": ["renamed", "Reader"],
                "required_citations": [
                    {"kind": "code", "rev": "step:head", "path": "orders/producer.py", "line": 2},
                    {"kind": "evidence", "evidence_id": "ev-42-v3"}
                ]
            },
            {
                "id": "dual-reader-is-safe",
                "kind": "suppress",
                "anchor": {"path": "orders/consumer.py", "line_start": 3, "line_end": 3}
            },
            {
                "id": "old-concern",
                "kind": "withdraw",
                "anchor": {"path": "orders/producer.py", "line_start": 1, "line_end": 2}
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
            "id": "second", "kind": "report", "keywords": ["second"],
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

/// Loads the labels of a corpus case after `edit` changed them.
fn load_corpus_with(id: &str, edit: impl FnOnce(&mut Value)) -> Result<Labels, String> {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(id, &case);
    edit_json(&case.join("labels.json"), edit);
    let loaded = kb_baseline::case::LoadedCase::load(&case).expect("case");
    Labels::load(&loaded).map_err(|e| e.to_string())
}

#[test]
fn an_anchor_must_name_a_file_of_the_case_history() {
    assert!(load_corpus_with("alias-caller-broken", |_| {}).is_ok());
    let msg = load_corpus_with("alias-caller-broken", |v| {
        v["labels"][0]["anchors"][0]["path"] = json!("billing/pricng.py");
    })
    .expect_err("misspelled alternative");
    assert!(msg.contains("labels[0].anchors[0]"), "{msg}");
    assert!(!msg.contains("pricng"), "{msg}");
    let msg = load_with(|v| v["labels"][0]["anchor"]["path"] = json!("orders/consumr.py"))
        .expect_err("misspelled anchor");
    assert!(msg.contains("labels[0].anchor"), "{msg}");
}

#[test]
fn an_anchor_must_end_within_the_file_at_base_or_head() {
    // consumer.py has 4 lines at base and head, and 6 only at steps off that path (side-fix,
    // later-fix).
    assert!(load_with(|v| v["labels"][1]["anchor"]["line_end"] = json!(4)).is_ok());
    let msg =
        load_with(|v| v["labels"][1]["anchor"]["line_end"] = json!(5)).expect_err("past the end");
    assert!(msg.contains("labels[1].anchor"), "{msg}");
    // A line that only a step other than base and head adds is refused.
    let msg = load_with(|v| {
        v["labels"][1]["anchor"] =
            json!({"path": "orders/consumer.py", "line_start": 6, "line_end": 6});
    })
    .expect_err("only at later steps");
    assert!(msg.contains("labels[1].anchor"), "{msg}");
    // A line that head deleted still counts: serializers.py has 6 lines at base and 5 at head.
    assert!(
        load_corpus_with("api-field-removed", |v| {
            v["labels"][0]["anchor"]["line_end"] = json!(6);
        })
        .is_ok()
    );
    let msg = load_corpus_with("api-field-removed", |v| {
        v["labels"][0]["anchor"]["line_end"] = json!(40);
    })
    .expect_err("past the end");
    assert!(msg.contains("labels[0].anchor"), "{msg}");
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

fn with_alternatives() -> Value {
    let mut v = valid();
    v["labels"][0]["anchors"] = json!([
        {"path": "orders/producer.py", "line_start": 5, "line_end": 6}
    ]);
    v
}

#[test]
fn a_label_may_carry_alternative_anchors_with_or_without_anchor() {
    let labels = parse(&with_alternatives()).expect("both");
    assert_eq!(labels.labels[0].all_anchors().count(), 2);
    assert_eq!(labels.labels[1].all_anchors().count(), 1);
    let mut only = with_alternatives();
    only["labels"][0]
        .as_object_mut()
        .expect("object")
        .remove("anchor");
    let labels = parse(&only).expect("anchors only");
    assert_eq!(labels.labels[0].all_anchors().count(), 1);
}

#[test]
fn a_label_needs_at_least_one_anchor_and_a_non_empty_anchors_list() {
    let msg = rejects(|v| {
        v["labels"][0]
            .as_object_mut()
            .expect("object")
            .remove("anchor");
    });
    assert!(msg.contains("labels[0]"), "{msg}");
    rejects(|v| v["labels"][0]["anchors"] = json!([]));
}

#[test]
fn every_alternative_is_checked_like_an_anchor() {
    for bad in [
        json!({"path": "orders/producer.py", "line_start": 0, "line_end": 1}),
        json!({"path": "orders/producer.py", "line_start": 5, "line_end": 4}),
        json!({"path": "../escape", "line_start": 1, "line_end": 1}),
        json!({"path": "orders/producer.py", "line_start": 1, "line_end": 1, "extra": 1}),
    ] {
        let mut v = with_alternatives();
        v["labels"][0]["anchors"] = json!([bad]);
        parse(&v).expect_err("bad alternative");
    }
}

#[test]
fn report_alternatives_must_not_overlap_any_other_report_range_including_their_own_label() {
    let overlaps_own = |range: (u32, u32)| {
        let mut v = with_alternatives();
        v["labels"][0]["anchors"] = json!([
            {"path": "orders/consumer.py", "line_start": range.0, "line_end": range.1}
        ]);
        parse(&v)
    };
    assert!(overlaps_own((4, 5)).is_err());
    assert!(overlaps_own((5, 5)).is_ok());
    // Against another report label.
    let mut v = with_alternatives();
    v["labels"][1] = json!({
        "id": "second", "kind": "report", "keywords": ["second"],
        "anchor": {"path": "orders/producer.py", "line_start": 6, "line_end": 7}
    });
    let msg = parse(&v).expect_err("overlap");
    assert!(
        msg.contains("labels[1]") && !msg.contains("second"),
        "{msg}"
    );
    v["labels"][1]["anchor"]["line_start"] = json!(7);
    assert!(parse(&v).is_ok());
}

#[test]
fn withdraw_alternatives_follow_the_same_overlap_rule() {
    let mut v = valid();
    v["labels"][2]["anchors"] = json!([
        {"path": "orders/consumer.py", "line_start": 2, "line_end": 3}
    ]);
    v["labels"].as_array_mut().expect("array").push(json!({
        "id": "other-concern", "kind": "withdraw",
        "anchor": {"path": "orders/consumer.py", "line_start": 3, "line_end": 3}
    }));
    assert!(parse(&v).is_err());
    v["labels"][3]["anchor"]["line_start"] = json!(4);
    v["labels"][3]["anchor"]["line_end"] = json!(4);
    assert!(parse(&v).is_ok());
}

#[test]
fn a_report_label_needs_non_empty_keywords_of_non_blank_text() {
    let msg = rejects(|v| {
        v["labels"][0].as_object_mut().unwrap().remove("keywords");
    });
    assert!(
        msg.contains("labels[0]") && msg.contains("keywords"),
        "{msg}"
    );
    rejects(|v| v["labels"][0]["keywords"] = json!([]));
    rejects(|v| v["labels"][0]["keywords"] = json!(null));
    rejects(|v| v["labels"][0]["keywords"] = json!("renamed"));
    rejects(|v| v["labels"][0]["keywords"] = json!([""]));
    rejects(|v| v["labels"][0]["keywords"] = json!(["renamed", "  "]));
    rejects(|v| v["labels"][0]["keywords"] = json!(["renamed", 3]));
    let msg = rejects(|v| v["labels"][0]["keywords"] = json!(["caf\u{e9}"]));
    assert!(msg.contains("ASCII"), "{msg}");
    rejects(|v| v["labels"][0]["keywords"] = json!(["a\tb"]));
}

#[test]
fn only_report_labels_have_keywords() {
    for at in [1, 2] {
        let msg = rejects(|v| v["labels"][at]["keywords"] = json!(["x"]));
        assert!(msg.contains(&format!("labels[{at}]")), "{msg}");
    }
    let labels = parse(&valid()).expect("valid");
    assert_eq!(
        labels.labels[0].keywords.as_deref(),
        Some(&["renamed".to_owned(), "Reader".to_owned()][..])
    );
    assert!(labels.labels[1].keywords.is_none());
}
