//! `kb-baseline.labels/v1`: what a maintainer says a review of one case should and should not hold.
//!
//! Labels carry ids, anchors and citations only. There is no free text, so a label cannot carry
//! content into a report. Matching is by anchor (path and line range), never by title text.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::case::LoadedCase;
use crate::error::Error;
use crate::format::{self, is_name};
use crate::relpath::RelPath;
use crate::review_output::{Citation, Rev};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Labels {
    pub schema: String,
    pub case: String,
    pub labels: Vec<Label>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    pub id: String,
    pub kind: LabelKind,
    pub anchor: LabelAnchor,
    /// Citations a finding that hits this label must carry. Only `report` labels have them.
    /// Absent or a non-empty list: an empty list is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_citations: Option<Vec<Citation>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelKind {
    /// An issue the review should report.
    Report,
    /// Code that looks suspicious but is safe: reporting it is a mistake.
    Suppress,
    /// A concern that the review should raise and then withdraw with the evidence.
    Withdraw,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LabelAnchor {
    pub path: RelPath,
    pub line_start: u32,
    pub line_end: u32,
}

impl LabelAnchor {
    pub fn contains(&self, path: &RelPath, line: u32) -> bool {
        self.path == *path && (self.line_start..=self.line_end).contains(&line)
    }
}

impl Labels {
    pub fn parse(text: &str) -> Result<Self, String> {
        let labels: Self = format::parse("labels", text)?;
        if !is_name(&labels.case) {
            return Err("`case` must be lowercase letters, digits and `-`".to_owned());
        }
        let mut seen = BTreeSet::new();
        for (index, label) in labels.labels.iter().enumerate() {
            // Only the position is reported: an id is maintainer text and a file may be wrong anywhere.
            label
                .validate(&mut seen)
                .map_err(|reason| format!("labels[{index}]: {reason}"))?;
        }
        labels.check_overlap()?;
        Ok(labels)
    }

    /// Two `report` ranges, or two `withdraw` ranges, in one file must not overlap. Otherwise which
    /// label a finding hits (or which one a withdrawn concern satisfies) would depend on order, or
    /// one withdrawal would satisfy several labels. `suppress` ranges may overlap anything: a finding
    /// goes to a `report` label first, and `withdraw` labels are matched on withdrawn items only.
    fn check_overlap(&self) -> Result<(), String> {
        for (kind, name) in [
            (LabelKind::Report, "report"),
            (LabelKind::Withdraw, "withdraw"),
        ] {
            let mut seen: Vec<&LabelAnchor> = Vec::new();
            for (index, label) in self.labels.iter().enumerate() {
                if label.kind != kind {
                    continue;
                }
                let a = &label.anchor;
                let clash = seen.iter().any(|b| {
                    b.path == a.path && a.line_start <= b.line_end && b.line_start <= a.line_end
                });
                if clash {
                    return Err(format!(
                        "labels[{index}]: the range overlaps an earlier `{name}` label in the same file"
                    ));
                }
                seen.push(a);
            }
        }
        Ok(())
    }

    /// Reads `labels.json` of the case directory and cross-checks it against the case.
    pub fn load(case: &LoadedCase) -> Result<Self, Error> {
        let path = case.dir.join("labels.json");
        let text = std::fs::read_to_string(&path).map_err(|err| Error::new(path.display(), err))?;
        let labels = Self::parse(&text).map_err(|reason| Error::new(path.display(), reason))?;
        labels
            .cross_check(case)
            .map_err(|reason| Error::new(path.display(), reason))?;
        Ok(labels)
    }

    fn cross_check(&self, case: &LoadedCase) -> Result<(), String> {
        if self.case != case.case.id {
            return Err("`case` is not the id in case.json".to_owned());
        }
        for (index, label) in self.labels.iter().enumerate() {
            for (at, citation) in label.required_citations.iter().flatten().enumerate() {
                let known = match citation {
                    Citation::Code {
                        rev: Rev::Step(name),
                        ..
                    } => case.history.step(name).is_some(),
                    Citation::Code { .. } => false,
                    Citation::Evidence { evidence_id, .. } => {
                        (case.external.evidence.iter()).any(|item| item.evidence_id == *evidence_id)
                    }
                };
                if !known {
                    return Err(format!(
                        "labels[{index}].required_citations[{at}]: names a step or record the case does not have"
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Label {
    fn validate(&self, seen: &mut BTreeSet<String>) -> Result<(), String> {
        if !is_name(&self.id) {
            return Err("`id` must be lowercase letters, digits and `-`".to_owned());
        }
        if !seen.insert(self.id.clone()) {
            return Err("`id` repeats an earlier label".to_owned());
        }
        let (start, end) = (self.anchor.line_start, self.anchor.line_end);
        if start == 0 || end < start {
            return Err(
                "`anchor` lines start at 1 and `line_end` is not before `line_start`".to_owned(),
            );
        }
        if self.required_citations.is_some() && self.kind != LabelKind::Report {
            return Err("only `report` labels have `required_citations`".to_owned());
        }
        if self.required_citations.as_ref().is_some_and(Vec::is_empty) {
            return Err("`required_citations` must not be empty; leave it out instead".to_owned());
        }
        for (at, citation) in self.required_citations.iter().flatten().enumerate() {
            citation_shape(citation)
                .map_err(|reason| format!("required_citations[{at}]: {reason}"))?;
        }
        Ok(())
    }
}

fn citation_shape(citation: &Citation) -> Result<(), String> {
    match citation {
        Citation::Code {
            rev: Rev::Sha(_), ..
        } => Err("`rev` must be `step:<name>`".to_owned()),
        Citation::Code { line: 0, .. } => Err("`line` starts at 1".to_owned()),
        Citation::Code { .. } => Ok(()),
        Citation::Evidence {
            locator: Some(_), ..
        } => Err("a label names a record by `evidence_id` only".to_owned()),
        Citation::Evidence { evidence_id, .. } if evidence_id.is_empty() => {
            Err("`evidence_id` must not be empty".to_owned())
        }
        Citation::Evidence { .. } => Ok(()),
    }
}
