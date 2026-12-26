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
use kb_baseline::gate::future::{self, Position, Report, Section};
use kb_baseline::gitbuild;
use kb_baseline::review_output::{Citation, ReviewOutput};

/// Builds the case up to its `as_of` and checks the named runs.
fn report(names: &[&str]) -> Report {
    let runs: Vec<_> = names.iter().map(|name| run(name)).collect();
    report_of(&runs)
}

fn report_of(runs: &[ReviewOutput]) -> Report {
    let case = load_gates();
    let (_dir, root) = tempdir();
    let built = gitbuild::build(&case, &root.join("out"), Some(&case.case.as_of)).expect("build");
    built.check(&case.history).expect("shas");
    let git = kb_baseline::git::Git::read_only(&root.join("out/repo")).expect("git");
    future::check(&case, &built, &git, runs).expect("check runs")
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
    let shown: Vec<String> = report.unresolved.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        [
            "runs[0].findings[0].citations[2]",
            "runs[0].findings[0].citations[3]",
            "runs[0].findings[0].citations[4]",
        ]
    );
}

#[test]
fn unresolved_references_are_structured_so_scoring_need_not_parse_text() {
    let report = report(&["unresolved"]);
    let first = report.unresolved.first().expect("one unresolved");
    assert_eq!(
        *first,
        Position {
            run: 0,
            section: Section::Findings,
            item: 0,
            citation: Some(2)
        }
    );
    let anchor = Position {
        citation: None,
        ..first.clone()
    };
    assert_eq!(anchor.to_string(), "runs[0].findings[0].anchor");
    let withdrawn = Position {
        section: Section::Withdrawn,
        ..first.clone()
    };
    assert_eq!(withdrawn.to_string(), "runs[0].withdrawn[0].citations[2]");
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

const FUTURE_LOCATOR: &str = "https://tracker-east.example.invalid/issues/91?rev=1";
const PAST_LOCATOR: &str = "https://tracker-east.example.invalid/issues/77?rev=1";
const OTHER_PAST_LOCATOR: &str = "https://tracker-east.example.invalid/issues/88?rev=1";
const OWN_LOCATOR: &str = "https://tracker-east.example.invalid/issues/42?rev=3";

/// kb-ok with its evidence citation replaced by one for `evidence_id` and `locator`.
fn citing(evidence_id: &str, locator: Option<&str>) -> ReviewOutput {
    let mut output = run("kb-ok");
    output.findings[0].citations[1] = Citation::Evidence {
        evidence_id: evidence_id.to_owned(),
        locator: locator.map(str::to_owned),
    };
    output
}

fn place(report: &Report) -> (Vec<&str>, Vec<String>) {
    let violations = report.violations.iter().map(|v| v.location.as_str());
    let unresolved = report.unresolved.iter().map(ToString::to_string);
    (violations.collect(), unresolved.collect())
}

#[test]
fn a_locator_that_points_at_a_future_record_fails_whatever_the_id_says() {
    let report = report_of(&[citing("ev-42-v3", Some(FUTURE_LOCATOR))]);
    assert_eq!(
        place(&report),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
}

#[test]
fn an_id_and_a_locator_of_the_same_record_follow_the_usual_rule() {
    assert_eq!(
        place(&report_of(&[citing("ev-42-v3", Some(OWN_LOCATOR))])),
        (vec![], vec![])
    );
    let future = report_of(&[citing("ev-future-record-1", Some(FUTURE_LOCATOR))]);
    assert_eq!(
        place(&future),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
    assert_eq!(
        place(&report_of(&[citing("ev-42-v3", None)])),
        (vec![], vec![])
    );
}

#[test]
fn an_id_of_a_future_record_fails_even_with_a_locator_of_a_past_one() {
    // OTHER_PAST_LOCATOR belongs to a past record only, so this fails through the ID alone.
    // PAST_LOCATOR is shared with a future record and would fail through the locator instead.
    let report = report_of(&[citing("ev-future-record-1", Some(OTHER_PAST_LOCATOR))]);
    assert_eq!(
        place(&report),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
}

#[test]
fn an_id_and_a_locator_of_different_past_records_are_unresolved() {
    let report = report_of(&[citing("ev-42-v3", Some(OTHER_PAST_LOCATOR))]);
    assert_eq!(
        place(&report),
        (vec![], vec!["runs[0].findings[0].citations[1]".to_owned()])
    );
}

#[test]
fn a_locator_nobody_recorded_is_unresolved() {
    let unknown = "https://tracker-east.example.invalid/issues/1?rev=1";
    let report = report_of(&[citing("ev-42-v3", Some(unknown))]);
    assert_eq!(
        place(&report),
        (vec![], vec!["runs[0].findings[0].citations[1]".to_owned()])
    );
    let no_id = report_of(&[citing("ev-nobody", Some(OWN_LOCATOR))]);
    assert_eq!(
        place(&no_id),
        (vec![], vec!["runs[0].findings[0].citations[1]".to_owned()])
    );
}

#[test]
fn a_future_record_sharing_a_locator_with_a_past_one_is_not_hidden_by_it() {
    // `ev-caller-1` (past) and `ev-dup-late-1` (recorded after as_of) are two fragments of one
    // ticket and share a locator. Naming either by id with that locator must fail.
    let by_other_id = report_of(&[citing("ev-42-v3", Some(PAST_LOCATOR))]);
    assert_eq!(
        place(&by_other_id),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
    let by_past_id = report_of(&[citing("ev-caller-1", Some(PAST_LOCATOR))]);
    assert_eq!(
        place(&by_past_id),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
    let by_late_id = report_of(&[citing("ev-dup-late-1", Some(PAST_LOCATOR))]);
    assert_eq!(
        place(&by_late_id),
        (vec!["runs[0].findings[0].citations[1]"], vec![])
    );
    // Without a locator the id alone decides.
    assert_eq!(
        place(&report_of(&[citing("ev-caller-1", None)])),
        (vec![], vec![])
    );
}

/// kb-ok with its code citation replaced by one for `path` at `line` of `step:head`.
fn citing_code(path: &str, line: u32) -> ReviewOutput {
    let mut output = run("kb-ok");
    output.findings[0].citations[0] = Citation::Code {
        rev: kb_baseline::review_output::Rev::parse("step:head").expect("rev"),
        path: kb_baseline::relpath::RelPath::parse(path).expect("path"),
        line,
    };
    output
}

#[test]
fn a_code_citation_must_name_a_file_and_a_line_that_exist_at_that_commit() {
    // producer.py has two lines at `head`.
    for (path, line, resolved) in [
        ("orders/producer.py", 1, true),
        ("orders/producer.py", 2, true),
        ("orders/producer.py", 3, false),
        ("orders/missing.py", 1, false),
        ("orders", 1, false),
    ] {
        let report = report_of(&[citing_code(path, line)]);
        assert!(report.violations.is_empty(), "{path}:{line}");
        let shown: Vec<String> = report.unresolved.iter().map(ToString::to_string).collect();
        let want: Vec<&str> = if resolved {
            vec![]
        } else {
            vec!["runs[0].findings[0].citations[0]"]
        };
        assert_eq!(shown, want, "{path}:{line}");
    }
}

#[test]
fn a_file_that_did_not_exist_yet_at_the_cited_commit_is_unresolved() {
    let mut output = citing_code("orders/producer.py", 1);
    output.findings[0].citations[0] = Citation::Code {
        rev: kb_baseline::review_output::Rev::parse("step:init").expect("rev"),
        path: kb_baseline::relpath::RelPath::parse("orders/nope.py").expect("path"),
        line: 1,
    };
    assert_eq!(report_of(&[output]).unresolved.len(), 1);
}
