//! `kb-baseline.labels/v1`: what a maintainer says a review of one case should and should not hold.
//!
//! Labels carry ids, anchors, citations and keywords only. The keywords are short terms a maintainer
//! writes about a synthetic case, and they are never printed in a report. A finding hits a `report`
//! label when it is on one of its anchors (path and line range) and its title holds one of the
//! label's keywords, in any letter case. A finding on an anchor that names none of them is not a hit.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::case::LoadedCase;
use crate::error::Error;
use crate::format::{self, is_name};
use crate::gitbuild;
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
    /// Where a finding hits this label. A label needs `anchor`, `anchors`, or both.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub anchor: Option<LabelAnchor>,
    /// Alternatives to `anchor`: a finding on any of them hits the label, and the label is still
    /// matched once. Absent or a non-empty list: an empty list is refused.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub anchors: Option<Vec<LabelAnchor>>,
    /// Terms that say which issue the label is about. A finding hits the label only when its title
    /// holds at least one of them, compared without regard to letter case. Required for `report`
    /// labels (a non-empty list of non-blank, printable ASCII strings, so case folding is
    /// unambiguous) and refused on the other kinds, which match
    /// by anchor alone: a `suppress` label marks code, and a `withdraw` label marks a concern the
    /// reviewer raised itself.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub keywords: Option<Vec<String>>,
    /// Citations a finding that hits this label must carry. Only `report` labels have them.
    /// Absent or a non-empty list: an empty list is refused.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub required_citations: Option<Vec<Citation>>,
}

/// An optional field that may be left out but, when present, must not be `null`.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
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

impl Label {
    /// `anchor` and every alternative in `anchors`.
    pub fn all_anchors(&self) -> impl Iterator<Item = &LabelAnchor> {
        self.anchor.iter().chain(self.anchors.iter().flatten())
    }

    /// Whether a finding or withdrawn concern at `path:line` is on any anchor of this label.
    pub fn contains(&self, path: &RelPath, line: u32) -> bool {
        self.all_anchors().any(|a| a.contains(path, line))
    }
}

impl Label {
    /// Whether `text` holds a keyword of this label, ignoring letter case. A label without
    /// keywords names nothing.
    pub fn names(&self, text: &str) -> bool {
        // Keywords are ASCII, so only ASCII letters are folded, the same way on both sides: a
        // Unicode lowercase mapping can depend on context and would treat the two differently.
        let text = text.to_ascii_lowercase();
        (self.keywords.iter().flatten()).any(|word| text.contains(&word.to_ascii_lowercase()))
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

    /// Two `report` ranges, or two `withdraw` ranges, in one file must not overlap. Every alternative
    /// counts as a range, also against the other anchors of its own label. Otherwise which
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
                for a in label.all_anchors() {
                    let clash = seen.iter().any(|b| {
                        b.path == a.path && a.line_start <= b.line_end && b.line_start <= a.line_end
                    });
                    if clash {
                        return Err(format!(
                            "labels[{index}]: the range overlaps an earlier `{name}` range in the same file"
                        ));
                    }
                    seen.push(a);
                }
            }
        }
        Ok(())
    }

    /// Reads `labels.json` of the case directory and cross-checks it against the case.
    pub fn load(case: &LoadedCase) -> Result<Self, Error> {
        let path = case.dir.join("labels.json");
        let text = std::fs::read_to_string(&path).map_err(|err| Error::new(path.display(), err))?;
        let labels = Self::parse(&text).map_err(|reason| Error::new(path.display(), reason))?;
        let lines = gitbuild::max_line_counts(case)?;
        labels
            .cross_check(case, &lines)
            .map_err(|reason| Error::new(path.display(), reason))?;
        Ok(labels)
    }

    /// `lines` holds, for every path of `base` or `head`, the most lines it has in either. An anchor
    /// must name such a path and end within it in one of them: a label on a line that `head`
    /// deleted refers to `base`, and a line that only a later step adds is refused.
    fn cross_check(&self, case: &LoadedCase, lines: &HashMap<String, usize>) -> Result<(), String> {
        if self.case != case.case.id {
            return Err("`case` is not the id in case.json".to_owned());
        }
        for (index, label) in self.labels.iter().enumerate() {
            let alternatives = label.anchors.iter().flatten().enumerate();
            let named = label
                .anchor
                .iter()
                .map(|a| (format!("labels[{index}].anchor"), a))
                .chain(alternatives.map(|(at, a)| (format!("labels[{index}].anchors[{at}]"), a)));
            for (field, anchor) in named {
                let fits = lines.get(anchor.path.as_str()).is_some_and(|&count| {
                    usize::try_from(anchor.line_end).is_ok_and(|end| end <= count)
                });
                if !fits {
                    return Err(format!(
                        "{field}: names a file that neither base nor head has, or ends past its last line in both"
                    ));
                }
            }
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
        if self.anchor.is_none() && self.anchors.is_none() {
            return Err("a label needs `anchor` or `anchors`".to_owned());
        }
        if self.anchors.as_ref().is_some_and(Vec::is_empty) {
            return Err("`anchors` must not be empty; leave it out instead".to_owned());
        }
        for anchor in self.all_anchors() {
            if anchor.line_start == 0 || anchor.line_end < anchor.line_start {
                return Err(
                    "anchor lines start at 1 and `line_end` is not before `line_start`".to_owned(),
                );
            }
        }
        match (&self.keywords, self.kind) {
            (None, LabelKind::Report) => {
                return Err("a `report` label needs `keywords`".to_owned());
            }
            (Some(_), kind) if kind != LabelKind::Report => {
                return Err("only `report` labels have `keywords`".to_owned());
            }
            (Some(words), _) if words.is_empty() => {
                return Err("`keywords` must not be empty".to_owned());
            }
            (Some(words), _) if words.iter().any(|w| w.trim().is_empty()) => {
                return Err("a keyword must not be blank".to_owned());
            }
            (Some(words), _)
                if (words.iter()).any(|w| w.chars().any(|c| !(' '..='~').contains(&c))) =>
            {
                return Err("a keyword must be printable ASCII".to_owned());
            }
            _ => {}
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
