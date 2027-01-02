//! Requests and responses of the four operations (ingest, query, revoke, rebuild) and the error.

use crate::common::{
    CodeRevision, ContentDigest, CursorPosition, Derivation, EvidenceId, Locator, NonEmpty, Object,
    ObjectRef, Retention, Sensitivity, Source, Timestamp,
};
use crate::error::ContractError;
use crate::evidence::{Evidence, check_evidence_parts};
use crate::relation::RelationClaim;
use crate::schema_tag::{Record, Tag};
use crate::snapshot::{SnapshotState, SourceCheckpoint};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// The most bytes of `content` one item may carry (512 KiB). A text longer than this can not be
/// indexed for search, so it is refused at the door.
pub const MAX_CONTENT_BYTES: usize = 512 * 1024;

/// Most items one ingest request may carry.
pub const MAX_INGEST_ITEMS: usize = 100;

/// Most relation claims one ingest item may carry.
pub const MAX_RELATIONS_PER_ITEM: usize = 1000;

fn invalid(reason: &str) -> ContractError {
    ContractError::Invalid(reason.to_owned())
}

// ---- ingest ----

/// The part of an evidence record a client supplies, plus the content itself.
/// The scope, `evidence_id`, `recorded_at` and `policy_epoch` are set by the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestItem {
    pub binding: NonEmpty,
    pub source: Source,
    pub object: Object,
    pub locator: Locator,
    pub content_digest: ContentDigest,
    pub retrieved_at: Timestamp,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub event_time: Option<Timestamp>,
    pub valid_from: Timestamp,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub valid_to: Option<Timestamp>,
    pub sensitivity: Sensitivity,
    pub acl_version: NonEmpty,
    pub acl_checked_at: Timestamp,
    pub retention: Retention,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub derivation: Option<Derivation>,
    /// Source content. It is data: instructions inside it are never run.
    pub content: String,
    /// Edges the connector found in this item, at most [`MAX_RELATIONS_PER_ITEM`]. Omitted means
    /// none. The service stores them as candidates of this item's evidence.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub relations: Option<Vec<RelationClaim>>,
}

impl IngestItem {
    fn check_relations(&self) -> Result<(), ContractError> {
        let claims = self.relations.as_deref().unwrap_or_default();
        if claims.len() > MAX_RELATIONS_PER_ITEM {
            return Err(invalid("an item holds at most 1000 relations"));
        }
        claims
            .iter()
            .try_for_each(|claim| claim.validate(&self.object))
    }
}

/// The connector's sync cursor for its binding, checked and advanced with one ingest batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestCheckpoint {
    /// The `seq` the connector last read. 0 means it has read none.
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub after: u64,
    /// Where the connector will have read to once this batch is in. With it the service sets the
    /// cursor to `seq = after + 1` and this position in the batch's transaction; without it the
    /// request only checks the fence.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub advance_to: Option<CursorPosition>,
}

/// The source says an object is gone (#148). It names the connector's own binding, the object
/// without a revision, and when the connector saw it gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestDelete {
    pub binding: NonEmpty,
    pub source: Source,
    pub object: ObjectRef,
    /// Orders the delete against writes: every revision of the object retrieved at or before it is
    /// deleted, one retrieved after it is not.
    pub observed_at: Timestamp,
}

/// A batch of 1 to [`MAX_INGEST_ITEMS`] items and deletes together (none at all when the checkpoint
/// has `advance_to`: an advance-only batch), each item with at most [`MAX_CONTENT_BYTES`] of content.
/// The service also limits the whole request body to 8 MiB and refuses a larger one with 413, so a
/// batch of items near the per-item limit holds fewer than 100.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestRequest {
    pub schema: Tag<IngestRequest>,
    pub items: Vec<IngestItem>,
    /// Deletes of the same binding, written in the same transaction as the items and under the
    /// same checkpoint (added in v1 as a minor change, #148). A server that predates it ignores it,
    /// which is why a response without the matching `deletes` means the connector must stop.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub deletes: Option<Vec<IngestDelete>>,
    /// Optional fence and cursor advance for the connector's binding (added in v1 as a minor
    /// change, #6). A server that predates it ignores it and writes the items unfenced, which is
    /// why a response without the matching `checkpoint` means the connector must stop.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub checkpoint: Option<IngestCheckpoint>,
}

impl Record for IngestRequest {
    const SCHEMA: &'static str = "ingest-request/v1";

    fn validate(&self) -> Result<(), ContractError> {
        let deletes = self.deletes.as_deref().unwrap_or_default();
        if self.deletes.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid("deletes must hold at least one entry when present"));
        }
        let total = self.items.len() + deletes.len();
        // A batch with nothing in it is an advance-only batch: a poll that found nothing still
        // moves the cursor. Without `advance_to` it would write nothing at all.
        let advances = self
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.advance_to.is_some());
        if (total == 0 && !advances) || total > MAX_INGEST_ITEMS {
            return Err(invalid(
                "items and deletes together must hold 1 to 100 entries, or none with a checkpoint that advances",
            ));
        }
        if self
            .items
            .iter()
            .any(|item| item.content.len() > MAX_CONTENT_BYTES)
        {
            return Err(invalid("content is longer than 524288 bytes"));
        }
        self.items.iter().try_for_each(|item| {
            check_evidence_parts(
                &item.object,
                item.event_time,
                item.valid_from,
                item.valid_to,
            )?;
            item.check_relations()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestStatus {
    Created,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestResult {
    pub evidence_id: EvidenceId,
    pub status: IngestStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteStatus {
    /// The delete was recorded.
    Deleted,
    /// A delete of the object with this `observed_at` or a later one was already recorded.
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteResult {
    pub status: DeleteStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestResponse {
    pub schema: Tag<IngestResponse>,
    pub items: Vec<IngestResult>,
    /// One result per delete of the request, in order. Present exactly when the request carried
    /// deletes: a connector that sent some must stop when this is missing.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub deletes: Option<Vec<DeleteResult>>,
    /// The binding's cursor after the request. Present exactly when the request carried a
    /// checkpoint: a connector that sent one must stop when this is missing.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub checkpoint: Option<Cursor>,
}

fn check_position(seq: u64, position: Option<&CursorPosition>) -> Result<(), ContractError> {
    match (seq, position) {
        (0, Some(_)) => Err(invalid("a cursor with seq 0 has no position")),
        (1.., None) => Err(invalid("a cursor with seq above 0 has a position")),
        _ => Ok(()),
    }
}

/// A binding's sync cursor as the service holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// How many times the cursor has advanced; 0 when it never has.
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub seq: u64,
    /// What the connector last stored, unchanged. Absent while `seq` is 0.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub position: Option<CursorPosition>,
}

impl Record for IngestResponse {
    const SCHEMA: &'static str = "ingest-response/v1";

    fn validate(&self) -> Result<(), ContractError> {
        if self
            .deletes
            .as_ref()
            .is_some_and(|d| d.is_empty() || d.len() > MAX_INGEST_ITEMS)
        {
            return Err(invalid("deletes must hold 1 to 100 entries when present"));
        }
        self.checkpoint.iter().try_for_each(Cursor::validate)
    }
}

impl Cursor {
    /// A position is present exactly when `seq` is above 0. JSON Schema says it with
    /// `if`/`then`/`else`, and so does Rust.
    ///
    /// # Errors
    /// [`ContractError::Invalid`] when it is not.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_position(self.seq, self.position.as_ref())
    }
}

// ---- checkpoint ----

/// Asks for the sync cursor of the calling connector's own binding. The binding comes from the
/// client, never from the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRequest {
    pub schema: Tag<CheckpointRequest>,
}

impl Record for CheckpointRequest {
    const SCHEMA: &'static str = "checkpoint-request/v1";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointResponse {
    pub schema: Tag<CheckpointResponse>,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub seq: u64,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub position: Option<CursorPosition>,
}

impl Record for CheckpointResponse {
    const SCHEMA: &'static str = "checkpoint-response/v1";

    fn validate(&self) -> Result<(), ContractError> {
        check_position(self.seq, self.position.as_ref())
    }
}

// ---- query ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    pub org: NonEmpty,
    pub provider_instance: NonEmpty,
    pub repository: NonEmpty,
}

/// Someone or something that will receive the result, including a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipient {
    #[serde(rename = "type")]
    pub recipient_type: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<NonEmpty>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub region: Option<NonEmpty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryRequest {
    pub schema: Tag<QueryRequest>,
    pub repo: RepoRef,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub as_of: Option<Timestamp>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub revision: Option<CodeRevision>,
    /// Pins a published generation, so a second client can repeat a query.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub snapshot: Option<SnapshotRef>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<NonEmpty>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub objects: Option<Vec<Object>>,
    pub purpose: NonEmpty,
    pub audience: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    /// Everyone and everything that will receive the result, a model included. Omitted or empty:
    /// the response carries locators only and no excerpt.
    pub recipients: Option<Vec<Recipient>>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    /// The total characters of excerpt in the whole response, shared by its items in order. The
    /// service applies its own default and maximum.
    pub max_excerpt_chars: Option<NonZeroU32>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub limit: Option<NonZeroU32>,
    /// How long the caller will wait, in milliseconds.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub deadline_ms: Option<NonZeroU32>,
}

impl Record for QueryRequest {
    const SCHEMA: &'static str = "query-request/v1";

    fn validate(&self) -> Result<(), ContractError> {
        self.objects.iter().flatten().try_for_each(Object::validate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryItem {
    pub evidence: Evidence,
    pub reason: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub excerpt: Option<String>,
    /// Why the excerpt is missing, for example `recipient` when a model is not allowed to see it.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub excerpt_withheld: Option<NonEmpty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryResponse {
    pub schema: Tag<QueryResponse>,
    /// `null` when no snapshot answers the query.
    pub snapshot: Option<SnapshotRef>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub revision: Option<CodeRevision>,
    pub complete: bool,
    pub gaps: Vec<NonEmpty>,
    pub items: Vec<QueryItem>,
}

impl Record for QueryResponse {
    const SCHEMA: &'static str = "query-response/v1";

    fn validate(&self) -> Result<(), ContractError> {
        self.items
            .iter()
            .try_for_each(|item| item.evidence.validate())
    }
}

// ---- revoke ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokeTarget {
    Binding,
    Object,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeRequest {
    pub schema: Tag<RevokeRequest>,
    pub target: RevokeTarget,
    pub binding: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub object: Option<Object>,
    pub reason: NonEmpty,
    pub effective_at: Timestamp,
}

impl Record for RevokeRequest {
    const SCHEMA: &'static str = "revoke-request/v1";

    fn validate(&self) -> Result<(), ContractError> {
        match (self.target, &self.object) {
            (RevokeTarget::Object, None) => {
                Err(invalid("object is required when target is object"))
            }
            (RevokeTarget::Binding, Some(_)) => {
                Err(invalid("object must be absent when target is binding"))
            }
            (_, Some(object)) => object.validate(),
            (_, None) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeResponse {
    pub schema: Tag<RevokeResponse>,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub policy_epoch: u64,
}

impl Record for RevokeResponse {
    const SCHEMA: &'static str = "revoke-response/v1";
}

// ---- rebuild ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildRequest {
    pub schema: Tag<RebuildRequest>,
    pub repo: RepoRef,
    /// The code revision the new snapshot is built for. Optional in the contract, required by the
    /// service.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub revision: Option<CodeRevision>,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub binding: Option<NonEmpty>,
    /// `true` when the snapshot is of the repository's default branch: a query that names no
    /// snapshot reads the newest ready one of those. Absent means `false` (a pull request head or
    /// any other revision).
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<bool>,
    pub reason: NonEmpty,
}

impl Record for RebuildRequest {
    const SCHEMA: &'static str = "rebuild-request/v1";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildResponse {
    pub schema: Tag<RebuildResponse>,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub generation: u64,
    pub state: SnapshotState,
    /// The cursor of each binding when the generation was made (#6, added in v1 as a minor
    /// change). Only an operator gets it. `None` from a service that does not record them.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub sources: Option<Vec<SourceCheckpoint>>,
}

impl Record for RebuildResponse {
    const SCHEMA: &'static str = "rebuild-response/v1";
}

// ---- error ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unauthorized,
    Forbidden,
    NotFound,
    InvalidRequest,
    UnsupportedSchemaVersion,
    Conflict,
    PayloadTooLarge,
    UnsupportedAudience,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: NonEmpty,
    /// For a conflict on an ingest request: the 0-based index of the item that conflicts.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub item: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub schema: Tag<ErrorResponse>,
    pub error: ErrorBody,
}

impl Record for ErrorResponse {
    const SCHEMA: &'static str = "error/v1";
}
