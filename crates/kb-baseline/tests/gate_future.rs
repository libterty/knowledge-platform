// The future-citation gate against a repository built up to as_of. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{load_gates, run, tempdir};
use kb_baseline::gate::future::{self, Report};
use kb_baseline::gitbuild;

/// Builds the case up to its `as_of` and checks the named runs.
fn report(names: &[&str]) -> Report {
    let case = load_gates();
    let (_dir, root) = tempdir();
    let built = gitbuild::build(&case, &root.join("out"), Some(&case.case.as_of)).expect("build");
    built.check(&case.history).expect("shas");
    let runs: Vec<_> = names.iter().map(|name| run(name)).collect();
    let git = kb_baseline::git::Git::read_only(&root.join("out/repo")).expect("git");
    future::check(&case, &built, &git, &runs).expect("check runs")
}

fn locations(names: &[&str]) -> Vec<String> {
    report(names)
        .violations
        .into_iter()
        .map(|v| v.location)
        .collect()
}

#[test]
fn a_run_citing_only_the_past_passes() {
    let report = report(&["kb-ok"]);
    assert!(report.violations.is_empty());
    assert!(report.unresolved.is_empty());
}

#[test]
fn a_later_fix_fails_and_the_first_commit_passes() {
    assert_eq!(
        locations(&["future-step"]),
        ["runs[0].findings[0].citations[2]"]
    );
    assert!(report(&["step-init-ok"]).violations.is_empty());
}

#[test]
fn a_later_fix_by_sha_fails_too() {
    assert_eq!(
        locations(&["future-sha"]),
        ["runs[0].findings[0].citations[2]"]
    );
}

#[test]
fn evidence_recorded_after_as_of_fails_and_exactly_at_as_of_passes() {
    assert_eq!(
        locations(&["future-recorded"]),
        ["runs[0].findings[0].citations[2]"]
    );
    assert!(report(&["recorded-equal-ok"]).violations.is_empty());
}

#[test]
fn evidence_valid_only_from_after_as_of_fails() {
    assert_eq!(
        locations(&["future-valid-from"]),
        ["runs[0].findings[0].citations[2]"]
    );
}

#[test]
fn a_commit_off_the_head_ancestry_fails_even_when_it_is_older() {
    // Dated 2026-01-03, before as_of and before the head step, but not an ancestor of it.
    assert_eq!(
        locations(&["side-branch"]),
        ["runs[0].findings[0].citations[2]"]
    );
    assert_eq!(
        locations(&["side-branch-sha"]),
        ["runs[0].findings[0].citations[2]"]
    );
}

#[test]
fn withdrawn_concerns_and_anchors_are_checked_too() {
    assert_eq!(
        locations(&["future-in-withdrawn"]),
        ["runs[0].withdrawn[0].citations[0]"]
    );
    assert_eq!(
        locations(&["future-anchor"]),
        ["runs[0].findings[0].anchor"]
    );
}

#[test]
fn what_cannot_be_resolved_passes_the_gate_and_is_recorded() {
    let report = report(&["unresolved"]);
    assert!(report.violations.is_empty());
    assert_eq!(
        report.unresolved,
        [
            "runs[0].findings[0].citations[2]",
            "runs[0].findings[0].citations[3]",
            "runs[0].findings[0].citations[4]",
        ]
    );
}

#[test]
fn runs_are_reported_by_position() {
    let found = locations(&["kb-ok", "future-step", "kb-ok", "future-recorded"]);
    assert_eq!(
        found,
        [
            "runs[1].findings[0].citations[2]",
            "runs[3].findings[0].citations[2]"
        ]
    );
}
