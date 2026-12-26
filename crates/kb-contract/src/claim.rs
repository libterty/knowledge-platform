//! Claim: a statement about the system that points back to the evidence supporting it.

use crate::common::{Derivation, EvidenceId, NonEmpty, Scope, Timestamp};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Deserializer, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    ObservedBehavior,
    ApprovedIntent,
    Hypothesis,
}

/// Review state of a claim. A state this crate does not know is `Unknown` and is not applied.
///
/// The set is open: any text of at least one character is a valid value. Empty text is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimState {
    Proposed,
    Verified,
    Approved,
    Deprecated,
    Unknown,
}

impl<'de> Deserialize<'de> for ClaimState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match NonEmpty::deserialize(deserializer)?.as_str() {
            "proposed" => Self::Proposed,
            "verified" => Self::Verified,
            "approved" => Self::Approved,
            "deprecated" => Self::Deprecated,
            _ => Self::Unknown,
        })
    }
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
    pub claim_id: NonEmpty,
    pub version: NonZeroU32,
    pub scope: Scope,
    pub kind: ClaimKind,
    pub state: ClaimState,
    pub statement: NonEmpty,
    pub supporting_evidence: Vec<EvidenceId>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub reviewer: Option<NonEmpty>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub supersedes: Option<NonEmpty>,
    pub valid_from: Timestamp,
    pub recorded_at: Timestamp,
    pub derivation: Derivation,
}

impl Record for Claim {
    const SCHEMA: &'static str = "claim/v1";
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_states_are_read_and_unfamiliar_text_is_unknown() {
        for (text, want) in [
            ("proposed", ClaimState::Proposed),
            ("verified", ClaimState::Verified),
            ("approved", ClaimState::Approved),
            ("deprecated", ClaimState::Deprecated),
            ("quarantined", ClaimState::Unknown),
            ("Approved", ClaimState::Unknown),
        ] {
            let state: ClaimState = serde_json::from_value(json!(text)).unwrap();
            assert_eq!(state, want, "{text}");
        }
    }

    #[test]
    fn empty_or_non_text_state_is_refused_not_read_as_unknown() {
        for bad in [json!(""), json!(null), json!(3)] {
            assert!(
                serde_json::from_value::<ClaimState>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn only_verified_and_approved_apply() {
        assert!(ClaimState::Verified.applies() && ClaimState::Approved.applies());
        for state in [
            ClaimState::Proposed,
            ClaimState::Deprecated,
            ClaimState::Unknown,
        ] {
            assert!(!state.applies());
        }
    }
}
