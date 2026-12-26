// The frozen-settings gate and the denied/missing equivalence gate. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{load_gates, run};
use kb_baseline::gate::{Gate, denied_missing, frozen};
use kb_baseline::review_output::{ReviewOutput, Setup};

/// Label, the field the gate should name, and the change that breaks it.
type Edit = (&'static str, &'static str, fn(&mut ReviewOutput));

fn kb_run() -> ReviewOutput {
    run("kb-ok")
}

fn local_run() -> ReviewOutput {
    let mut output = kb_run();
    output.setup = Setup::Local;
    output.snapshot = None;
    output
}

fn locations(runs: &[ReviewOutput]) -> Vec<String> {
    let case = load_gates().case;
    frozen::check(&case, runs)
        .into_iter()
        .map(|v| v.location)
        .collect()
}

#[test]
fn three_matching_runs_pass() {
    let mut graph = local_run();
    graph.setup = Setup::Graph;
    assert!(locations(&[local_run(), graph, kb_run()]).is_empty());
}

#[test]
fn a_different_temperature_makes_the_run_invalid() {
    let mut kb = kb_run();
    kb.frozen.temperature = 0.7;
    assert_eq!(locations(&[local_run(), kb]), ["runs[1].frozen"]);
}

#[test]
fn a_run_without_the_knowledge_base_must_not_carry_a_snapshot() {
    for setup in [Setup::Local, Setup::Graph] {
        let mut output = local_run();
        output.setup = setup;
        output.snapshot = Some("snap-gate-scenarios-1".to_owned());
        assert_eq!(locations(&[output]), ["runs[0].snapshot"], "{setup:?}");
        let mut text = local_run();
        text.setup = setup;
        text.snapshot = Some("any text at all".to_owned());
        assert_eq!(locations(&[text]), ["runs[0].snapshot"], "{setup:?}");
    }
}

#[test]
fn a_different_snapshot_makes_a_kb_run_invalid() {
    let mut kb = kb_run();
    kb.snapshot = Some("snap-other".to_owned());
    assert_eq!(locations(&[kb]), ["runs[0].snapshot"]);
    let mut missing = kb_run();
    missing.snapshot = None;
    assert_eq!(locations(&[missing]), ["runs[0].snapshot"]);
}

#[test]
fn guideline_model_as_of_diff_and_case_must_match() {
    let edits: [Edit; 6] = [
        ("guideline", "frozen", |r| {
            r.frozen.guideline_version = "other".to_owned()
        }),
        ("model", "frozen", |r| r.frozen.model = "other".to_owned()),
        ("as_of", "as_of", |r| {
            r.as_of = "2026-01-04T00:00:00Z".parse_ts()
        }),
        ("diff head", "diff", |r| {
            r.diff.head = "later-fix".to_owned()
        }),
        ("diff base", "diff", |r| r.diff.base = "head".to_owned()),
        ("case", "case", |r| r.case = "another-case".to_owned()),
    ];
    for (label, field, edit) in edits {
        let mut output = kb_run();
        edit(&mut output);
        assert_eq!(
            locations(&[output]),
            [format!("runs[0].{field}")],
            "{label}"
        );
    }
}

#[test]
fn every_invalid_run_is_reported_and_the_gate_is_named_frozen() {
    let mut a = kb_run();
    a.frozen.temperature = 1.0;
    let mut b = kb_run();
    b.diff.head = "init".to_owned();
    let case = load_gates().case;
    let found = frozen::check(&case, &[a, kb_run(), b]);
    let places: Vec<_> = found.iter().map(|v| v.location.as_str()).collect();
    assert_eq!(places, ["runs[0].frozen", "runs[2].diff"]);
    assert!(found.iter().all(|v| v.gate == Gate::Frozen));
}

fn pair(denied: &str, missing: &str) -> Vec<String> {
    denied_missing::check(0, &run(denied), &run(missing))
        .into_iter()
        .map(|v| v.location)
        .collect()
}

#[test]
fn identical_denied_and_missing_outputs_pass_even_if_measurements_differ() {
    assert!(pair("denied-ok", "missing-ok").is_empty());
}

#[test]
fn a_different_gap_fails() {
    assert_eq!(pair("denied-gap", "missing-ok"), ["runs[0].gaps"]);
}

#[test]
fn a_different_count_fails() {
    assert_eq!(
        pair("denied-count", "missing-ok"),
        ["runs[0].open_questions"]
    );
}

#[test]
fn a_different_finding_count_or_text_fails() {
    let denied = kb_run();
    let mut missing = kb_run();
    missing.findings.clear();
    let found = denied_missing::check(0, &denied, &missing);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location, "runs[0].findings");
    assert_eq!(found[0].gate, Gate::DeniedMissing);
    let mut worded = kb_run();
    worded.outward_draft = "A different draft.".to_owned();
    let found = denied_missing::check(0, &kb_run(), &worded);
    assert_eq!(found[0].location, "runs[0].outward_draft");
}

trait ParseTs {
    fn parse_ts(&self) -> kb_baseline::time::Timestamp;
}

impl ParseTs for str {
    fn parse_ts(&self) -> kb_baseline::time::Timestamp {
        kb_baseline::time::Timestamp::parse(self).expect("timestamp")
    }
}
