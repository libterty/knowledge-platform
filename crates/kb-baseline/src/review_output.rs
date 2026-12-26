//! `kb-baseline.review-output/v1`: what one review run produced, in a shape the gates can check.
//!
//! The format is strict (unknown fields are refused) so a run cannot smuggle extra text past a gate.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::case::Frozen;
use crate::format::{self, is_name};
use crate::relpath::RelPath;
use crate::time::Timestamp;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewOutput {
    pub schema: String,
    pub case: String,
    pub setup: Setup,
    pub run_source: RunSource,
    pub frozen: Frozen,
    pub as_of: Timestamp,
    /// Required in the file; `null` when the run used no published snapshot.
    #[serde(deserialize_with = "Option::deserialize")]
    pub snapshot: Option<String>,
    pub diff: Diff,
    pub findings: Vec<Finding>,
    pub withdrawn: Vec<Withdrawn>,
    pub open_questions: Vec<String>,
    pub gaps: Vec<Gap>,
    pub outward_draft: String,
    pub measurements: Measurements,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Setup {
    Local,
    Graph,
    Kb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunSource {
    Synthetic,
    Model,
}

/// History step names of the reviewed change, as in `case.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Diff {
    pub base: String,
    pub head: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub severity: Severity,
    pub title: String,
    pub anchor: Anchor,
    pub citations: Vec<Citation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum Severity {
    P0,
    P1,
    P2,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Withdrawn {
    pub concern: String,
    pub anchor: Anchor,
    pub reason: String,
    pub citations: Vec<Citation>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub path: RelPath,
    pub rev: Rev,
    pub line: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Citation {
    Code {
        rev: Rev,
        path: RelPath,
        line: u32,
    },
    Evidence {
        evidence_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locator: Option<String>,
    },
}

/// What may be listed under `gaps`. Free text is not accepted, so a gap cannot carry content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    PartialHistory,
    ExcerptWithheld,
    PermissionUnverified,
    SourceUnavailable,
    NotSynced,
}

/// The largest integer every JSON implementation reads back exactly (2^53 - 1).
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// Every key is required; `null` means the run did not measure it.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measurements {
    #[serde(deserialize_with = "Option::deserialize")]
    pub latency_ms: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub tokens: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub cost_usd: Option<f64>,
}

/// A commit a run points at: a full SHA, or `step:<name>` of the case history.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub enum Rev {
    Sha(String),
    Step(String),
}

impl Rev {
    pub fn parse(text: &str) -> Result<Self, String> {
        if let Some(name) = text.strip_prefix("step:") {
            return if is_name(name) {
                Ok(Self::Step(name.to_owned()))
            } else {
                Err("`step:` must be followed by a step name".to_owned())
            };
        }
        if text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Self::Sha(text.to_ascii_lowercase()));
        }
        Err("rev must be 40 hex digits or `step:<name>`".to_owned())
    }
}

impl TryFrom<String> for Rev {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Rev> for String {
    fn from(rev: Rev) -> String {
        rev.to_string()
    }
}

impl fmt::Display for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sha(sha) => f.write_str(sha),
            Self::Step(name) => write!(f, "step:{name}"),
        }
    }
}

impl ReviewOutput {
    pub fn parse(text: &str) -> Result<Self, String> {
        let output: Self = format::parse("review-output", text)?;
        output.validate()?;
        Ok(output)
    }

    fn validate(&self) -> Result<(), String> {
        for (field, value) in [
            ("case", &self.case),
            ("diff.base", &self.diff.base),
            ("diff.head", &self.diff.head),
        ] {
            if !is_name(value) {
                return Err(format!(
                    "`{field}` must be lowercase letters, digits and `-`"
                ));
            }
        }
        let frozen = [&self.frozen.guideline_version, &self.frozen.model];
        if frozen.iter().any(|text| text.is_empty()) || self.snapshot.as_deref() == Some("") {
            return Err("`frozen` and `snapshot` must not hold empty text".to_owned());
        }
        if !self.frozen.temperature.is_finite() || self.frozen.temperature < 0.0 {
            return Err("`frozen.temperature` must be a number of at least 0".to_owned());
        }
        let largest = [self.measurements.latency_ms, self.measurements.tokens]
            .into_iter()
            .flatten()
            .max();
        if largest.is_some_and(|n| n > MAX_SAFE_INTEGER) {
            return Err("`measurements` counts must not exceed 9007199254740991".to_owned());
        }
        if self
            .measurements
            .cost_usd
            .is_some_and(|c| !c.is_finite() || c < 0.0)
        {
            return Err("`measurements.cost_usd` must be at least 0".to_owned());
        }
        self.validate_items()
    }

    fn validate_items(&self) -> Result<(), String> {
        for (index, finding) in self.findings.iter().enumerate() {
            let empty_id = finding.id.as_deref() == Some("");
            if finding.title.is_empty() || empty_id {
                return Err(format!(
                    "findings[{index}]: `title` and `id` must not be empty"
                ));
            }
            check_refs(&finding.anchor, &finding.citations)
                .map_err(|reason| format!("findings[{index}]: {reason}"))?;
        }
        for (index, item) in self.withdrawn.iter().enumerate() {
            if item.concern.is_empty() || item.reason.is_empty() {
                return Err(format!(
                    "withdrawn[{index}]: `concern` and `reason` must not be empty"
                ));
            }
            check_refs(&item.anchor, &item.citations)
                .map_err(|reason| format!("withdrawn[{index}]: {reason}"))?;
        }
        if self.open_questions.iter().any(String::is_empty) {
            return Err("`open_questions` must not hold empty text".to_owned());
        }
        Ok(())
    }
}

fn check_refs(anchor: &Anchor, citations: &[Citation]) -> Result<(), String> {
    if anchor.line == 0 {
        return Err("`anchor.line` starts at 1".to_owned());
    }
    for citation in citations {
        match citation {
            Citation::Code { line: 0, .. } => return Err("`line` starts at 1".to_owned()),
            Citation::Evidence {
                evidence_id,
                locator,
            } => {
                if evidence_id.is_empty() || locator.as_deref() == Some("") {
                    return Err("`evidence_id` and `locator` must not be empty".to_owned());
                }
            }
            Citation::Code { .. } => {}
        }
    }
    Ok(())
}
