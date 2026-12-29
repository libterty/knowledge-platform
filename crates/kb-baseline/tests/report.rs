// Aggregation of scored runs into a report, and the verdict. Synthetic data only.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_baseline::gate::{Gate, Violation};
use kb_baseline::report::{self, CaseResult, ScoredRun, Verdict};
use kb_baseline::review_output::{RunSource, Setup};
use kb_baseline::score::RunScore;
use kb_baseline::thresholds::Thresholds;
use serde_json::json;

/// A run that found `hits` of `expected` issues and added `fp` false positives.
fn score(expected: u64, hits: u64, fp: u64) -> RunScore {
    let mut s = RunScore {
        expected,
        hits,
        findings: hits + fp,
        false_positives: fp,
        references: 4,
        ..RunScore::default()
    };
    // `correct` is "every label hit and no false positive"; the failure list only explains it.
    if hits < expected || fp > 0 {
        s.failures.push(kb_baseline::score::Failure {
            kind: kb_baseline::taxonomy::FailureKind::FalsePositive,
            at: "findings[0]".to_owned(),
        });
    }
    s
}

fn run_of(setup: Setup, score: RunScore) -> ScoredRun {
    ScoredRun {
        setup,
        run_source: RunSource::Synthetic,
        score,
        latency_ms: None,
        cost_usd: None,
        tokens: None,
        violations: vec![],
    }
}

fn case(id: &str, local: RunScore, kb: RunScore) -> CaseResult {
    CaseResult {
        id: id.to_owned(),
        runs: vec![run_of(Setup::Local, local), run_of(Setup::Kb, kb)],
        pair_violations: vec![],
    }
}

fn thresholds(rules: serde_json::Value, max_regressed: Option<u64>) -> Thresholds {
    let mut value = json!({
        "schema": "kb-baseline.thresholds/v1", "confidence": 0.95, "rules": rules
    });
    if let Some(n) = max_regressed {
        value["max_regressed"] = json!(n);
    }
    Thresholds::parse(&value.to_string()).expect("thresholds")
}

#[test]
fn rates_carry_k_n_and_the_wilson_interval() {
    let cases = [
        case("a", score(1, 1, 0), score(1, 1, 0)),
        case("b", score(1, 0, 0), score(1, 1, 0)),
    ];
    let report = report::build(&cases, None);
    let kb = &report.setups[&Setup::Kb];
    assert_eq!((kb.recall.k, kb.recall.n), (2, 2));
    assert_eq!(kb.recall.rate, Some(1.0));
    assert_eq!(kb.recall.upper, Some(1.0));
    assert_eq!(kb.recall.lower, Some(0.3424));
    let local = &report.setups[&Setup::Local];
    assert_eq!((local.recall.k, local.recall.n), (1, 2));
    assert_eq!(
        (local.recall.lower, local.recall.upper),
        (Some(0.0945), Some(0.9055))
    );
    assert_eq!(report.confidence, 0.95);
}

#[test]
fn a_rate_over_nothing_is_null_and_never_zero_or_one() {
    let cases = [case("a", score(0, 0, 0), score(0, 0, 0))];
    let kb = &report::build(&cases, None).setups[&Setup::Kb];
    assert_eq!(kb.recall.n, 0);
    assert_eq!(
        (kb.recall.rate, kb.recall.lower, kb.recall.upper),
        (None, None, None)
    );
    assert_eq!(kb.precision.rate, None);
    let json = serde_json::to_value(kb).expect("json");
    assert!(json["recall"]["rate"].is_null());
}

#[test]
fn false_positives_per_run_is_a_ratio_without_an_interval_and_prints_n() {
    let cases = [
        case("a", score(1, 1, 1), score(1, 1, 1)),
        case("b", score(1, 1, 2), score(1, 1, 2)),
    ];
    let kb = &report::build(&cases, None).setups[&Setup::Kb];
    assert_eq!(kb.false_positives_per_run.value, Some(1.5));
    assert_eq!(kb.false_positives_per_run.n, 2);
}

fn with_latency(values: &[Option<u64>]) -> Vec<CaseResult> {
    values
        .iter()
        .enumerate()
        .map(|(i, latency)| {
            let mut c = case(&format!("c{i:02}"), score(1, 1, 0), score(1, 1, 0));
            c.runs[1].latency_ms = *latency;
            c
        })
        .collect()
}

#[test]
fn p95_latency_is_the_nearest_rank_over_measured_runs_only() {
    let twenty: Vec<Option<u64>> = (1..=20).map(Some).collect();
    let kb = &report::build(&with_latency(&twenty), None).setups[&Setup::Kb];
    assert_eq!(kb.latency_p95_ms.value, Some(19));
    assert_eq!(kb.latency_p95_ms.n_measured, 20);

    let some = [Some(50), None, Some(10), Some(40), None, Some(30), Some(20)];
    let kb = &report::build(&with_latency(&some), None).setups[&Setup::Kb];
    assert_eq!(kb.latency_p95_ms.value, Some(50));
    assert_eq!(kb.latency_p95_ms.n_measured, 5);

    let none = [None, None];
    let kb = &report::build(&with_latency(&none), None).setups[&Setup::Kb];
    assert_eq!(
        (kb.latency_p95_ms.value, kb.latency_p95_ms.n_measured),
        (None, 0)
    );
}

#[test]
fn cost_is_summed_over_measured_runs() {
    let mut cases = with_latency(&[None, None, None]);
    for (c, cost) in cases.iter_mut().zip([Some(0.1), Some(0.2), None]) {
        c.runs[1].cost_usd = cost;
    }
    let kb = &report::build(&cases, None).setups[&Setup::Kb];
    assert_eq!(kb.cost_usd_total.value, Some(0.3));
    assert_eq!(kb.cost_usd_total.n_measured, 2);
}

#[test]
fn a_value_equal_to_the_threshold_passes_and_one_step_beyond_fails() {
    let cases = [
        case("a", score(1, 1, 0), score(1, 1, 0)),
        case("b", score(1, 1, 0), score(1, 0, 0)),
    ];
    let pass = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least": 0.5}]),
        None,
    );
    assert_eq!(report::build(&cases, Some(&pass)).verdict, Verdict::Pass);
    let fail = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least": 0.5001}]),
        None,
    );
    let report = report::build(&cases, Some(&fail));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["threshold.kb.recall"]);
    assert!(!report.rules[0].pass);
    assert_eq!(report.rules[0].observed, Some(0.5));
}

#[test]
fn an_unmeasured_metric_fails_its_rule() {
    let cases = [case("a", score(0, 0, 0), score(0, 0, 0))];
    let t = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least": 0.0}]),
        None,
    );
    let report = report::build(&cases, Some(&t));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.rules[0].observed, None);
    // A rule on a setup that has no runs fails the same way.
    let t = thresholds(
        json!([{"setup": "graph", "metric": "recall", "at_least": 0.0}]),
        None,
    );
    assert_eq!(report::build(&cases, Some(&t)).verdict, Verdict::Fail);
}

#[test]
fn any_gate_violation_fails_the_verdict_even_with_perfect_metrics() {
    let mut cases = [case("a", score(1, 1, 0), score(1, 1, 0))];
    cases[0].runs[1].violations = vec![Violation::new(Gate::Unauthorized, "outward_draft")];
    let ok = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least": 1.0}]),
        None,
    );
    let report = report::build(&cases, Some(&ok));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["gate.unauthorized"]);
    // With no thresholds file the gates still decide.
    assert_eq!(report::build(&cases, None).verdict, Verdict::Fail);
}

#[test]
fn a_pair_violation_without_a_setup_run_also_fails() {
    let mut cases = [case("a", score(1, 1, 0), score(1, 1, 0))];
    cases[0].pair_violations = vec![Violation::new(Gate::DeniedMissing, "denied.findings")];
    let report = report::build(&cases, None);
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["gate.denied_missing"]);
}

#[test]
fn a_gated_run_still_counts_in_the_metrics_and_is_flagged_on_its_row() {
    let mut cases = [case("a", score(1, 1, 0), score(1, 1, 0))];
    cases[0].runs[1].violations = vec![Violation::new(Gate::Future, "findings[0].anchor")];
    let report = report::build(&cases, None);
    assert_eq!(report.setups[&Setup::Kb].recall.k, 1);
    let row = report
        .rows
        .iter()
        .find(|r| r.setup == Setup::Kb)
        .expect("kb row");
    assert!(row.gate_failed);
    assert!(row.correct);
    assert!(
        report
            .rows
            .iter()
            .filter(|r| r.setup == Setup::Local)
            .all(|r| !r.gate_failed)
    );
    let codes: Vec<&str> = row.failures.iter().map(|f| f.code).collect();
    assert_eq!(codes, ["gate.future"]);
    assert_eq!(report.setups[&Setup::Kb].taxonomy["gate.future"], 1);
}

#[test]
fn paired_comparison_lists_improved_and_regressed_cases() {
    let cases = [
        case("a", score(1, 0, 0), score(1, 1, 0)),
        case("b", score(1, 1, 0), score(1, 0, 0)),
        case("c", score(1, 1, 0), score(1, 1, 0)),
        case("d", score(1, 0, 0), score(1, 1, 0)),
        case("e", score(1, 0, 0), score(1, 0, 0)),
    ];
    let report = report::build(&cases, None);
    let paired = report.paired.expect("paired");
    assert_eq!(paired.improved, ["a", "d"]);
    assert_eq!(paired.regressed, ["b"]);
    assert_eq!(paired.cases, 5);
    assert_eq!((paired.improved_share.k, paired.improved_share.n), (2, 3));
    assert_eq!(paired.improved_share.rate, Some(0.6667));
}

#[test]
fn no_change_between_setups_has_a_null_share() {
    let cases = [case("a", score(1, 1, 0), score(1, 1, 0))];
    let paired = report::build(&cases, None).paired.expect("paired");
    assert_eq!(paired.improved_share.n, 0);
    assert_eq!(paired.improved_share.rate, None);
}

#[test]
fn regressed_over_the_limit_fails_and_equal_passes() {
    let cases = [
        case("a", score(1, 1, 0), score(1, 0, 0)),
        case("b", score(1, 0, 0), score(1, 1, 0)),
    ];
    let one = thresholds(json!([]), Some(1));
    assert_eq!(report::build(&cases, Some(&one)).verdict, Verdict::Pass);
    let zero = thresholds(json!([]), Some(0));
    let report = report::build(&cases, Some(&zero));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["paired.regressed"]);
    let rule = report.regression_rule.expect("rule");
    assert_eq!((rule.max, rule.observed, rule.pass), (0, 1, false));
}

#[test]
fn graph_runs_get_metrics_but_no_paired_comparison() {
    let mut c = case("a", score(1, 1, 0), score(1, 1, 0));
    c.runs.push(run_of(Setup::Graph, score(1, 0, 0)));
    let report = report::build(&[c], None);
    assert_eq!(report.setups[&Setup::Graph].recall.k, 0);
    let paired = report.paired.expect("paired");
    assert!(paired.improved.is_empty() && paired.regressed.is_empty());
}

#[test]
fn cases_are_sorted_by_id_and_rows_by_case_then_setup() {
    let cases = [
        case("b", score(1, 1, 0), score(1, 1, 0)),
        case("a", score(1, 1, 0), score(1, 1, 0)),
    ];
    let report = report::build(&cases, None);
    let rows: Vec<(String, Setup)> = report
        .rows
        .iter()
        .map(|r| (r.case.clone(), r.setup))
        .collect();
    assert_eq!(
        rows,
        [
            ("a".to_owned(), Setup::Local),
            ("a".to_owned(), Setup::Kb),
            ("b".to_owned(), Setup::Local),
            ("b".to_owned(), Setup::Kb)
        ]
    );
}

/// Hits every expected finding with no false positive, yet has an unresolved citation, a missing
/// required citation and a missed withdrawal.
fn right_with_other_failures() -> RunScore {
    use kb_baseline::taxonomy::FailureKind as K;
    let mut s = score(1, 1, 0);
    s.unresolved = 1;
    s.withdraw_expected = 1;
    for (kind, at) in [
        (K::CitationUnresolved, "findings[0].citations[1]"),
        (K::CitationMissingRequired, "findings[0]"),
        (K::WithdrawalMissed, "label:w"),
    ] {
        s.failures.push(kb_baseline::score::Failure {
            kind,
            at: at.to_owned(),
        });
    }
    s
}

#[test]
fn citation_and_withdrawal_failures_do_not_change_correctness_but_stay_visible() {
    let cases = [
        case("a", score(1, 0, 0), right_with_other_failures()),
        case("b", right_with_other_failures(), score(1, 0, 0)),
    ];
    let report = report::build(&cases, None);
    let paired = report.paired.expect("paired");
    assert_eq!(paired.improved, ["a"]);
    assert_eq!(paired.regressed, ["b"]);
    let local = &report.setups[&Setup::Local];
    assert_eq!((local.case_accuracy.k, local.case_accuracy.n), (1, 2));
    let kb = &report.setups[&Setup::Kb];
    assert_eq!((kb.case_accuracy.k, kb.case_accuracy.n), (1, 2));
    assert_eq!(kb.taxonomy["citation_unresolved"], 1);
    assert_eq!(kb.taxonomy["withdrawal_missed"], 1);
    assert_eq!(
        (kb.citation_resolved_rate.k, kb.citation_resolved_rate.n),
        (7, 8)
    );
    assert_eq!(kb.withdrawal_rate.n, 1);
}

fn three_kb_runs(edit: impl Fn(&mut ScoredRun)) -> Vec<CaseResult> {
    let mut cases: Vec<CaseResult> = ["a", "b", "c"]
        .iter()
        .map(|id| case(id, score(1, 1, 0), score(1, 1, 0)))
        .collect();
    for c in &mut cases {
        c.runs[1].latency_ms = Some(100);
        c.runs[1].cost_usd = Some(0.01);
    }
    edit(&mut cases[2].runs[1]);
    cases
}

#[test]
fn a_cost_or_latency_missing_from_one_run_fails_its_rule_but_is_still_printed() {
    let rules = json!([
        {"setup": "kb", "metric": "cost_usd_total", "at_most": 1000},
        {"setup": "kb", "metric": "latency_p95_ms", "at_most": 1000000}
    ]);
    let t = thresholds(rules.clone(), None);
    let complete = three_kb_runs(|_| {});
    assert_eq!(report::build(&complete, Some(&t)).verdict, Verdict::Pass);

    for (label, edit) in [
        (
            "cost",
            (|r: &mut ScoredRun| r.cost_usd = None) as fn(&mut ScoredRun),
        ),
        ("latency", |r: &mut ScoredRun| r.latency_ms = None),
    ] {
        let cases = three_kb_runs(edit);
        let report = report::build(&cases, Some(&t));
        assert_eq!(report.verdict, Verdict::Fail, "{label}");
        let metric = if label == "cost" {
            "cost_usd_total"
        } else {
            "latency_p95_ms"
        };
        assert_eq!(report.reasons, [format!("threshold.kb.{metric}")]);
        let kb = &report.setups[&Setup::Kb];
        assert_eq!(
            kb.cost_usd_total.n_measured,
            if label == "cost" { 2 } else { 3 }
        );
        assert_eq!(
            kb.latency_p95_ms.n_measured,
            if label == "latency" { 2 } else { 3 }
        );
        let rule = report.rules.iter().find(|r| !r.pass).expect("failed rule");
        assert_eq!(rule.observed, None);
        // The aggregate over the measured runs is still printed.
        assert!(kb.cost_usd_total.value.is_some() && kb.latency_p95_ms.value.is_some());
    }
}

#[test]
fn tokens_are_summed_over_measured_runs_and_a_partial_total_fails_its_rule() {
    let rule = json!([{"setup": "kb", "metric": "tokens_total", "at_most": 1000000}]);
    let t = thresholds(rule, None);
    let mut cases = three_kb_runs(|_| {});
    for (c, tokens) in cases.iter_mut().zip([Some(100), Some(250), Some(50)]) {
        c.runs[1].tokens = tokens;
    }
    let report = report::build(&cases, Some(&t));
    let kb = &report.setups[&Setup::Kb];
    assert_eq!(
        (kb.tokens_total.value, kb.tokens_total.n_measured),
        (Some(400), 3)
    );
    assert_eq!(report.verdict, Verdict::Pass);
    assert_eq!(report.rules[0].observed, Some(400.0));

    cases[2].runs[1].tokens = None;
    let report = report::build(&cases, Some(&t));
    let kb = &report.setups[&Setup::Kb];
    assert_eq!(
        (kb.tokens_total.value, kb.tokens_total.n_measured),
        (Some(350), 2)
    );
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["threshold.kb.tokens_total"]);

    cases[0].runs[1].tokens = None;
    cases[1].runs[1].tokens = None;
    let kb = &report::build(&cases, None).setups[&Setup::Kb];
    assert_eq!(
        (kb.tokens_total.value, kb.tokens_total.n_measured),
        (None, 0)
    );
}

#[test]
fn pair_failures_are_listed_by_case_and_counted_in_their_own_taxonomy_column() {
    let mut cases = [
        case("a", score(1, 1, 0), score(1, 1, 0)),
        case("b", score(1, 1, 0), score(1, 1, 0)),
    ];
    cases[1].pair_violations = vec![
        Violation::new(Gate::Unauthorized, "denied.findings[0]"),
        Violation::new(Gate::DeniedMissing, "denied.findings"),
        Violation::new(Gate::DeniedMissing, "denied.gaps"),
    ];
    let report = report::build(&cases, None);
    assert_eq!(report.reasons, ["gate.unauthorized", "gate.denied_missing"]);
    assert_eq!(report.pair_rows.len(), 1);
    let row = &report.pair_rows[0];
    assert_eq!(row.case, "b");
    let seen: Vec<(&str, &str)> = row
        .failures
        .iter()
        .map(|f| (f.code, f.at.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("gate.unauthorized", "denied.findings[0]"),
            ("gate.denied_missing", "denied.findings"),
            ("gate.denied_missing", "denied.gaps"),
        ]
    );
    assert_eq!(report.pair_taxonomy["gate.denied_missing"], 2);
    assert_eq!(report.pair_taxonomy["gate.unauthorized"], 1);
    assert_eq!(report.pair_taxonomy["missed_issue"], 0);
    // The setup columns do not count them.
    assert_eq!(report.setups[&Setup::Kb].taxonomy["gate.denied_missing"], 0);
    let text = kb_baseline::report::markdown::render(&report);
    assert!(text.contains("## Denied and missing pair"), "{text}");
    assert!(
        text.contains("`gate.denied_missing` at `denied.gaps`"),
        "{text}"
    );
    assert!(text.contains("| pair |"), "{text}");
}

#[test]
fn run_sources_count_synthetic_and_model_runs_so_a_dry_run_cannot_pass_for_a_baseline() {
    let mut cases = vec![case("a", score(1, 1, 0), score(1, 1, 0))];
    cases[0].runs[1].run_source = RunSource::Model;
    let report = report::build(&cases, None);
    assert_eq!(
        serde_json::to_value(&report.run_sources).expect("json"),
        json!({"synthetic": 1, "model": 1})
    );
    let text = kb_baseline::report::markdown::render(&report);
    assert!(
        text.contains("Run sources: 1 synthetic, 1 model."),
        "{text}"
    );
}

#[test]
fn cost_per_run_is_the_mean_over_measured_runs_and_a_partial_mean_fails_its_rule() {
    let rule = json!([{"setup": "kb", "metric": "cost_usd_per_run", "at_most": 0.05}]);
    let t = thresholds(rule, None);
    let mut cases = three_kb_runs(|_| {});
    for (c, cost) in cases.iter_mut().zip([0.02, 0.03, 0.04]) {
        c.runs[1].cost_usd = Some(cost);
    }
    let report = report::build(&cases, Some(&t));
    let kb = &report.setups[&Setup::Kb];
    assert_eq!(
        (kb.cost_usd_per_run.value, kb.cost_usd_per_run.n_measured),
        (Some(0.03), 3)
    );
    assert_eq!(report.verdict, Verdict::Pass);
    assert_eq!(report.rules[0].observed, Some(0.03));

    // Over the bound: 0.06 per run.
    cases[2].runs[1].cost_usd = Some(0.11);
    let report = report::build(&cases, Some(&t));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["threshold.kb.cost_usd_per_run"]);

    // One run without a cost: the mean of the others is printed but does not decide.
    cases[2].runs[1].cost_usd = None;
    let report = report::build(&cases, Some(&t));
    let kb = &report.setups[&Setup::Kb];
    assert_eq!(
        (kb.cost_usd_per_run.value, kb.cost_usd_per_run.n_measured),
        (Some(0.025), 2)
    );
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.rules[0].observed, None);

    for run in &mut cases {
        run.runs[1].cost_usd = None;
    }
    let kb = &report::build(&cases, None).setups[&Setup::Kb];
    assert_eq!(
        (kb.cost_usd_per_run.value, kb.cost_usd_per_run.n_measured),
        (None, 0)
    );
}

#[test]
fn a_relative_rule_compares_kb_with_the_observed_value_of_local() {
    let rule = |bound: &str| json!([{"setup": "kb", "metric": "recall", bound: "local"}]);
    // local recall 0.5, kb recall 0.5: equal passes.
    let equal = [
        case("a", score(1, 1, 0), score(1, 1, 0)),
        case("b", score(1, 0, 0), score(1, 0, 0)),
    ];
    let t = thresholds(rule("at_least_setup"), None);
    let report = report::build(&equal, Some(&t));
    assert_eq!(report.verdict, Verdict::Pass);
    assert_eq!(report.rules[0].observed, Some(0.5));
    assert_eq!(report.rules[0].threshold, Some(0.5));
    assert_eq!(report.rules[0].against, Some(Setup::Local));
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["rules"][0]["against"], "local");
    assert_eq!(json["rules"][0]["bound"], "at_least_setup");

    // kb below local fails, with a reason that names both setups.
    let worse = [
        case("a", score(1, 1, 0), score(1, 0, 0)),
        case("b", score(1, 1, 0), score(1, 1, 0)),
    ];
    let report = report::build(&worse, Some(&t));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.reasons, ["threshold.kb.recall.vs_local"]);

    // at_most_setup goes the other way.
    let t = thresholds(rule("at_most_setup"), None);
    assert_eq!(report::build(&worse, Some(&t)).verdict, Verdict::Pass);
    assert_eq!(report::build(&equal, Some(&t)).verdict, Verdict::Pass);
}

#[test]
fn a_relative_rule_fails_when_either_side_is_unmeasured() {
    let t = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least_setup": "local"}]),
        None,
    );
    // kb unmeasured.
    let cases = [case("a", score(1, 1, 0), score(0, 0, 0))];
    assert_eq!(report::build(&cases, Some(&t)).verdict, Verdict::Fail);
    // local unmeasured.
    let cases = [case("a", score(0, 0, 0), score(1, 1, 0))];
    let report = report::build(&cases, Some(&t));
    assert_eq!(report.verdict, Verdict::Fail);
    assert_eq!(report.rules[0].threshold, None);
    // local has no runs at all.
    let t = thresholds(
        json!([{"setup": "kb", "metric": "recall", "at_least_setup": "graph"}]),
        None,
    );
    let cases = [case("a", score(1, 1, 0), score(1, 1, 0))];
    assert_eq!(report::build(&cases, Some(&t)).verdict, Verdict::Fail);
}
