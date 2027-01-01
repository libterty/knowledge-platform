//! Relation: one edge of the code graph, tied to a snapshot and to the evidence it came from.

use crate::common::{CodeRevision, EvidenceId, NonEmpty, Object, RelationMethod, Scope};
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
    /// How the edge was detected. Not part of the relation's identity.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub method: Option<RelationMethod>,
}

/// The rules of one edge that do not depend on where it is stored.
fn check_edge(location: &Location, confidence: f64) -> Result<(), ContractError> {
    if location.line_end < location.line_start {
        return Err(ContractError::Invalid(
            "location.line_end is before line_start".into(),
        ));
    }
    check_confidence(confidence)
}

fn check_confidence(confidence: f64) -> Result<(), ContractError> {
    if (0.0..=1.0).contains(&confidence) {
        Ok(())
    } else {
        Err(ContractError::Invalid(
            "confidence must be between 0 and 1".into(),
        ))
    }
}

impl Record for Relation {
    const SCHEMA: &'static str = "relation/v1";

    fn validate(&self) -> Result<(), ContractError> {
        check_edge(&self.location, self.confidence)
    }
}

/// An edge a connector found in the item it sends (`IngestItem.relations`). The service adds
/// `relation_id`, `snapshot` and `evidence_id`: the evidence is the item itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationClaim {
    pub from: NodeRef,
    pub to: NodeRef,
    #[serde(rename = "type")]
    pub relation_type: NonEmpty,
    /// Where the edge was found. Required when the claim is sent with a code object
    /// ([`Object::is_code`]: `commit`, `file`, `symbol`), optional for any other object.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub location: Option<Location>,
    pub resolution: Resolution,
    pub confidence: f64,
    /// How the edge was detected. Not part of the relation's identity.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub method: Option<RelationMethod>,
}

impl RelationClaim {
    /// The rules of a [`Relation`], and: a code object's claim has a location, and its
    /// `location.revision` is the revision of the object the claim is sent with.
    ///
    /// # Errors
    /// Returns [`ContractError::Invalid`] when a rule is broken.
    pub fn validate(&self, object: &Object) -> Result<(), ContractError> {
        let invalid = |why: &str| Err(ContractError::Invalid(why.into()));
        match &self.location {
            Some(location) => {
                check_edge(location, self.confidence)?;
                if object.is_code() && location.revision.as_str() != object.revision.as_str() {
                    return invalid(
                        "location.revision of a claim must be the revision of its code object",
                    );
                }
            }
            None if object.is_code() => {
                return invalid("a claim of a code object needs a location");
            }
            None => check_confidence(self.confidence)?,
        }
        Ok(())
    }
}
