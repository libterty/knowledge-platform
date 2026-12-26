//! Snapshot: one published generation of a repository's graph and index.

use crate::common::{CodeRevision, NonEmpty, Scope, Timestamp};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotState {
    Building,
    Ready,
    Fenced,
    Purged,
}

/// How far one binding has been read into this snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCheckpoint {
    pub binding: NonEmpty,
    pub checkpoint: NonEmpty,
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
