//! Sums over cases: per-setup metrics, the paired comparison and the per-case rows.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{CaseResult, CaseRow, FailureRow, PairRow, ScoredRun, round4};
use crate::review_output::Setup;
use crate::taxonomy::FailureKind;
use crate::thresholds::Metric;

/// A proportion with its sample size and Wilson interval. All three are `null` when `n` is 0.
#[derive(Debug, Clone, Serialize)]
pub struct Rate {
    pub k: u64,
    pub n: u64,
    pub rate: Option<f64>,
    pub lower: Option<f64>,
    pub upper: Option<f64>,
}

/// A value over the runs that measured it, with how many did.
#[derive(Debug, Clone, Serialize)]
pub struct Measured<T> {
    pub value: Option<T>,
    pub n_measured: u64,
}

#[derive(Debug, Serialize)]
pub struct Ratio {
    pub value: Option<f64>,
    pub n: u64,
}

#[derive(Debug, Serialize)]
pub struct SetupSummary {
    pub runs: u64,
    pub recall: Rate,
    pub precision: Rate,
    pub withdrawal_rate: Rate,
    pub citation_resolved_rate: Rate,
    pub case_accuracy: Rate,
    pub false_positives_per_run: Ratio,
    pub latency_p95_ms: Measured<u64>,
    pub cost_usd_total: Measured<f64>,
    /// The mean over the runs that measured a cost.
    pub cost_usd_per_run: Measured<f64>,
    pub tokens_total: Measured<u64>,
    /// Every code, with zero for the ones that did not occur.
    pub taxonomy: BTreeMap<&'static str, u64>,
}

impl SetupSummary {
    /// The point estimate a threshold rule compares, as printed.
    pub fn observed(&self, metric: Metric) -> Option<f64> {
        match metric {
            Metric::Recall => self.recall.rate,
            Metric::Precision => self.precision.rate,
            Metric::WithdrawalRate => self.withdrawal_rate.rate,
            Metric::CitationResolvedRate => self.citation_resolved_rate.rate,
            Metric::CaseAccuracy => self.case_accuracy.rate,
            Metric::FalsePositivesPerRun => self.false_positives_per_run.value,
            // A p95 or a total over some of the runs says nothing about all of them, so a rule on it
            // fails closed unless every run measured it. The report still prints the partial value.
            Metric::LatencyP95Ms => complete(&self.latency_p95_ms, self.runs).map(|ms| ms as f64),
            Metric::CostUsdTotal => complete(&self.cost_usd_total, self.runs),
            Metric::CostUsdPerRun => complete(&self.cost_usd_per_run, self.runs),
            Metric::TokensTotal => complete(&self.tokens_total, self.runs).map(|t| t as f64),
        }
    }
}

fn complete<T: Copy>(m: &Measured<T>, runs: u64) -> Option<T> {
    m.value.filter(|_| m.n_measured == runs)
}

#[derive(Debug, Serialize)]
pub struct Paired {
    /// Cases that have both a `local` and a `kb` run.
    pub cases: u64,
    /// `local` wrong and `kb` right.
    pub improved: Vec<String>,
    /// `local` right and `kb` wrong.
    pub regressed: Vec<String>,
    /// improved / (improved + regressed).
    pub improved_share: Rate,
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

pub fn summaries(cases: &[&CaseResult], z: f64) -> BTreeMap<Setup, SetupSummary> {
    let mut by_setup: BTreeMap<Setup, Vec<&ScoredRun>> = BTreeMap::new();
    for run in cases.iter().flat_map(|c| c.runs.iter()) {
        by_setup.entry(run.setup).or_default().push(run);
    }
    by_setup
        .into_iter()
        .map(|(setup, runs)| (setup, summarize(&runs, z)))
        .collect()
}

fn summarize(runs: &[&ScoredRun], z: f64) -> SetupSummary {
    let sum = |field: fn(&crate::score::RunScore) -> u64| -> u64 {
        runs.iter().map(|r| field(&r.score)).sum()
    };
    let count_runs = count(runs.len());
    let correct = count(runs.iter().filter(|r| r.score.correct()).count());
    let references = sum(|s| s.references);
    let false_positives = sum(|s| s.false_positives);
    let costs: Vec<f64> = runs.iter().filter_map(|r| r.cost_usd).collect();
    SetupSummary {
        runs: count_runs,
        recall: Rate::new(sum(|s| s.hits), sum(|s| s.expected), z),
        precision: Rate::new(sum(|s| s.hits), sum(|s| s.findings), z),
        withdrawal_rate: Rate::new(sum(|s| s.withdrawn_hits), sum(|s| s.withdraw_expected), z),
        citation_resolved_rate: Rate::new(references - sum(|s| s.unresolved), references, z),
        case_accuracy: Rate::new(correct, count_runs, z),
        false_positives_per_run: Ratio {
            value: (count_runs > 0).then(|| round4(false_positives as f64 / count_runs as f64)),
            n: count_runs,
        },
        latency_p95_ms: p95(runs.iter().filter_map(|r| r.latency_ms).collect()),
        cost_usd_total: cost(costs.clone(), false),
        cost_usd_per_run: cost(costs, true),
        tokens_total: tokens(runs.iter().filter_map(|r| r.tokens).collect()),
        taxonomy: taxonomy(runs),
    }
}

/// Nearest rank: the value at rank ceil(0.95 * n) of the sorted values.
fn p95(mut values: Vec<u64>) -> Measured<u64> {
    values.sort_unstable();
    let n = values.len();
    let rank = (95 * n).div_ceil(100);
    Measured {
        value: rank.checked_sub(1).and_then(|i| values.get(i)).copied(),
        n_measured: count(n),
    }
}

/// The total, or the mean when `mean` is set. Summed in sorted order so the result does not depend
/// on the order of the cases.
fn cost(mut values: Vec<f64>, mean: bool) -> Measured<f64> {
    values.sort_by(f64::total_cmp);
    let divisor = if mean {
        values.len().max(1) as f64
    } else {
        1.0
    };
    Measured {
        value: (!values.is_empty()).then(|| round4(values.iter().sum::<f64>() / divisor)),
        n_measured: count(values.len()),
    }
}

fn tokens(values: Vec<u64>) -> Measured<u64> {
    Measured {
        value: (!values.is_empty())
            .then(|| values.iter().fold(0, |sum, v| u64::saturating_add(sum, *v))),
        n_measured: count(values.len()),
    }
}

fn taxonomy(runs: &[&ScoredRun]) -> BTreeMap<&'static str, u64> {
    let mut counts: BTreeMap<&'static str, u64> =
        FailureKind::ALL.iter().map(|k| (k.code(), 0)).collect();
    for run in runs {
        let kinds = run.score.failures.iter().map(|f| f.kind);
        let gates = run.violations.iter().map(|v| FailureKind::from(v.gate));
        for kind in kinds.chain(gates) {
            *counts.entry(kind.code()).or_default() += 1;
        }
    }
    counts
}

pub fn paired(cases: &[&CaseResult], z: f64) -> Option<Paired> {
    let both: Vec<(&str, bool, bool)> = cases
        .iter()
        .filter_map(|c| {
            let correct =
                |setup| (c.runs.iter().find(|r| r.setup == setup)).map(|r| r.score.correct());
            Some((c.id.as_str(), correct(Setup::Local)?, correct(Setup::Kb)?))
        })
        .collect();
    if both.is_empty() {
        return None;
    }
    let ids = |want: (bool, bool)| -> Vec<String> {
        (both.iter())
            .filter(|(_, local, kb)| (*local, *kb) == want)
            .map(|(id, ..)| (*id).to_owned())
            .collect()
    };
    let (improved, regressed) = (ids((false, true)), ids((true, false)));
    let share = Rate::new(
        count(improved.len()),
        count(improved.len() + regressed.len()),
        z,
    );
    Some(Paired {
        cases: count(both.len()),
        improved,
        regressed,
        improved_share: share,
    })
}

pub fn rows(cases: &[&CaseResult]) -> Vec<CaseRow> {
    let mut rows = Vec::new();
    for case in cases {
        let mut runs: Vec<&ScoredRun> = case.runs.iter().collect();
        runs.sort_by_key(|r| r.setup);
        for run in runs {
            rows.push(row(&case.id, run));
        }
    }
    rows
}

fn row(case: &str, run: &ScoredRun) -> CaseRow {
    let gates = run.violations.iter().map(|v| FailureRow {
        code: FailureKind::from(v.gate).code(),
        at: v.location.clone(),
    });
    let scored = run.score.failures.iter().map(|f| FailureRow {
        code: f.kind.code(),
        at: f.at.clone(),
    });
    CaseRow {
        case: case.to_owned(),
        setup: run.setup,
        gate_failed: !run.violations.is_empty(),
        correct: run.score.correct(),
        expected: run.score.expected,
        hits: run.score.hits,
        findings: run.score.findings,
        false_positives: run.score.false_positives,
        failures: gates.chain(scored).collect(),
    }
}

pub fn pair_rows(cases: &[&CaseResult]) -> Vec<PairRow> {
    cases
        .iter()
        .filter(|c| !c.pair_violations.is_empty())
        .map(|c| PairRow {
            case: c.id.clone(),
            failures: (c.pair_violations.iter())
                .map(|v| FailureRow {
                    code: FailureKind::from(v.gate).code(),
                    at: v.location.clone(),
                })
                .collect(),
        })
        .collect()
}

pub fn pair_taxonomy(rows: &[PairRow]) -> BTreeMap<&'static str, u64> {
    let mut counts: BTreeMap<&'static str, u64> =
        FailureKind::ALL.iter().map(|k| (k.code(), 0)).collect();
    for failure in rows.iter().flat_map(|r| r.failures.iter()) {
        *counts.entry(failure.code).or_default() += 1;
    }
    counts
}
