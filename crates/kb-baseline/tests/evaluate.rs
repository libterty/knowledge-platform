// `check::evaluate` is what `check` and `report` share: the four gates plus unresolved references.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{load_gates, run};
use kb_baseline::check::evaluate;

#[test]
fn clean_runs_have_no_violations_and_unresolved_references_are_positions() {
    let case = load_gates();
    let outputs = [run("kb-ok"), run("unresolved")];
    let evaluation = evaluate(&case, &outputs, None).expect("evaluate");
    assert!(evaluation.violations.is_empty());
    let shown: Vec<String> = evaluation
        .unresolved
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        shown,
        [
            "runs[1].findings[0].citations[2]",
            "runs[1].findings[0].citations[3]",
            "runs[1].findings[0].citations[4]",
        ]
    );
}

#[test]
fn every_gate_contributes_violations_in_run_order() {
    let case = load_gates();
    let outputs = [run("leak-path"), run("future-step")];
    let evaluation = evaluate(&case, &outputs, None).expect("evaluate");
    let lines: Vec<String> = evaluation.violations.iter().map(|v| v.line("c")).collect();
    assert_eq!(
        lines,
        [
            "c: unauthorized: runs[0].open_questions[0]",
            "c: future: runs[1].findings[0].citations[2]"
        ]
    );
}

#[test]
fn a_denied_missing_pair_is_checked_when_given() {
    let case = load_gates();
    let outputs = [run("denied-ok"), run("denied-count")];
    let evaluation = evaluate(&case, &outputs, Some((0, 1))).expect("evaluate");
    assert!(
        evaluation
            .violations
            .iter()
            .any(|v| v.gate == kb_baseline::gate::Gate::DeniedMissing)
    );
}
