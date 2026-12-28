//! `kb-baseline.thresholds/v1`: the numbers a report is judged against, fixed before an evaluation.
//!
//! A rule compares the point estimate of a metric with one bound. A value that was not measured
//! (`None`, for example a rate over zero cases) never passes. "Fixed before evaluation" rests on the
//! file being committed to git; the report embeds the file's content, not a hash of it.

use serde::{Deserialize, Serialize};

use crate::format;
use crate::review_output::Setup;
use crate::score::wilson::z_for;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    pub schema: String,
    /// 0.90, 0.95 or 0.99: the level of the Wilson intervals in the report.
    pub confidence: f64,
    pub rules: Vec<Rule>,
    /// The rollback trigger: the most cases where `kb` may be right where `local` was wrong the other
    /// way round (`regressed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regressed: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub setup: Setup,
    pub metric: Metric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_least: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_most: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// Expected findings that were reported.
    Recall,
    /// Findings that hit an expected finding.
    Precision,
    /// Concerns that should be withdrawn and were.
    WithdrawalRate,
    /// References (anchors and citations) that resolve.
    CitationResolvedRate,
    /// Cases where the run is right.
    CaseAccuracy,
    FalsePositivesPerRun,
    LatencyP95Ms,
    CostUsdTotal,
    /// The mean cost of a run.
    CostUsdPerRun,
    TokensTotal,
}

impl Metric {
    /// A rate lies in 0..=1, so a bound above 1 is a mistake.
    pub const fn is_rate(self) -> bool {
        matches!(
            self,
            Self::Recall
                | Self::Precision
                | Self::WithdrawalRate
                | Self::CitationResolvedRate
                | Self::CaseAccuracy
        )
    }
}

impl Thresholds {
    pub fn parse(text: &str) -> Result<Self, String> {
        let thresholds: Self = format::parse("thresholds", text)?;
        if z_for(thresholds.confidence).is_none() {
            return Err("`confidence` must be 0.90, 0.95 or 0.99".to_owned());
        }
        for (index, rule) in thresholds.rules.iter().enumerate() {
            // Only the position is reported, not the value that was refused.
            rule.validate()
                .map_err(|reason| format!("rules[{index}]: {reason}"))?;
        }
        Ok(thresholds)
    }

    /// The z value of `confidence`, checked when the file was parsed.
    pub fn z(&self) -> f64 {
        z_for(self.confidence).unwrap_or(1.96)
    }
}

impl Rule {
    fn validate(&self) -> Result<(), String> {
        let bound = match (self.at_least, self.at_most) {
            (Some(bound), None) | (None, Some(bound)) => bound,
            _ => return Err("exactly one of `at_least` and `at_most` is required".to_owned()),
        };
        if !bound.is_finite() || bound < 0.0 {
            return Err("the bound must be a number of at least 0".to_owned());
        }
        if self.metric.is_rate() && bound > 1.0 {
            return Err("the bound of a rate must not exceed 1".to_owned());
        }
        Ok(())
    }

    /// Whether `observed` meets the bound. Equal passes. Not measured fails.
    pub fn holds(&self, observed: Option<f64>) -> bool {
        let Some(value) = observed else {
            return false;
        };
        match (self.at_least, self.at_most) {
            (Some(bound), _) => value >= bound,
            (None, Some(bound)) => value <= bound,
            (None, None) => false,
        }
    }
}
