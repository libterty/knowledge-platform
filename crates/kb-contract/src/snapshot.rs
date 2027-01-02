//! Snapshot: one published generation of a repository's graph and index.

use crate::common::{CodeRevision, NonEmpty, Scope, Timestamp};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotState {
    Building,
    Ready,
    Fenced,
    Purged,
}

/// How far one binding had been read when the generation was made: its sync cursor then.
/// `checkpoint` is the position the connector stored, and `seq` says how many times the cursor
/// had advanced. A binding that had no cursor yet is not listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCheckpoint {
    pub binding: NonEmpty,
    pub checkpoint: NonEmpty,
    /// Added in v1 as a minor change (#6): a document written before it has none.
    #[serde(
        default,
        deserialize_with = "crate::safe_int::present_safe_nonzero_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub seq: Option<NonZeroU64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: Tag<Snapshot>,
    pub repository: Scope,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub generation: u64,
    pub git_sha: CodeRevision,
    pub state: SnapshotState,
    pub sources: Vec<SourceCheckpoint>,
    pub index_version: NonEmpty,
    pub created_at: Timestamp,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub published_at: Option<Timestamp>,
}

impl Record for Snapshot {
    const SCHEMA: &'static str = "snapshot/v1";
}
