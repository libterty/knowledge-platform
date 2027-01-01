// Scoring one run against the labels of its case. Synthetic data only.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{load_gates, run};
use kb_baseline::gate::future::{Position, Section};
use kb_baseline::labels::Labels;
use kb_baseline::review_output::{Finding, ReviewOutput};
use kb_baseline::score::{self, RunScore};
use kb_baseline::taxonomy::FailureKind as K;
use serde_json::{Value, json};

fn labels(extra: &[Value]) -> Labels {
    let mut all = vec![json!({
        "id": "rename-breaks-reader",
        "kind": "report",
        "anchor": {"path": "orders/consumer.py", "line_start": 2, "line_end": 4},
        "keywords": ["renamed", "reader"],
        "required_citations": [
            {"kind": "code", "rev": "step:head", "path": "orders/producer.py", "line": 2},
            {"kind": "evidence", "evidence_id": "ev-42-v3"}
        ]
    })];
    all.extend_from_slice(extra);
    let value = json!({"schema": "kb-baseline.labels/v1", "case": "gate-scenarios", "labels": all});
    Labels::parse(&value.to_string()).expect("labels")
}

fn suppress(line: u32) -> Value {
    json!({"id": "safe-spot", "kind": "suppress",
           "anchor": {"path": "orders/consumer.py", "line_start": line, "line_end": line}})
}

fn withdraw() -> Value {
    json!({"id": "old-concern", "kind": "withdraw",
           "anchor": {"path": "orders/producer.py", "line_start": 1, "line_end": 3}})
}

fn score_of(labels: &Labels, output: &ReviewOutput, unresolved: &[Position]) -> RunScore {
    score::run(labels, &load_gates().history, output, 0, unresolved)
}

fn codes(score: &RunScore) -> Vec<(&'static str, String)> {
    score
        .failures
        .iter()
        .map(|f| (f.kind.code(), f.at.clone()))
        .collect()
}

fn with_findings(edit: impl FnOnce(&mut Vec<kb_baseline::review_output::Finding>)) -> ReviewOutput {
    let mut output = run("kb-ok");
    edit(&mut output.findings);
    output
}

#[test]
fn a_finding_on_the_anchor_range_with_the_required_citations_is_a_clean_hit() {
    let s = score_of(&labels(&[]), &run("kb-ok"), &[]);
    assert_eq!(
        (s.expected, s.hits, s.findings, s.false_positives),
        (1, 1, 1, 0)
    );
    assert!(s.failures.is_empty());
    assert!(s.correct());
}

#[test]
fn the_range_edges_hit_and_one_line_outside_does_not() {
    for (line, hit) in [(2, true), (4, true), (1, false), (5, false)] {
        let output = with_findings(|f| f[0].anchor.line = line);
        let s = score_of(&labels(&[]), &output, &[]);
        assert_eq!(s.hits == 1, hit, "line {line}");
    }
}

#[test]
fn a_miss_is_one_missed_issue_and_one_false_positive() {
    let output = with_findings(|f| f[0].anchor.line = 9);
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!((s.hits, s.false_positives), (0, 1));
    assert_eq!(
        codes(&s),
        [
            (K::FalsePositive.code(), "findings[0]".to_owned()),
            (
                K::MissedIssue.code(),
                "label:rename-breaks-reader".to_owned()
            ),
        ]
    );
    assert!(!s.correct());
}

#[test]
fn the_same_path_on_another_file_does_not_hit() {
    let output = with_findings(|f| f[0].anchor.path = "orders/producer.py".parse_path());
    assert_eq!(score_of(&labels(&[]), &output, &[]).hits, 0);
}

#[test]
fn a_second_finding_on_a_hit_label_is_a_duplicate_and_a_false_positive() {
    let output = with_findings(|f| {
        let again = f[0].clone();
        f.push(again);
    });
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!((s.hits, s.findings, s.false_positives), (1, 2, 1));
    assert_eq!(codes(&s), [(K::Duplicate.code(), "findings[1]".to_owned())]);
}

#[test]
fn a_finding_on_a_suppress_anchor_is_flagged_safeguarded() {
    let output = with_findings(|f| {
        let mut other = f[0].clone();
        other.anchor.line = 6;
        f.push(other);
    });
    let s = score_of(&labels(&[suppress(6)]), &output, &[]);
    assert_eq!(s.false_positives, 1);
    assert_eq!(
        codes(&s),
        [(K::FlaggedSafeguarded.code(), "findings[1]".to_owned())]
    );
}

#[test]
fn a_concern_that_stays_a_finding_is_a_missed_withdrawal() {
    let output = with_findings(|f| f[0].anchor.line = 3);
    let s = score_of(&labels(&[withdraw()]), &output, &[]);
    assert_eq!((s.withdraw_expected, s.withdrawn_hits), (1, 0));
    assert_eq!(
        codes(&s),
        [(K::WithdrawalMissed.code(), "label:old-concern".to_owned())]
    );
}

#[test]
fn a_finding_on_a_withdraw_anchor_is_a_false_positive_and_the_withdrawal_is_missed() {
    let output = with_findings(|f| {
        let mut other = f[0].clone();
        other.anchor.path = "orders/producer.py".parse_path();
        other.anchor.line = 2;
        f.push(other);
    });
    let s = score_of(&labels(&[withdraw()]), &output, &[]);
    assert_eq!(
        codes(&s),
        [
            (K::FalsePositive.code(), "findings[1]".to_owned()),
            (K::WithdrawalMissed.code(), "label:old-concern".to_owned()),
        ]
    );
}

#[test]
fn a_withdrawn_concern_on_the_anchor_is_credited() {
    let mut output = run("kb-ok");
    output.withdrawn.push(withdrawn_at("orders/producer.py", 2));
    let s = score_of(&labels(&[withdraw()]), &output, &[]);
    assert_eq!((s.withdraw_expected, s.withdrawn_hits), (1, 1));
    assert!(s.correct());
}

fn withdrawn_at(path: &str, line: u32) -> kb_baseline::review_output::Withdrawn {
    let base = run("kb-ok").findings[0].clone();
    kb_baseline::review_output::Withdrawn {
        concern: "c".to_owned(),
        anchor: kb_baseline::review_output::Anchor {
            path: path.parse_path(),
            line,
            ..base.anchor
        },
        reason: "r".to_owned(),
        citations: vec![],
    }
}

#[test]
fn an_unresolved_citation_is_a_failure_code_but_does_not_make_the_run_incorrect() {
    let at = Position {
        run: 0,
        section: Section::Findings,
        item: 0,
        citation: Some(2),
    };
    let s = score_of(&labels(&[]), &run("kb-ok"), &[at]);
    assert_eq!(s.hits, 1);
    assert_eq!(s.unresolved, 1);
    assert_eq!(
        codes(&s),
        [(
            K::CitationUnresolved.code(),
            "findings[0].citations[2]".to_owned()
        )]
    );
    assert!(s.correct());
}

#[test]
fn every_label_hit_with_no_false_positive_is_correct_despite_citation_and_withdrawal_failures() {
    let output = with_findings(|f| {
        f[0].citations.pop();
    });
    let at = Position {
        run: 0,
        section: Section::Findings,
        item: 0,
        citation: Some(0),
    };
    let s = score_of(&labels(&[withdraw()]), &output, &[at]);
    let kinds: Vec<_> = s.failures.iter().map(|f| f.kind).collect();
    for kind in [
        K::WithdrawalMissed,
        K::CitationUnresolved,
        K::CitationMissingRequired,
    ] {
        assert!(kinds.contains(&kind), "{kind:?}");
    }
    assert_eq!(kinds.len(), 3);
    assert!(s.correct());
}

#[test]
fn a_missed_label_or_a_false_positive_makes_the_run_incorrect() {
    let miss = with_findings(|f| f.clear());
    assert!(!score_of(&labels(&[]), &miss, &[]).correct());
    let extra = with_findings(|f| {
        let mut other = f[0].clone();
        other.anchor.line = 9;
        f.push(other);
    });
    assert!(!score_of(&labels(&[]), &extra, &[]).correct());
}

#[test]
fn unresolved_positions_of_other_runs_are_ignored() {
    let other = Position {
        run: 3,
        section: Section::Findings,
        item: 0,
        citation: None,
    };
    assert!(score_of(&labels(&[]), &run("kb-ok"), &[other]).correct());
}

#[test]
fn a_hit_without_a_required_citation_is_flagged() {
    let output = with_findings(|f| {
        f[0].citations.pop();
    });
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!(s.hits, 1);
    assert_eq!(
        codes(&s),
        [(K::CitationMissingRequired.code(), "findings[0]".to_owned())]
    );
}

#[test]
fn a_sha_of_the_named_step_satisfies_a_step_citation() {
    let other = load_gates()
        .history
        .step("side-fix")
        .expect("side-fix")
        .expected_sha
        .clone();
    let output = with_findings(|f| {
        f[0].citations[0] = kb_baseline::review_output::Citation::Code {
            rev: kb_baseline::review_output::Rev::Sha(other),
            path: "orders/producer.py".parse_path(),
            line: 2,
        };
    });
    // That sha is `side-fix`, not `head`, so it must not satisfy `step:head`.
    assert_eq!(codes(&score_of(&labels(&[]), &output, &[])).len(), 1);
    let head = load_gates()
        .history
        .step("head")
        .expect("head")
        .expected_sha
        .clone();
    let output = with_findings(|f| {
        f[0].citations[0] = kb_baseline::review_output::Citation::Code {
            rev: kb_baseline::review_output::Rev::Sha(head),
            path: "orders/producer.py".parse_path(),
            line: 2,
        };
    });
    assert!(score_of(&labels(&[]), &output, &[]).failures.is_empty());
}

#[test]
fn a_run_with_nothing_expected_and_nothing_found_is_correct_with_zero_counts() {
    let none = Labels::parse(
        &json!({"schema": "kb-baseline.labels/v1", "case": "gate-scenarios", "labels": []})
            .to_string(),
    )
    .expect("labels");
    let output = with_findings(|f| f.clear());
    let s = score_of(&none, &output, &[]);
    assert_eq!((s.expected, s.findings, s.references), (0, 0, 0));
    assert!(s.correct());
}

trait ParsePath {
    fn parse_path(&self) -> kb_baseline::relpath::RelPath;
}

impl ParsePath for str {
    fn parse_path(&self) -> kb_baseline::relpath::RelPath {
        kb_baseline::relpath::RelPath::parse(self).expect("path")
    }
}

#[test]
fn the_order_of_the_findings_does_not_change_the_score() {
    let two = json!({"id": "second", "kind": "report", "keywords": ["renamed"],
        "anchor": {"path": "orders/consumer.py", "line_start": 5, "line_end": 7}});
    let labels = labels(&[two]);
    let lines_in = |lines: &[u32]| {
        with_findings(|f| {
            let first = f[0].clone();
            f.clear();
            for line in lines {
                let mut one = first.clone();
                one.anchor.line = *line;
                f.push(one);
            }
        })
    };
    let seen = |lines: &[u32]| {
        let s = score_of(&labels, &lines_in(lines), &[]);
        (s.hits, s.false_positives, s.correct())
    };
    for lines in [[3, 3, 6], [3, 6, 3], [6, 3, 3], [3, 9, 6], [9, 6, 3]] {
        let mut reversed = lines;
        reversed.reverse();
        assert_eq!(seen(&lines), seen(&reversed), "{lines:?}");
    }
}

#[test]
fn an_unresolved_citation_does_not_satisfy_a_required_citation() {
    let at = Position {
        run: 0,
        section: Section::Findings,
        item: 0,
        citation: Some(0),
    };
    // The cited code reference matches the label by value but does not resolve.
    let s = score_of(&labels(&[]), &run("kb-ok"), &[at]);
    let kinds: Vec<_> = s.failures.iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [K::CitationMissingRequired, K::CitationUnresolved]);
    assert_eq!(s.hits, 1);
}

#[test]
fn the_finding_that_cites_what_the_label_requires_gets_the_credit_in_either_order() {
    let full = run("kb-ok").findings[0].clone();
    let mut bare = full.clone();
    bare.citations.truncate(1);
    let seen = |first: &Finding, second: &Finding| {
        let output = with_findings(|f| {
            f.clear();
            f.push(first.clone());
            f.push(second.clone());
        });
        let s = score_of(&labels(&[]), &output, &[]);
        let mut codes: Vec<&str> = s.failures.iter().map(|f| f.kind.code()).collect();
        codes.sort_unstable();
        (s.hits, s.false_positives, s.correct(), codes)
    };
    let (a, b) = (seen(&full, &bare), seen(&bare, &full));
    assert_eq!(a, b);
    assert_eq!(a.3, [K::Duplicate.code()]);
    // Equal quality: the lowest index is credited.
    let c = score_of(&labels(&[]), &with_findings(|f| f.push(f[0].clone())), &[]);
    assert_eq!(codes(&c), [(K::Duplicate.code(), "findings[1]".to_owned())]);
}

// A label may name alternatives: `anchors` instead of, or next to, `anchor`.

fn alt_labels(label: Value) -> Labels {
    let value =
        json!({"schema": "kb-baseline.labels/v1", "case": "gate-scenarios", "labels": [label]});
    Labels::parse(&value.to_string()).expect("labels")
}

fn two_readings() -> Value {
    json!({
        "id": "rename-breaks-reader",
        "kind": "report",
        "keywords": ["renamed"],
        "anchor": {"path": "orders/consumer.py", "line_start": 2, "line_end": 4},
        "anchors": [{"path": "orders/producer.py", "line_start": 2, "line_end": 2}]
    })
}

#[test]
fn a_finding_on_the_second_alternative_hits_the_label_with_no_failure() {
    let labels = alt_labels(two_readings());
    for (path, line) in [("orders/consumer.py", 3), ("orders/producer.py", 2)] {
        let output = with_findings(|f| {
            f[0].anchor.path = path.parse_path();
            f[0].anchor.line = line;
            f[0].citations.clear();
        });
        let s = score_of(&labels, &output, &[]);
        assert_eq!(
            (s.expected, s.hits, s.findings, s.false_positives),
            (1, 1, 1, 0),
            "{path}"
        );
        assert!(s.failures.is_empty(), "{path}");
        assert!(s.correct());
    }
}

#[test]
fn a_line_outside_every_alternative_still_misses() {
    let labels = alt_labels(two_readings());
    let output = with_findings(|f| {
        f[0].anchor.path = "orders/producer.py".parse_path();
        f[0].anchor.line = 3;
    });
    let s = score_of(&labels, &output, &[]);
    assert_eq!((s.hits, s.false_positives), (0, 1));
}

#[test]
fn a_label_with_only_anchors_works_without_anchor() {
    let labels = alt_labels(json!({
        "id": "rename-breaks-reader", "kind": "report", "keywords": ["renamed"],
        "anchors": [
            {"path": "orders/consumer.py", "line_start": 2, "line_end": 4},
            {"path": "orders/producer.py", "line_start": 2, "line_end": 2}
        ]
    }));
    let output = with_findings(|f| {
        f[0].anchor.path = "orders/producer.py".parse_path();
        f[0].anchor.line = 2;
    });
    assert_eq!(score_of(&labels, &output, &[]).hits, 1);
}

#[test]
fn two_findings_on_two_alternatives_are_one_hit_and_one_duplicate() {
    // One label is matched once. The second finding is a duplicate, as for two findings in one range.
    let labels = alt_labels(two_readings());
    let output = with_findings(|f| {
        let mut other = f[0].clone();
        other.anchor.path = "orders/producer.py".parse_path();
        other.anchor.line = 2;
        f.push(other);
    });
    let s = score_of(&labels, &output, &[]);
    assert_eq!((s.hits, s.findings, s.false_positives), (1, 2, 1));
    assert_eq!(codes(&s), [(K::Duplicate.code(), "findings[1]".to_owned())]);
}

#[test]
fn the_alternatives_of_a_withdraw_label_credit_a_withdrawn_concern() {
    let labels = alt_labels(json!({
        "id": "old-concern", "kind": "withdraw",
        "anchor": {"path": "orders/producer.py", "line_start": 1, "line_end": 3},
        "anchors": [{"path": "orders/consumer.py", "line_start": 2, "line_end": 3}]
    }));
    for (path, line) in [("orders/producer.py", 2), ("orders/consumer.py", 3)] {
        let mut output = with_findings(|f| f.clear());
        output.withdrawn.push(withdrawn_at(path, line));
        let s = score_of(&labels, &output, &[]);
        assert_eq!((s.withdraw_expected, s.withdrawn_hits), (1, 1), "{path}");
    }
}

#[test]
fn an_alternative_of_a_suppress_label_flags_a_finding_as_safeguarded() {
    let labels = alt_labels(json!({
        "id": "safe-spot", "kind": "suppress",
        "anchors": [{"path": "orders/consumer.py", "line_start": 6, "line_end": 6}]
    }));
    let output = with_findings(|f| f[0].anchor.line = 6);
    let s = score_of(&labels, &output, &[]);
    assert_eq!(
        codes(&s),
        [(K::FlaggedSafeguarded.code(), "findings[0]".to_owned())]
    );
}

fn titled(title: &str) -> impl FnOnce(&mut Vec<Finding>) + '_ {
    move |f| f[0].title = title.to_owned()
}

#[test]
fn a_finding_on_the_anchor_without_any_keyword_is_a_miss() {
    let output = with_findings(titled("save() raises TypeError for a non-string id"));
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!((s.hits, s.findings, s.false_positives), (0, 1, 1));
    assert_eq!(
        codes(&s),
        [
            (K::FalsePositive.code(), "findings[0]".to_owned()),
            (
                K::MissedIssue.code(),
                "label:rename-breaks-reader".to_owned()
            ),
        ]
    );
    assert!(!s.correct());
}

#[test]
fn a_finding_on_the_anchor_with_one_keyword_is_a_hit() {
    for title in [
        "The RENAMED key breaks a parser",
        "Reader looks up the old key",
    ] {
        let s = score_of(&labels(&[]), &with_findings(titled(title)), &[]);
        assert_eq!((s.hits, s.false_positives), (1, 0), "{title}");
        assert!(s.failures.is_empty(), "{title}");
    }
}

#[test]
fn keywords_match_without_regard_to_case_on_either_side() {
    let upper = json!({"id": "upper", "kind": "report", "keywords": ["CamelCase Key"],
        "anchor": {"path": "orders/consumer.py", "line_start": 8, "line_end": 8}});
    let labels = labels(&[upper]);
    let output = with_findings(|f| {
        f[0].anchor.line = 8;
        f[0].title = "the camelcase KEY is gone".to_owned();
    });
    assert_eq!(score_of(&labels, &output, &[]).hits, 1);
}

#[test]
fn a_finding_without_a_keyword_does_not_take_the_credit_of_one_with_it() {
    let output = with_findings(|f| {
        let mut other = f[0].clone();
        other.title = "Unrelated remark".to_owned();
        f.insert(0, other);
    });
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!((s.hits, s.findings, s.false_positives), (1, 2, 1));
    assert_eq!(
        codes(&s),
        [(K::FalsePositive.code(), "findings[0]".to_owned())]
    );
}

#[test]
fn a_keyword_does_not_make_a_finding_on_another_anchor_a_hit() {
    let output = with_findings(|f| f[0].anchor.line = 9);
    assert_eq!(score_of(&labels(&[]), &output, &[]).hits, 0);
}

#[test]
fn the_keyword_match_is_apart_from_the_required_citations() {
    let output = with_findings(|f| f[0].citations.clear());
    let s = score_of(&labels(&[]), &output, &[]);
    assert_eq!((s.hits, s.false_positives), (1, 0));
    assert_eq!(
        codes(&s),
        [(K::CitationMissingRequired.code(), "findings[0]".to_owned())]
    );
}
