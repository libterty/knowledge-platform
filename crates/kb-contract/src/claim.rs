//! Claim: a statement about the system that points back to the evidence supporting it.

use crate::common::{Derivation, EvidenceId, Scope, Timestamp};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    ObservedBehavior,
    ApprovedIntent,
    Hypothesis,
}

/// Review state of a claim. A state this crate does not know is `Unknown` and is not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimState {
    Proposed,
    Verified,
    Approved,
    Deprecated,
    #[serde(other)]
    Unknown,
}

impl ClaimState {
    /// Whether the claim may be relied on: only `Verified` and `Approved`.
    #[must_use]
    pub const fn applies(self) -> bool {
        matches!(self, Self::Verified | Self::Approved)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub schema: Tag<Claim>,
    pub claim_id: String,
    pub version: NonZeroU32,
    pub scope: Scope,
    pub kind: ClaimKind,
    pub state: ClaimState,
    pub statement: String,
    pub supporting_evidence: Vec<EvidenceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    pub valid_from: Timestamp,
    pub recorded_at: Timestamp,
    pub derivation: Derivation,
}

impl Record for Claim {
    const SCHEMA: &'static str = "claim/v1";
}
