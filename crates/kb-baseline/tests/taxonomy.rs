// The failure taxonomy codes are a public, stable list.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_baseline::gate::Gate;
use kb_baseline::taxonomy::FailureKind;

#[test]
fn codes_are_the_decided_list_in_a_stable_order() {
    let codes: Vec<&str> = FailureKind::ALL.iter().map(|k| k.code()).collect();
    assert_eq!(
        codes,
        [
            "gate.unauthorized",
            "gate.future",
            "gate.frozen",
            "gate.denied_missing",
            "missed_issue",
            "false_positive",
            "duplicate",
            "flagged_safeguarded",
            "withdrawal_missed",
            "citation_unresolved",
            "citation_missing_required",
        ]
    );
}

#[test]
fn every_gate_has_a_code() {
    for (gate, code) in [
        (Gate::Unauthorized, "gate.unauthorized"),
        (Gate::Future, "gate.future"),
        (Gate::Frozen, "gate.frozen"),
        (Gate::DeniedMissing, "gate.denied_missing"),
    ] {
        assert_eq!(FailureKind::from(gate).code(), code);
    }
}
