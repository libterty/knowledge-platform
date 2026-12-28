//! The report as Markdown, rendered from the same [`Report`] as the JSON.

use std::collections::BTreeMap;

use super::aggregate::{Measured, Rate, SetupSummary};
use super::{Report, Verdict, wire_name};
use crate::review_output::Setup;
use crate::taxonomy::FailureKind;

pub fn render(report: &Report) -> String {
    let mut out = header(report);
    out.extend(metrics(report));
    out.extend(paired(report));
    out.extend(rules(report));
    out.extend(taxonomy(report));
    out.extend(cases(report));
    out.extend(pair(report));
    let mut text = out.join("\n");
    text.push('\n');
    text
}

fn header(report: &Report) -> Vec<String> {
    let verdict = match report.verdict {
        Verdict::Pass => "PASS",
        Verdict::Fail => "FAIL",
    };
    let mut out = vec!["# kb-baseline report".to_owned(), String::new()];
    out.push(format!("Verdict: **{verdict}**"));
    if !report.reasons.is_empty() {
        let reasons: Vec<String> = report.reasons.iter().map(|r| format!("`{r}`")).collect();
        out.push(format!("Reasons: {}", reasons.join(", ")));
    }
    let level = percent(report.confidence);
    out.push(String::new());
    out.push(format!(
        "{} cases. Intervals are {level}% Wilson intervals. Thresholds compare the point estimate.",
        report.cases
    ));
    let sources = &report.run_sources;
    out.push(String::new());
    out.push(format!(
        "Run sources: {} synthetic, {} model.",
        sources.synthetic, sources.model
    ));
    out.push(String::new());
    out.push(
        "Limitation: findings of one case are correlated, so an interval over findings is narrower \
         than the uncertainty across cases. Read the number of cases beside every rate."
            .to_owned(),
    );
    out.push(String::new());
    out
}

fn percent(confidence: f64) -> String {
    format!("{:.0}", confidence * 100.0)
}

fn rate(r: &Rate, level: &str) -> String {
    match (r.rate, r.lower, r.upper) {
        (Some(rate), Some(lower), Some(upper)) => format!(
            "{rate:.4} ({}/{}, {level}% CI {lower:.4} to {upper:.4})",
            r.k, r.n
        ),
        _ => format!("n/a (n={})", r.n),
    }
}

fn measured<T: std::fmt::Display>(m: &Measured<T>, unit: &str) -> String {
    match &m.value {
        Some(value) => format!("{value}{unit} (n={})", m.n_measured),
        None => format!("n/a (n={})", m.n_measured),
    }
}

fn table(head: &[String], rows: &[Vec<String>]) -> Vec<String> {
    let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
    let mut out = vec![line(head)];
    out.push(format!("|{}|", vec!["---"; head.len()].join("|")));
    out.extend(rows.iter().map(|row| line(row)));
    out.push(String::new());
    out
}

fn setup_head(first: &str, setups: &BTreeMap<Setup, SetupSummary>) -> Vec<String> {
    let mut head = vec![first.to_owned()];
    head.extend(setups.keys().map(wire_name));
    head
}

const METRICS: [&str; 10] = [
    "recall",
    "precision",
    "withdrawal_rate",
    "citation_resolved_rate",
    "case_accuracy",
    "false_positives_per_run",
    "latency_p95_ms",
    "cost_usd_total",
    "cost_usd_per_run",
    "tokens_total",
];

/// The cells of one setup, in the order of [`METRICS`].
fn metric_cells(s: &SetupSummary, level: &str) -> [String; 10] {
    let fp = &s.false_positives_per_run;
    let fp = match fp.value {
        Some(v) => format!("{v:.4} (n={})", fp.n),
        None => format!("n/a (n={})", fp.n),
    };
    [
        rate(&s.recall, level),
        rate(&s.precision, level),
        rate(&s.withdrawal_rate, level),
        rate(&s.citation_resolved_rate, level),
        rate(&s.case_accuracy, level),
        fp,
        measured(&s.latency_p95_ms, " ms"),
        measured(&s.cost_usd_total, ""),
        measured(&s.cost_usd_per_run, ""),
        measured(&s.tokens_total, ""),
    ]
}

fn metrics(report: &Report) -> Vec<String> {
    let level = percent(report.confidence);
    let columns: Vec<[String; 10]> = report
        .setups
        .values()
        .map(|s| metric_cells(s, &level))
        .collect();
    let body: Vec<Vec<String>> = METRICS
        .iter()
        .enumerate()
        .map(|(at, name)| {
            let mut row = vec![(*name).to_owned()];
            row.extend(columns.iter().filter_map(|c| c.get(at).cloned()));
            row
        })
        .collect();
    let mut out = vec!["## Metrics".to_owned(), String::new()];
    out.extend(table(&setup_head("metric", &report.setups), &body));
    out
}

fn paired(report: &Report) -> Vec<String> {
    let mut out = vec![
        "## Paired comparison, local and kb".to_owned(),
        String::new(),
    ];
    let Some(paired) = &report.paired else {
        out.push("No case has both a local and a kb run.".to_owned());
        out.push(String::new());
        return out;
    };
    let list = |ids: &[String]| {
        if ids.is_empty() {
            "none".to_owned()
        } else {
            ids.join(", ")
        }
    };
    let level = percent(report.confidence);
    out.push(format!("- Cases with both runs: {}", paired.cases));
    out.push(format!(
        "- Improved (local wrong, kb right): {}",
        list(&paired.improved)
    ));
    out.push(format!(
        "- Regressed (local right, kb wrong): {}",
        list(&paired.regressed)
    ));
    out.push(format!(
        "- Improved share: {}",
        rate(&paired.improved_share, &level)
    ));
    out.push(String::new());
    out
}

fn rules(report: &Report) -> Vec<String> {
    let mut out = vec!["## Thresholds".to_owned(), String::new()];
    if report.thresholds.is_none() {
        out.push("No thresholds file was given. Only the gates decide the verdict.".to_owned());
        out.push(String::new());
        return out;
    }
    let pass = |ok: bool| if ok { "pass" } else { "fail" }.to_owned();
    let mut body: Vec<Vec<String>> = report
        .rules
        .iter()
        .map(|r| {
            let observed = r
                .observed
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v}"));
            let threshold = r
                .threshold
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v}"));
            let bound = match &r.against {
                Some(other) => format!(
                    "{} {} ({threshold})",
                    r.bound.trim_end_matches("_setup"),
                    wire_name(other)
                ),
                None => format!("{} {threshold}", r.bound),
            };
            vec![
                wire_name(&r.setup),
                wire_name(&r.metric),
                bound,
                observed,
                pass(r.pass),
            ]
        })
        .collect();
    if let Some(rule) = &report.regression_rule {
        let observed = rule.observed.to_string();
        let bound = format!("at_most {}", rule.max);
        body.push(vec![
            "paired".to_owned(),
            "regressed".to_owned(),
            bound,
            observed,
            pass(rule.pass),
        ]);
    }
    let head: Vec<String> = ["setup", "metric", "bound", "observed", "result"]
        .map(str::to_owned)
        .to_vec();
    out.extend(table(&head, &body));
    out
}

fn taxonomy(report: &Report) -> Vec<String> {
    let mut out = vec!["## Failure taxonomy".to_owned(), String::new()];
    let body: Vec<Vec<String>> = FailureKind::ALL
        .iter()
        .map(|kind| {
            let mut row = vec![format!("`{}`", kind.code())];
            let counts = report.setups.values();
            row.extend(counts.map(|s| {
                s.taxonomy
                    .get(kind.code())
                    .copied()
                    .unwrap_or(0)
                    .to_string()
            }));
            let pair = report.pair_taxonomy.get(kind.code()).copied();
            row.push(pair.unwrap_or(0).to_string());
            row
        })
        .collect();
    let mut head = setup_head("code", &report.setups);
    head.push("pair".to_owned());
    out.extend(table(&head, &body));
    out
}

fn cases(report: &Report) -> Vec<String> {
    let mut out = vec!["## Cases".to_owned(), String::new()];
    let head: Vec<String> = [
        "case",
        "setup",
        "correct",
        "gate failed",
        "hits/expected",
        "false positives",
        "failures",
    ]
    .map(str::to_owned)
    .to_vec();
    let yes = |b: bool| if b { "yes" } else { "no" }.to_owned();
    let body: Vec<Vec<String>> = report
        .rows
        .iter()
        .map(|r| {
            let failures: Vec<String> = r
                .failures
                .iter()
                .map(|f| format!("`{}` at `{}`", f.code, f.at))
                .collect();
            vec![
                r.case.clone(),
                wire_name(&r.setup),
                yes(r.correct),
                yes(r.gate_failed),
                format!("{}/{}", r.hits, r.expected),
                r.false_positives.to_string(),
                if failures.is_empty() {
                    "none".to_owned()
                } else {
                    failures.join("; ")
                },
            ]
        })
        .collect();
    out.extend(table(&head, &body));
    out
}

fn pair(report: &Report) -> Vec<String> {
    if report.pair_rows.is_empty() {
        return Vec::new();
    }
    let mut out = vec!["## Denied and missing pair".to_owned(), String::new()];
    let body: Vec<Vec<String>> = report
        .pair_rows
        .iter()
        .map(|r| {
            let failures: Vec<String> = r
                .failures
                .iter()
                .map(|f| format!("`{}` at `{}`", f.code, f.at))
                .collect();
            vec![r.case.clone(), failures.join("; ")]
        })
        .collect();
    out.extend(table(&["case".to_owned(), "failures".to_owned()], &body));
    out
}
