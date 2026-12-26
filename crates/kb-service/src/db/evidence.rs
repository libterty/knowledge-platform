//! Writing evidence, and reading one record by its identity.
//!
//! A write adds the evidence row and its outbox row in one transaction. An existing row is never
//! changed: the same identity with the same digest is `Unchanged`, with another digest `Conflict`.

use crate::TenantScope;
use crate::evidence_id::evidence_id;
use kb_contract::{IngestItem, Object, Scope, Sensitivity, Source, Timestamp};
use sqlx::postgres::{PgConnection, PgPool};
use std::fmt;
use time::OffsetDateTime;

/// The outbox kind that asks a worker to build the search index entry of a piece of evidence.
pub const KIND_INDEX: &str = "index";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Created,
    /// The identity exists with the same content digest. Nothing was written.
    Unchanged,
    /// The identity exists with another content digest. Nothing was written. A changed source
    /// object is a new revision, so this means the caller sent two versions of one revision.
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteResult {
    pub evidence_id: String,
    pub outcome: WriteOutcome,
}

#[derive(Debug)]
pub enum WriteError {
    /// No binding with this ID in the caller's tenant. Another tenant's binding looks the same.
    UnknownBinding,
    /// The item names another binding or source than the one the client is bound to.
    BindingMismatch,
    /// A value does not fit the database (a timestamp or epoch out of range).
    Invalid(&'static str),
    Db(sqlx::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBinding => f.write_str("unknown binding"),
            Self::BindingMismatch => f.write_str("the item does not match the client's binding"),
            Self::Invalid(why) => write!(f, "invalid value: {why}"),
            Self::Db(error) => write!(f, "database error: {error}"),
        }
    }
}

impl std::error::Error for WriteError {}

impl From<sqlx::Error> for WriteError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

/// One evidence row as stored.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct EvidenceRow {
    pub evidence_id: String,
    pub repository_id: i64,
    pub binding_id: i64,
    pub object_type: String,
    pub native_id: String,
    pub revision: String,
    pub fragment: String,
    pub locator: String,
    pub content_digest: String,
    pub body: Option<String>,
    pub retrieved_at: OffsetDateTime,
    pub event_time: Option<OffsetDateTime>,
    pub recorded_at: OffsetDateTime,
    pub valid_from: OffsetDateTime,
    pub valid_to: Option<OffsetDateTime>,
    pub sensitivity: String,
    pub acl_version: String,
    pub acl_checked_at: OffsetDateTime,
    pub policy_epoch: i64,
    pub retention_policy: String,
    pub expires_at: Option<OffsetDateTime>,
    pub derivation: Option<serde_json::Value>,
}

/// The columns of [`EvidenceRow`], for a query that aliases the table as `e`.
macro_rules! evidence_columns {
    () => {
        "e.evidence_id, e.repository_id, e.binding_id, e.object_type, e.native_id, e.revision, \
         e.fragment, e.locator, e.content_digest, e.body, e.retrieved_at, e.event_time, e.recorded_at, \
         e.valid_from, e.valid_to, e.sensitivity, e.acl_version, e.acl_checked_at, e.policy_epoch, \
         e.retention_policy, e.expires_at, e.derivation"
    };
}
pub(crate) use evidence_columns;

#[derive(sqlx::FromRow)]
struct BindingRow {
    repository_id: i64,
    binding_key: String,
    provider: String,
    source_instance: String,
    org_key: String,
    provider_instance: String,
    provider_repo_id: String,
}

fn to_time(timestamp: Timestamp) -> Result<OffsetDateTime, WriteError> {
    OffsetDateTime::from_unix_timestamp(timestamp.unix())
        .map_err(|_| WriteError::Invalid("timestamp out of range"))
}

fn to_time_opt(timestamp: Option<Timestamp>) -> Result<Option<OffsetDateTime>, WriteError> {
    timestamp.map(to_time).transpose()
}

pub(crate) const fn sensitivity_text(sensitivity: Sensitivity) -> &'static str {
    match sensitivity {
        Sensitivity::Public => "public",
        Sensitivity::Internal => "internal",
        Sensitivity::Confidential => "confidential",
        Sensitivity::Restricted => "restricted",
        Sensitivity::Unknown => "unknown",
    }
}

/// The binding and its repository, only if the repository belongs to the caller's tenant.
async fn load_binding(
    scope: &TenantScope,
    conn: &mut PgConnection,
    binding_id: i64,
) -> Result<BindingRow, WriteError> {
    sqlx::query_as(
        "SELECT b.repository_id, b.binding_key, b.provider, b.source_instance, \
                r.org_key, r.provider_instance, r.provider_repo_id \
         FROM source_bindings b JOIN repositories r ON r.repository_id = b.repository_id \
         WHERE b.binding_id = $1 AND r.tenant_key = $2",
    )
    .bind(binding_id)
    .bind(scope.tenant_key())
    .fetch_optional(conn)
    .await?
    .ok_or(WriteError::UnknownBinding)
}

fn derive_id(
    scope: &TenantScope,
    binding: &BindingRow,
    item: &IngestItem,
) -> Result<String, WriteError> {
    let parse = |text: &str| {
        kb_contract::NonEmpty::parse(text)
            .map_err(|_| WriteError::Invalid("empty key in the database"))
    };
    let contract_scope = Scope {
        tenant: parse(scope.tenant_key())?,
        org: parse(&binding.org_key)?,
        provider_instance: parse(&binding.provider_instance)?,
        repository: parse(&binding.provider_repo_id)?,
    };
    let source = Source {
        provider: parse(&binding.provider)?,
        instance: parse(&binding.source_instance)?,
    };
    Ok(evidence_id(
        &contract_scope,
        &source,
        &binding.binding_key,
        &item.object,
    ))
}

/// Inserts the evidence row. `None` means the identity already exists.
async fn insert_evidence(
    conn: &mut PgConnection,
    id: &str,
    repository_id: i64,
    binding_id: i64,
    item: &IngestItem,
    policy_epoch: i64,
) -> Result<Option<String>, WriteError> {
    let derivation = item
        .derivation
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| WriteError::Invalid("derivation"))?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, object_type, native_id, revision, \
             fragment, locator, content_digest, body, retrieved_at, event_time, valid_from, valid_to, \
             sensitivity, acl_version, acl_checked_at, policy_epoch, retention_policy, expires_at, derivation) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21) \
         ON CONFLICT DO NOTHING RETURNING evidence_id",
    )
    .bind(id)
    .bind(repository_id)
    .bind(binding_id)
    .bind(item.object.object_type.as_str())
    .bind(item.object.native_id.as_str())
    .bind(item.object.revision.as_str())
    .bind(item.object.fragment.as_ref().map_or("", |f| f.as_str()))
    .bind(item.locator.as_str())
    .bind(item.content_digest.as_str())
    .bind(&item.content)
    .bind(to_time(item.retrieved_at)?)
    .bind(to_time_opt(item.event_time)?)
    .bind(to_time(item.valid_from)?)
    .bind(to_time_opt(item.valid_to)?)
    .bind(sensitivity_text(item.sensitivity))
    .bind(item.acl_version.as_str())
    .bind(to_time(item.acl_checked_at)?)
    .bind(policy_epoch)
    .bind(item.retention.policy.as_str())
    .bind(to_time_opt(item.retention.expires_at)?)
    .bind(derivation)
    .fetch_optional(conn)
    .await?;
    Ok(inserted)
}

async fn enqueue(conn: &mut PgConnection, repository_id: i64, id: &str) -> Result<(), WriteError> {
    sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, $2, $3)")
        .bind(repository_id)
        .bind(KIND_INDEX)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Appends one piece of evidence to the binding of the authenticated client, and queues it for indexing.
///
/// The repository, the source and the evidence ID come from the binding row, not from the item.
/// An item that names another binding or source is refused: a connector cannot write under a
/// source it is not bound to. The evidence and outbox rows are written in one transaction.
///
/// # Errors
/// [`WriteError::UnknownBinding`] when the binding is not in the caller's tenant,
/// [`WriteError::BindingMismatch`] when the item names another binding or source, and
/// [`WriteError::Db`] when the database refuses a statement. Nothing is written in any of these cases.
pub async fn write_evidence(
    scope: &TenantScope,
    pool: &PgPool,
    binding_id: i64,
    item: &IngestItem,
    policy_epoch: u64,
) -> Result<WriteResult, WriteError> {
    let epoch = i64::try_from(policy_epoch).map_err(|_| WriteError::Invalid("policy_epoch"))?;
    let mut tx = pool.begin().await?;
    let binding = load_binding(scope, &mut tx, binding_id).await?;
    if item.binding.as_str() != binding.binding_key
        || item.source.provider.as_str() != binding.provider
        || item.source.instance.as_str() != binding.source_instance
    {
        return Err(WriteError::BindingMismatch);
    }
    let id = derive_id(scope, &binding, item)?;
    let outcome = if insert_evidence(&mut tx, &id, binding.repository_id, binding_id, item, epoch)
        .await?
        .is_some()
    {
        enqueue(&mut tx, binding.repository_id, &id).await?;
        WriteOutcome::Created
    } else {
        let stored: String =
            sqlx::query_scalar("SELECT content_digest FROM evidence WHERE evidence_id = $1")
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;
        if stored == item.content_digest.as_str() {
            WriteOutcome::Unchanged
        } else {
            WriteOutcome::Conflict
        }
    };
    tx.commit().await?;
    Ok(WriteResult {
        evidence_id: id,
        outcome,
    })
}

/// The evidence of `object` in `binding_id`, if the binding is in the caller's tenant.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn find_by_identity(
    scope: &TenantScope,
    conn: &mut PgConnection,
    binding_id: i64,
    object: &Object,
) -> Result<Option<EvidenceRow>, sqlx::Error> {
    let sql = concat!(
        "SELECT ",
        evidence_columns!(),
        " FROM evidence e \
         JOIN repositories r ON r.repository_id = e.repository_id \
         WHERE r.tenant_key = $1 AND e.binding_id = $2 AND e.object_type = $3 \
           AND e.native_id = $4 AND e.revision = $5 AND e.fragment = $6"
    );
    sqlx::query_as(sql)
        .bind(scope.tenant_key())
        .bind(binding_id)
        .bind(object.object_type.as_str())
        .bind(object.native_id.as_str())
        .bind(object.revision.as_str())
        .bind(object.fragment.as_ref().map_or("", |f| f.as_str()))
        .fetch_optional(conn)
        .await
}
