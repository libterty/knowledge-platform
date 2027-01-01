//! Requests and responses of the four operations (ingest, query, revoke, rebuild) and the error.

use crate::common::{
    CodeRevision, ContentDigest, Derivation, EvidenceId, Locator, NonEmpty, Object, Retention,
    Sensitivity, Source, Timestamp,
};
use crate::error::ContractError;
use crate::evidence::{Evidence, check_evidence_parts};
use crate::relation::RelationClaim;
use crate::schema_tag::{Record, Tag};
use crate::snapshot::SnapshotState;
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

/// A batch of 1 to [`MAX_INGEST_ITEMS`] items, each with at most [`MAX_CONTENT_BYTES`] of content.
/// The service also limits the whole request body to 8 MiB and refuses a larger one with 413, so a
/// batch of items near the per-item limit holds fewer than 100.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestRequest {
    pub schema: Tag<IngestRequest>,
    pub items: Vec<IngestItem>,
}

impl Record for IngestRequest {
    const SCHEMA: &'static str = "ingest-request/v1";

    fn validate(&self) -> Result<(), ContractError> {
        if self.items.is_empty() || self.items.len() > MAX_INGEST_ITEMS {
            return Err(invalid("items must hold 1 to 100 entries"));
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestResponse {
    pub schema: Tag<IngestResponse>,
    pub items: Vec<IngestResult>,
}

impl Record for IngestResponse {
    const SCHEMA: &'static str = "ingest-response/v1";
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
