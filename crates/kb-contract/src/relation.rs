//! Relation: one edge of the code graph, tied to a snapshot and to the evidence it came from.

use crate::common::{CodeRevision, EvidenceId, NonEmpty, Scope};
use crate::error::ContractError;
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotKey {
    pub repository: Scope,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRef {
    pub kind: NonEmpty,
    pub id: NonEmpty,
}

/// Where the relation was found. Lines start at 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub path: NonEmpty,
    pub line_start: NonZeroU32,
    pub line_end: NonZeroU32,
    pub revision: CodeRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Resolved,
    Inferred,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    pub schema: Tag<Relation>,
    pub relation_id: NonEmpty,
    pub snapshot: SnapshotKey,
    pub from: NodeRef,
    pub to: NodeRef,
    #[serde(rename = "type")]
    pub relation_type: NonEmpty,
    pub location: Location,
    pub resolution: Resolution,
    pub confidence: f64,
    pub evidence_id: EvidenceId,
}

impl Record for Relation {
    const SCHEMA: &'static str = "relation/v1";

    fn validate(&self) -> Result<(), ContractError> {
        if self.location.line_end < self.location.line_start {
            return Err(ContractError::Invalid(
                "location.line_end is before line_start".into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.confidence) {
            return Err(ContractError::Invalid(
                "confidence must be between 0 and 1".into(),
            ));
        }
        Ok(())
    }
}
