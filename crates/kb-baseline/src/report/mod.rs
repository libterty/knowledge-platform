//! The comparison report: per-case rows, per-setup metrics with Wilson intervals, the paired
//! comparison of `local` and `kb`, and the verdict.
//!
//! The report holds case ids, label ids, setups, counts, positions (`findings[1]`), gate names and
//! taxonomy codes. It never holds an `evidence_id` (the id of a record the reader may not see is a
//! canary), a finding title, an outward draft or an excerpt. It is reproducible: cases are sorted, maps
//! are ordered, and there are no timestamps or input paths.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::gate::Violation;
use crate::review_output::{RunSource, Setup};
use crate::score::RunScore;
use crate::score::wilson::wilson;
use crate::thresholds::{Metric, Rule, Thresholds};

mod aggregate;
pub mod load;
pub mod markdown;

pub use aggregate::{Measured, Paired, Rate, SetupSummary};

/// The confidence level when no thresholds file names one.
const DEFAULT_CONFIDENCE: f64 = 0.95;
const DEFAULT_Z: f64 = 1.96;

/// One case with each of its runs scored. Built by [`load`], or by hand in tests.
#[derive(Debug)]
pub struct CaseResult {
    pub id: String,
    pub runs: Vec<ScoredRun>,
    /// Violations of the denied/missing pair, which belongs to no setup.
    pub pair_violations: Vec<Violation>,
}

#[derive(Debug)]
pub struct ScoredRun {
    pub setup: Setup,
    pub run_source: RunSource,
    pub score: RunScore,
    pub latency_ms: Option<u64>,
    pub cost_usd: Option<f64>,
    pub tokens: Option<u64>,
    /// Gate violations of this run, with the location inside the run (`findings[0].anchor`).
    pub violations: Vec<Violation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Fail,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub verdict: Verdict,
    /// Why the verdict is `fail`: gate codes, `threshold.<setup>.<metric>`, `paired.regressed`.
    pub reasons: Vec<String>,
    pub confidence: f64,
    pub cases: u64,
    /// How many scored runs were synthetic and how many came from a model. A report over synthetic
    /// runs is a dry run of the pipeline, not a baseline. The denied/missing pair is not counted.
    pub run_sources: RunSources,
    pub setups: BTreeMap<Setup, SetupSummary>,
    pub paired: Option<Paired>,
    pub rules: Vec<RuleResult>,
    pub regression_rule: Option<RegressionRule>,
    pub rows: Vec<CaseRow>,
    /// Failures of the denied/missing pair, by case. They belong to no setup.
    pub pair_rows: Vec<PairRow>,
    /// Counts of every code over `pair_rows`: the `pair` column next to the setups' taxonomies.
    pub pair_taxonomy: BTreeMap<&'static str, u64>,
    /// The thresholds file as it was read, so the report shows what it was judged against.
    pub thresholds: Option<Thresholds>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct RunSources {
    pub synthetic: u64,
    pub model: u64,
}

fn count_sources(cases: &[&CaseResult]) -> RunSources {
    let mut counts = RunSources::default();
    for run in cases.iter().flat_map(|c| &c.runs) {
        match run.run_source {
            RunSource::Synthetic => counts.synthetic += 1,
            RunSource::Model => counts.model += 1,
        }
    }
    counts
}

#[derive(Debug, Serialize)]
pub struct CaseRow {
    pub case: String,
    pub setup: Setup,
    pub gate_failed: bool,
    pub correct: bool,
    pub expected: u64,
    pub hits: u64,
    pub findings: u64,
    pub false_positives: u64,
    pub failures: Vec<FailureRow>,
}

#[derive(Debug, Serialize)]
pub struct PairRow {
    pub case: String,
    /// Positions such as `denied.findings[0]` or `missing.gaps`, never content.
    pub failures: Vec<FailureRow>,
}

#[derive(Debug, Serialize)]
pub struct FailureRow {
    pub code: &'static str,
    pub at: String,
}

#[derive(Debug, Serialize)]
pub struct RuleResult {
    pub setup: Setup,
    pub metric: Metric,
    /// `at_least`, `at_most`, `at_least_setup` or `at_most_setup`.
    pub bound: &'static str,
    /// The number of an absolute rule, or the observed value of `against` for a relative one
    /// (`null` when that was not measured).
    pub threshold: Option<f64>,
    /// The setup a relative rule compares with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub against: Option<Setup>,
    pub observed: Option<f64>,
    pub pass: bool,
}

#[derive(Debug, Serialize)]
pub struct RegressionRule {
    pub max: u64,
    pub observed: u64,
    pub pass: bool,
}

/// Rounds to the four decimals the report prints, so what a rule judges is what a reader sees.
pub(crate) fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

pub fn build(cases: &[CaseResult], thresholds: Option<&Thresholds>) -> Report {
    let mut sorted: Vec<&CaseResult> = cases.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let z = thresholds.map_or(DEFAULT_Z, Thresholds::z);
    let setups = aggregate::summaries(&sorted, z);
    let paired = aggregate::paired(&sorted, z);
    let rows = aggregate::rows(&sorted);
    let pair_rows = aggregate::pair_rows(&sorted);
    let pair_taxonomy = aggregate::pair_taxonomy(&pair_rows);
    let rules = thresholds.map_or_else(Vec::new, |t| judge_rules(&setups, &t.rules));
    let regression_rule = thresholds.and_then(|t| regression(t.max_regressed, paired.as_ref()));
    let mut reasons = gate_reasons(&sorted);
    reasons.extend(rules.iter().filter(|r| !r.pass).map(rule_reason));
    if regression_rule.as_ref().is_some_and(|r| !r.pass) {
        reasons.push("paired.regressed".to_owned());
    }
    Report {
        schema: "kb-baseline.report/v1",
        verdict: if reasons.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        reasons,
        confidence: thresholds.map_or(DEFAULT_CONFIDENCE, |t| t.confidence),
        cases: u64::try_from(sorted.len()).unwrap_or(u64::MAX),
        run_sources: count_sources(&sorted),
        setups,
        paired,
        rules,
        regression_rule,
        rows,
        pair_rows,
        pair_taxonomy,
        thresholds: thresholds.cloned(),
    }
}

fn rule_reason(rule: &RuleResult) -> String {
    let base = format!(
        "threshold.{}.{}",
        wire_name(&rule.setup),
        wire_name(&rule.metric)
    );
    match &rule.against {
        Some(other) => format!("{base}.vs_{}", wire_name(other)),
        None => base,
    }
}

/// The name a unit enum has in JSON, such as `kb` or `false_positives_per_run`.
pub(crate) fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

fn judge_rules(setups: &BTreeMap<Setup, SetupSummary>, rules: &[Rule]) -> Vec<RuleResult> {
    rules
        .iter()
        .map(|rule| {
            let observed = setups
                .get(&rule.setup)
                .and_then(|summary| summary.observed(rule.metric));
            let (bound, threshold, against) = match (rule.at_least, rule.at_most, rule.against()) {
                (Some(t), ..) => ("at_least", Some(t), None),
                (None, Some(t), _) => ("at_most", Some(t), None),
                (None, None, other) => {
                    let name = if rule.at_least_setup.is_some() {
                        "at_least_setup"
                    } else {
                        "at_most_setup"
                    };
                    let value = other
                        .and_then(|o| setups.get(&o))
                        .and_then(|summary| summary.observed(rule.metric));
                    (name, value, other)
                }
            };
            let pass = if against.is_some() {
                rule.holds_against(observed, threshold)
            } else {
                rule.holds(observed)
            };
            RuleResult {
                setup: rule.setup,
                metric: rule.metric,
                bound,
                threshold,
                against,
                observed,
                pass,
            }
        })
        .collect()
}

fn regression(max: Option<u64>, paired: Option<&Paired>) -> Option<RegressionRule> {
    let max = max?;
    // No paired comparison means nothing was shown, which cannot pass a rule about regressions.
    let observed = paired.map(|p| u64::try_from(p.regressed.len()).unwrap_or(u64::MAX));
    Some(RegressionRule {
        max,
        observed: observed.unwrap_or(u64::MAX),
        pass: observed.is_some_and(|n| n <= max),
    })
}

/// Gate codes that fired anywhere, once each, in the taxonomy's order.
fn gate_reasons(cases: &[&CaseResult]) -> Vec<String> {
    let mut gates: Vec<crate::taxonomy::FailureKind> = cases
        .iter()
        .flat_map(|c| {
            let runs = c.runs.iter().flat_map(|r| r.violations.iter());
            runs.chain(c.pair_violations.iter())
        })
        .map(|v| v.gate.into())
        .collect();
    gates.sort();
    gates.dedup();
    gates.into_iter().map(|k| k.code().to_owned()).collect()
}

impl Rate {
    pub fn new(k: u64, n: u64, z: f64) -> Self {
        let interval = wilson(k, n, z);
        Self {
            k,
            n,
            rate: (n > 0).then(|| round4(k as f64 / n as f64)),
            lower: interval.map(|i| round4(i.lower)),
            upper: interval.map(|i| round4(i.upper)),
        }
    }
}
