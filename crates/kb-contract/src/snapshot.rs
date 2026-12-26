//! Snapshot: one published generation of a repository's graph and index.

use crate::common::{CodeRevision, Scope, Timestamp};
use crate::error::ContractError;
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
    pub binding: String,
    pub checkpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: Tag<Snapshot>,
    pub repository: Scope,
    pub generation: u64,
    pub git_sha: String,
    pub state: SnapshotState,
    pub sources: Vec<SourceCheckpoint>,
    pub index_version: String,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<Timestamp>,
}

impl Record for Snapshot {
    const SCHEMA: &'static str = "snapshot/v1";

    fn validate(&self) -> Result<(), ContractError> {
        CodeRevision::parse(&self.git_sha).map(|_| ())
    }
}
