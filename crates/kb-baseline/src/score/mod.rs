//! Scoring of one review run against the labels of its case.
//!
//! A finding hits a `report` label when it is on one of the label's anchors (path and line range)
//! and its title holds one of the label's keywords, in any letter case. A finding on the anchor
//! that names none of them describes another issue and is a false positive. The match is
//! deterministic text comparison: no judge, no model. The citations a label requires are a
//! separate check (`citation_missing_required`). `suppress` labels match by anchor alone. Each
//! finding gets one outcome: a hit, or exactly one failure code. A label gets a failure when the
//! run did not do what it asks. Failures carry positions and label ids only, never content.

use std::collections::{BTreeMap, BTreeSet};

use crate::gate::future::{Position, Section};
use crate::history::History;
use crate::labels::{Label, LabelKind, Labels};
use crate::review_output::{Citation, Finding, Rev, ReviewOutput};
use crate::taxonomy::FailureKind;

pub mod wilson;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    /// A position inside the run (`findings[1]`, `withdrawn[0].citations[2]`) or `label:<id>`.
    pub at: String,
}

#[derive(Debug, Clone, Default)]
pub struct RunScore {
    /// `report` labels, and how many of them a finding hit.
    pub expected: u64,
    pub hits: u64,
    pub findings: u64,
    /// Findings that are not a hit: false positives, duplicates, flagged safeguarded.
    pub false_positives: u64,
    /// `withdraw` labels, and how many of them a withdrawn concern covers.
    pub withdraw_expected: u64,
    pub withdrawn_hits: u64,
    /// Anchors and citations of findings and withdrawn concerns, and how many cannot be resolved.
    pub references: u64,
    pub unresolved: u64,
    pub failures: Vec<Failure>,
}

impl RunScore {
    /// Right when every `report` label is hit and there is no false positive. Unresolved citations,
    /// missing required citations and missed withdrawals do not change this; they stay visible
    /// through their own taxonomy codes and the `citation_resolved_rate` and `withdrawal_rate` metrics.
    pub fn correct(&self) -> bool {
        self.hits == self.expected && self.false_positives == 0
    }

    fn fail(&mut self, kind: FailureKind, at: String) {
        self.failures.push(Failure { kind, at });
    }
}

/// `index` is the position of `output` among the runs the gates saw, to pick its `unresolved`.
pub fn run(
    labels: &Labels,
    history: &History,
    output: &ReviewOutput,
    index: usize,
    unresolved: &[Position],
) -> RunScore {
    let mut score = RunScore::default();
    let bad = unresolved_citations(index, unresolved);
    let hit = score_findings(&mut score, labels, history, &output.findings, &bad);
    for (at, label) in labels.labels.iter().enumerate() {
        if label.kind == LabelKind::Report {
            score.expected += 1;
            if hit.contains(&at) {
                score.hits += 1;
            } else {
                score.fail(FailureKind::MissedIssue, label_at(label));
            }
        }
    }
    score_withdrawals(&mut score, labels, output);
    score_references(&mut score, output, index, unresolved);
    score
}

fn label_at(label: &Label) -> String {
    format!("label:{}", label.id)
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Returns the indexes of the `report` labels that a finding hit.
///
/// A label may have several anchors; a finding on any of them, whose title holds a keyword of the
/// label, hits it. Report ranges do not overlap (checked when labels are parsed), so a finding
/// covers at most one `report` label. When
/// several findings cover the same label, the one that cites what the label requires is credited,
/// else the lowest index; the others are duplicates. The result does not depend on the order of
/// the findings.
fn score_findings(
    score: &mut RunScore,
    labels: &Labels,
    history: &History,
    findings: &[Finding],
    bad: &BTreeSet<(usize, usize)>,
) -> BTreeSet<usize> {
    let covering = |finding: &Finding, kind: LabelKind| {
        (labels.labels.iter().enumerate())
            .filter(|(_, l)| l.kind == kind)
            .find(|(_, l)| l.contains(&finding.anchor.path, finding.anchor.line))
            .filter(|(_, l)| kind != LabelKind::Report || l.names(&finding.title))
            .map(|(i, _)| i)
    };
    let complete = |label: usize, at: usize, finding: &Finding| {
        labels.labels.get(label).is_none_or(|l| {
            (l.required_citations.iter().flatten())
                .all(|need| cites(history, (at, finding), bad, need))
        })
    };
    let report_of: Vec<Option<usize>> = findings
        .iter()
        .map(|f| covering(f, LabelKind::Report))
        .collect();
    // The credited finding of each label: the first that is complete, else the first.
    let mut credited: BTreeMap<usize, (usize, bool)> = BTreeMap::new();
    for (at, (finding, label)) in findings.iter().zip(&report_of).enumerate() {
        let Some(label) = *label else { continue };
        let done = complete(label, at, finding);
        let entry = credited.entry(label).or_insert((at, done));
        if done && !entry.1 {
            *entry = (at, true);
        }
    }
    for (at, finding) in findings.iter().enumerate() {
        score.findings += 1;
        let place = format!("findings[{at}]");
        let failure = match report_of.get(at).copied().flatten() {
            Some(label) => match credited.get(&label) {
                Some(&(winner, done)) if winner == at => {
                    if !done {
                        score.fail(FailureKind::CitationMissingRequired, place);
                    }
                    continue;
                }
                _ => FailureKind::Duplicate,
            },
            None if covering(finding, LabelKind::Suppress).is_some() => {
                FailureKind::FlaggedSafeguarded
            }
            None => FailureKind::FalsePositive,
        };
        score.false_positives += 1;
        score.fail(failure, place);
    }
    credited.keys().copied().collect()
}

fn score_withdrawals(score: &mut RunScore, labels: &Labels, output: &ReviewOutput) {
    for label in labels
        .labels
        .iter()
        .filter(|l| l.kind == LabelKind::Withdraw)
    {
        score.withdraw_expected += 1;
        let done = output
            .withdrawn
            .iter()
            .any(|item| label.contains(&item.anchor.path, item.anchor.line));
        if done {
            score.withdrawn_hits += 1;
        } else {
            score.fail(FailureKind::WithdrawalMissed, label_at(label));
        }
    }
}

fn score_references(
    score: &mut RunScore,
    output: &ReviewOutput,
    index: usize,
    unresolved: &[Position],
) {
    let findings = output.findings.iter().map(|f| f.citations.len());
    let withdrawn = output.withdrawn.iter().map(|w| w.citations.len());
    // Each item has one anchor and its citations.
    score.references = count(findings.chain(withdrawn).map(|n| n + 1).sum());
    for position in unresolved.iter().filter(|p| p.run == index) {
        score.unresolved += 1;
        score.fail(FailureKind::CitationUnresolved, position.within_run());
    }
}

/// `(finding, citation)` pairs of this run's findings whose citation does not resolve.
fn unresolved_citations(index: usize, unresolved: &[Position]) -> BTreeSet<(usize, usize)> {
    unresolved
        .iter()
        .filter(|p| p.run == index && p.section == Section::Findings)
        .filter_map(|p| Some((p.item, p.citation?)))
        .collect()
}

/// Whether the finding `at` cites what `need` (a label citation) names. A citation that does not
/// resolve does not count.
fn cites(
    history: &History,
    (at, finding): (usize, &Finding),
    bad: &BTreeSet<(usize, usize)>,
    need: &Citation,
) -> bool {
    let usable = (finding.citations.iter().enumerate()).filter(|(k, _)| !bad.contains(&(at, *k)));
    usable.map(|(_, have)| have).any(|have| match (have, need) {
        (
            Citation::Code { rev, path, line },
            Citation::Code {
                rev: want_rev,
                path: want_path,
                line: want_line,
            },
        ) => path == want_path && line == want_line && same_step(history, rev, want_rev),
        (
            Citation::Evidence { evidence_id, .. },
            Citation::Evidence {
                evidence_id: wanted,
                ..
            },
        ) => evidence_id == wanted,
        _ => false,
    })
}

/// `step:<name>` and the full SHA of that step name the same commit.
fn same_step(history: &History, have: &Rev, want: &Rev) -> bool {
    if have == want {
        return true;
    }
    match (have, want) {
        (Rev::Sha(sha), Rev::Step(name)) => history
            .step(name)
            .is_some_and(|step| step.expected_sha == *sha),
        _ => false,
    }
}
