//! Writing evidence.
//!
//! A write adds the evidence row, its first permission check and its outbox row in one
//! transaction. An existing row is never changed. The same identity with the same digest is
//! `Unchanged`: the content is not written again, but what the source says about permissions this
//! time is appended to `acl_checks`, so a re-check keeps the evidence fresh (see `query` for how
//! checks are read). The same identity with another digest is `Conflict` and writes nothing.
//!
//! `find_by_identity` is for this module's callers inside the crate only. A reader goes through
//! `query::find`, which applies the tenant, time, retention and permission rules; this lookup
//! applies none of them but the tenant, so it returns nothing but the digest.
//!
//! ```compile_fail,E0603
//! // Not reachable from outside the crate.
//! use kb_service::db::evidence::find_by_identity;
//! ```
//!
//! ```
//! // The public entry point of this module.
//! use kb_service::db::evidence::write_evidence;
//! ```

use super::candidates;
use super::delete;
use super::revoke::{KIND_PURGE, lock_repository, lock_repository_exclusive};
use super::sync::{self, Checkpoint, Cursor, MAX_SEQ, Settled};
use crate::TenantScope;
use crate::evidence_id::evidence_id;
use kb_contract::{
    DeleteStatus, IngestDelete, IngestItem, Object, Scope, Sensitivity, Source, Timestamp,
};
use sqlx::postgres::{PgConnection, PgPool};
use std::fmt;
use time::OffsetDateTime;

/// How far ahead of the database clock a permission check may be dated, in seconds. It allows for
/// clock drift between a connector and the database. A check dated later than this is refused:
/// the newest check decides the permission age (see `query`), so one dated hours ahead would
/// hide every correct re-check after it and leave the evidence stale. A check inside the limit is
/// stored as dated at the database clock, because a reader treats a check dated after its own
/// `now` as stale (see `query`): a connector with a fast clock must not make its evidence vanish.
const MAX_CLOCK_SKEW_SECONDS: i32 = 60;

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
    /// The binding has been revoked: nothing more is accepted under it.
    BindingRevoked,
    /// An item names a basis that is not evidence of this repository. A basis that does not exist
    /// and one in another repository are the same.
    UnknownBasis,
    /// A value does not fit the database (a timestamp or epoch out of range).
    Invalid(&'static str),
    Db(sqlx::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBinding => f.write_str("unknown binding"),
            Self::BindingMismatch => f.write_str("the item does not match the client's binding"),
            Self::BindingRevoked => f.write_str("the binding is revoked"),
            Self::UnknownBasis => f.write_str("a basis is not evidence of this repository"),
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

/// One evidence row as a reader gets it: the permission fields are the ones in effect (see `query`).
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct EvidenceRow {
    pub evidence_id: String,
    pub repository_id: i64,
    pub binding_id: i64,
    pub binding_key: String,
    pub source_provider: String,
    pub source_instance: String,
    /// What the binding allows its recipients (see migration 0002), read with the row so the
    /// decision to share an excerpt uses the same state as the decision to find it.
    pub external_model: bool,
    pub model_regions: Vec<String>,
    pub object_type: String,
    pub native_id: String,
    pub revision: String,
    pub fragment: String,
    pub locator: String,
    pub content_digest: String,
    /// The body, or its first characters. A query leaves it `None` and the excerpt step fills it in
    /// for the rows that may be shared (see `query::excerpt`): a body can be 512 KiB.
    pub body: Option<String>,
    /// Whether the stored body is there and not empty. Read without reading the body.
    pub has_body: bool,
    /// Whether the excerpt step asked the source for this row's body. Not a column: it is set by
    /// `share::attach_bodies`, so that `share` can tell a row whose body was asked for and did not
    /// come back from one that was never asked for because the budget ran out.
    #[sqlx(skip)]
    pub body_fetched: bool,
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

#[derive(sqlx::FromRow)]
pub(super) struct BindingRow {
    pub(super) repository_id: i64,
    pub(super) binding_key: String,
    pub(super) provider: String,
    pub(super) source_instance: String,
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

/// The time to store as `acl_checked_at`: the item's, but never after the database clock (cut to
/// the second, like `recorded_at`). Refuses a check dated more than [`MAX_CLOCK_SKEW_SECONDS`]
/// ahead. The comparison uses the database's `now()`, not the clock of this process; `now()` is
/// fixed for the transaction, so the evidence row and the check store the same time.
async fn checked_at_to_store(
    conn: &mut PgConnection,
    item: &IngestItem,
) -> Result<OffsetDateTime, WriteError> {
    let (too_late, retrieved_too_late, stored): (bool, bool, OffsetDateTime) = sqlx::query_as(
        "SELECT $1::timestamptz > now() + make_interval(secs => $2), \
                $3::timestamptz > now() + make_interval(secs => $2), \
                LEAST($1::timestamptz, date_trunc('second', now()))",
    )
    .bind(to_time(item.acl_checked_at)?)
    .bind(MAX_CLOCK_SKEW_SECONDS)
    .bind(to_time(item.retrieved_at)?)
    .fetch_one(conn)
    .await?;
    if too_late {
        return Err(WriteError::Invalid("acl_checked_at is in the future"));
    }
    // A delete covers what was retrieved at or before its `observed_at`, which is capped the same
    // way: a `retrieved_at` far ahead would outlive every delete (see `delete`).
    if retrieved_too_late {
        return Err(WriteError::Invalid("retrieved_at is in the future"));
    }
    Ok(stored)
}

/// Inserts the evidence row. `None` means the identity already exists.
///
/// The row takes its `ingest_seq` from the column default. A snapshot's exact cutoff (migration 0010,
/// `snapshots::create_building`) holds only if the caller already holds the repository's shared
/// lock (`lock_repository`): the database does not enforce it, so every new insert into
/// `evidence` must keep to it.
async fn insert_evidence(
    conn: &mut PgConnection,
    id: &str,
    binding_id: i64,
    binding: &BindingRow,
    item: &IngestItem,
    policy_epoch: i64,
    checked_at: OffsetDateTime,
) -> Result<Option<String>, WriteError> {
    let derivation = item
        .derivation
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| WriteError::Invalid("derivation"))?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
             object_type, native_id, revision, \
             fragment, locator, content_digest, body, retrieved_at, event_time, valid_from, valid_to, \
             sensitivity, acl_version, acl_checked_at, policy_epoch, retention_policy, expires_at, derivation) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, \
             $21, $22, $23) \
         ON CONFLICT DO NOTHING RETURNING evidence_id",
    )
    .bind(id)
    .bind(binding.repository_id)
    .bind(binding_id)
    .bind(&binding.provider)
    .bind(&binding.source_instance)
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
    .bind(checked_at)
    .bind(policy_epoch)
    .bind(item.retention.policy.as_str())
    .bind(to_time_opt(item.retention.expires_at)?)
    .bind(derivation)
    .fetch_optional(conn)
    .await?;
    Ok(inserted)
}

/// Appends what the source says about permissions in this item. Never changes an earlier check.
/// The database folds the check into `acl_state` (an AFTER INSERT trigger, see the migration), in
/// the same statement: kb_api itself cannot write the state.
async fn insert_acl_check(
    conn: &mut PgConnection,
    id: &str,
    repository_id: i64,
    item: &IngestItem,
    checked_at: OffsetDateTime,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, \
             valid_to, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(repository_id)
    .bind(item.acl_version.as_str())
    .bind(checked_at)
    .bind(sensitivity_text(item.sensitivity))
    .bind(to_time_opt(item.valid_to)?)
    .bind(to_time_opt(item.retention.expires_at)?)
    .execute(conn)
    .await?;
    Ok(())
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

/// The epoch the repository is at. The caller holds the repository lock (see `revoke`), so no
/// revocation can change it before the transaction ends.
async fn current_epoch(conn: &mut PgConnection, repository_id: i64) -> Result<i64, WriteError> {
    Ok(
        sqlx::query_scalar("SELECT policy_epoch FROM repositories WHERE repository_id = $1")
            .bind(repository_id)
            .fetch_one(conn)
            .await?,
    )
}

pub(crate) async fn binding_is_revoked(
    conn: &mut PgConnection,
    binding_id: i64,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revocations WHERE binding_id = $1 AND target = 'binding')",
    )
    .bind(binding_id)
    .fetch_one(conn)
    .await?)
}

/// Records what the item was derived from, so a later revocation of the basis reaches it. Every
/// basis must be evidence of the connector's own binding (so a connector can not use a citation to
/// find out what another binding holds, and the cause is never told): one that is not there would never be walked.
async fn insert_basis(
    conn: &mut PgConnection,
    id: &str,
    binding_id: i64,
    repository_id: i64,
    item: &IngestItem,
) -> Result<(), WriteError> {
    let Some(derivation) = &item.derivation else {
        return Ok(());
    };
    let basis: Vec<&str> = derivation
        .basis
        .iter()
        .map(kb_contract::EvidenceId::as_str)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let written = sqlx::query(
        "INSERT INTO evidence_basis (evidence_id, basis_id, repository_id) \
         SELECT $1, e.evidence_id, e.repository_id FROM evidence e \
         WHERE e.repository_id = $2 AND e.binding_id = $4 AND e.evidence_id = ANY($3::text[]) \
           AND e.evidence_id <> $1",
    )
    .bind(id)
    .bind(repository_id)
    .bind(&basis)
    .bind(binding_id)
    .execute(conn)
    .await?;
    if usize::try_from(written.rows_affected()).ok() == Some(basis.len()) {
        Ok(())
    } else {
        Err(WriteError::UnknownBasis)
    }
}

/// Revokes the new evidence at once when an earlier revocation covers it: its object was revoked
/// (every revision, also later ones), its object was deleted at or after the time the item was
/// retrieved (`delete`: a revision retrieved later is a recreate and is not covered), or something
/// in its basis is revoked. Queues the purge. Returns whether it did.
async fn revoke_if_covered(
    conn: &mut PgConnection,
    id: &str,
    binding_id: i64,
    binding: &BindingRow,
    item: &IngestItem,
) -> Result<bool, WriteError> {
    let revoked = sqlx::query(
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) \
         SELECT $1, $2, x.revocation_id FROM ( \
             SELECT rv.revocation_id FROM revocations rv \
             WHERE rv.repository_id = $2 AND rv.target = 'object' AND rv.binding_id = $3 \
               AND rv.object_type = $4 AND rv.native_id = $5 \
               AND (rv.fragment IS NULL OR rv.fragment = $6) \
             UNION ALL \
             SELECT rv.revocation_id FROM revocations rv \
             WHERE rv.repository_id = $2 AND rv.target = 'delete' AND rv.binding_id = $3 \
               AND rv.object_type = $4 AND rv.native_id = $5 \
               AND (rv.fragment IS NULL OR rv.fragment = $6) AND rv.effective_at >= $7 \
             UNION ALL \
             SELECT re.revocation_id FROM evidence_basis eb \
             JOIN revoked_evidence re ON re.evidence_id = eb.basis_id WHERE eb.evidence_id = $1 \
         ) x ORDER BY x.revocation_id LIMIT 1",
    )
    .bind(id)
    .bind(binding.repository_id)
    .bind(binding_id)
    .bind(item.object.object_type.as_str())
    .bind(item.object.native_id.as_str())
    .bind(item.object.fragment.as_ref().map_or("", |f| f.as_str()))
    .bind(to_time(item.retrieved_at)?)
    .execute(&mut *conn)
    .await?;
    if revoked.rows_affected() == 1 {
        sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, $2, $3)")
            .bind(binding.repository_id)
            .bind(KIND_PURGE)
            .bind(id)
            .execute(conn)
            .await?;
    }
    Ok(revoked.rows_affected() == 1)
}

/// Appends one piece of evidence to the binding of the authenticated client, and queues it for indexing.
///
/// The repository, the source and the evidence ID come from the binding row, not from the item.
/// An item that names another binding or source is refused: a connector cannot write under a
/// source it is not bound to. The rows are written in one transaction.
///
/// For a new identity this writes the evidence, its first permission check and an outbox row.
/// For a known identity with the same digest it writes only a permission check: the evidence row
/// stays as it is and nothing is queued. A check can keep evidence fresh and can tighten access;
/// it cannot loosen it (see `acl_checks` in the migration). A check dated up to 60 seconds ahead of
/// the database clock is stored as dated at the clock.
///
/// The relation claims of a new item are stored as the first claim set of its evidence, in the
/// same transaction (see `candidates`); evidence that is revoked as it is written gets none. A
/// known identity with the same digest and other claims than its newest set appends them as a
/// newer set and is `Unchanged`; revoked evidence gets no set.
///
/// New evidence records the policy epoch its repository is at. When a revocation already covers it
/// (its object was revoked, or something in its basis was) it is written and revoked at once.
/// Writing and revoking exclude each other per repository (see `revoke`).
///
/// # Errors
/// [`WriteError::UnknownBinding`] when the binding is not in the caller's tenant,
/// [`WriteError::BindingMismatch`] when the item names another binding or source,
/// [`WriteError::BindingRevoked`] when the binding has been revoked,
/// [`WriteError::UnknownBasis`] when a basis of the derivation is not evidence of the repository,
/// [`WriteError::Invalid`] when the check is dated more than 60 seconds ahead of the database
/// clock or the keys in the evidence ID changed since the evidence was written, and
/// [`WriteError::Db`] when the database refuses a statement. Nothing is written in any of these cases.
pub async fn write_evidence(
    scope: &TenantScope,
    pool: &PgPool,
    binding_id: i64,
    item: &IngestItem,
) -> Result<WriteResult, WriteError> {
    match write_batch(scope, pool, binding_id, std::slice::from_ref(item), None).await? {
        BatchOutcome::Written { mut results, .. } => results
            .pop()
            .ok_or(WriteError::Invalid("no result for the item")),
        BatchOutcome::Conflict { evidence_id, .. } => Ok(WriteResult {
            evidence_id,
            outcome: WriteOutcome::Conflict,
        }),
        // Only a request with a checkpoint can be fenced, and this one has none.
        BatchOutcome::CheckpointMoved => Err(WriteError::Invalid("unexpected checkpoint outcome")),
    }
}

/// What [`write_batch`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchOutcome {
    /// Every item was written, in the order given. The transaction is committed.
    Written {
        results: Vec<WriteResult>,
        /// One status per delete of the request, in order. Empty without deletes.
        deletes: Vec<DeleteStatus>,
        /// With a checkpoint in the request: the binding's cursor as committed (advanced, or as it
        /// was for a request that only checks). `None` without one.
        cursor: Option<Cursor>,
    },
    /// The item at `index` has the identity of stored evidence with another digest. Nothing of the
    /// batch was written, not even the items before it.
    Conflict { index: usize, evidence_id: String },
    /// The request's `after` is not the seq the binding's cursor holds. Nothing was written, and
    /// no item was looked at.
    CheckpointMoved,
}

/// Writes all items of one request to one binding in a single transaction: all of them, or none.
/// Each item is handled as [`write_evidence`] does. The first conflict or error ends the batch and
/// rolls everything back.
///
/// With a `checkpoint` the binding's sync cursor is fenced and, when it names `advance_to`,
/// advanced in this same transaction (see `sync`). The cursor row is locked before the first item
/// is written (after the repository lock, so the order is always repository, then cursor), and a
/// request whose `after` is not the seq the row holds is [`BatchOutcome::CheckpointMoved`] without a
/// single item written. The cursor is written last, so a failure there rolls the items back; a
/// conflict or an error on an item leaves the cursor where it was. A binding that is revoked is
/// refused first, whatever the cursor says.
///
/// # Errors
/// As [`write_evidence`], for any item, and [`WriteError::Invalid`] when `after + 1` would pass the
/// largest integer the contract allows. Nothing is written then.
pub async fn write_batch(
    scope: &TenantScope,
    pool: &PgPool,
    binding_id: i64,
    items: &[IngestItem],
    checkpoint: Option<&Checkpoint>,
) -> Result<BatchOutcome, WriteError> {
    write_batch_with_deletes(scope, pool, binding_id, items, &[], checkpoint).await
}

/// [`write_batch`] with deletes (#148, see `delete`): the deletes are applied first, then the items,
/// in the same transaction and under the same fence. A batch with a delete takes the repository's
/// exclusive lock, as a revocation does, instead of the shared one: the delete walks the evidence
/// that exists, and a write in flight that it could not see would otherwise be stored live beside
/// a delete that covers it. Items of the batch are judged against the deletes of the batch too,
/// whatever order they are given in.
///
/// # Errors
/// As [`write_batch`], and for a delete as `delete::apply` says: [`WriteError::BindingMismatch`]
/// and [`WriteError::Invalid`] (`observed_at` ahead of the database clock by more than a minute).
pub async fn write_batch_with_deletes(
    scope: &TenantScope,
    pool: &PgPool,
    binding_id: i64,
    items: &[IngestItem],
    deletes: &[IngestDelete],
    checkpoint: Option<&Checkpoint>,
) -> Result<BatchOutcome, WriteError> {
    if checkpoint.is_some_and(|c| c.advance_to.is_some() && c.after >= MAX_SEQ) {
        return Err(WriteError::Invalid("the checkpoint seq is out of range"));
    }
    let mut tx = pool.begin().await?;
    let binding = load_binding(scope, &mut tx, binding_id).await?;
    // From here on no revocation of this repository can commit until this transaction ends: it
    // waits for us, and a revocation that came first is seen by the statements below.
    if deletes.is_empty() {
        lock_repository(&mut tx, binding.repository_id).await?;
    } else {
        lock_repository_exclusive(&mut tx, binding.repository_id).await?;
    }
    if binding_is_revoked(&mut tx, binding_id).await? {
        return Err(WriteError::BindingRevoked);
    }
    // The fence. Two writers with the same `after` meet here: the second waits for the first to
    // commit and then sees its seq.
    let mut held = None;
    if let Some(checkpoint) = checkpoint {
        let cursor = sync::lock_cursor(&mut tx, binding_id).await?;
        if cursor.seq != checkpoint.after {
            return Ok(BatchOutcome::CheckpointMoved);
        }
        held = Some(cursor);
    }
    // The deletes first, so the epoch below is the one after them and the items see their rows.
    let statuses = delete::apply_all(&mut tx, binding_id, &binding, deletes).await?;
    let epoch = current_epoch(&mut tx, binding.repository_id).await?;
    let mut results = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let result = write_item(scope, &mut tx, binding_id, &binding, item, epoch).await?;
        if result.outcome == WriteOutcome::Conflict {
            // Dropping the transaction rolls it back.
            return Ok(BatchOutcome::Conflict {
                index,
                evidence_id: result.evidence_id,
            });
        }
        results.push(result);
    }
    let ids = (binding_id, binding.repository_id);
    let cursor = match sync::settle(&mut tx, ids, checkpoint, held.as_ref()).await? {
        Settled::Cursor(Some(advanced)) => Some(advanced),
        Settled::Cursor(None) => held,
        Settled::Moved => return Ok(BatchOutcome::CheckpointMoved),
    };
    tx.commit().await?;
    Ok(BatchOutcome::Written {
        results,
        deletes: statuses,
        cursor,
    })
}

/// Why [`replay_delete`] wrote nothing.
#[derive(Debug)]
pub enum ReplayDeleteError {
    /// No binding with that key in the repository.
    UnknownBinding,
    /// The delete would not take the epoch it had: another ledger row got in first, or the delete
    /// found its time covered already and added no row. Nothing was written.
    EpochMoved,
    Write(WriteError),
}

impl From<sqlx::Error> for ReplayDeleteError {
    fn from(error: sqlx::Error) -> Self {
        Self::Write(WriteError::Db(error))
    }
}

/// Re-applies a delete row of the ledger to a restored database (see `restore`): the same code
/// as the original delete (`delete::apply`: the ledger row, the lineage walk and the purge jobs),
/// under the repository's exclusive lock, in one transaction. The delete must take epoch
/// `expected_epoch`: the epoch is checked before and after, and anything else rolls the whole
/// transaction back.
///
/// # Errors
/// [`ReplayDeleteError::UnknownBinding`], [`ReplayDeleteError::EpochMoved`], and
/// [`ReplayDeleteError::Write`] as `delete::apply` says.
pub async fn replay_delete(
    scope: &TenantScope,
    pool: &PgPool,
    repository_id: i64,
    delete: (&str, &kb_contract::ObjectRef, Timestamp),
    expected_epoch: i64,
) -> Result<(), ReplayDeleteError> {
    let (binding_key, object, observed_at) = delete;
    let mut tx = pool.begin().await?;
    let binding_id = super::revoke::binding_id(scope, &mut tx, repository_id, binding_key)
        .await?
        .ok_or(ReplayDeleteError::UnknownBinding)?;
    let binding = load_binding(scope, &mut tx, binding_id)
        .await
        .map_err(ReplayDeleteError::Write)?;
    lock_repository_exclusive(&mut tx, binding.repository_id).await?;
    let before = current_epoch(&mut tx, binding.repository_id)
        .await
        .map_err(ReplayDeleteError::Write)?;
    if before + 1 != expected_epoch {
        return Err(ReplayDeleteError::EpochMoved);
    }
    let name = |text: &str| {
        kb_contract::NonEmpty::parse(text)
            .map_err(|_| ReplayDeleteError::Write(WriteError::Invalid("a name is empty")))
    };
    let delete = IngestDelete {
        binding: name(&binding.binding_key)?,
        source: Source {
            provider: name(&binding.provider)?,
            instance: name(&binding.source_instance)?,
        },
        object: object.clone(),
        observed_at,
    };
    delete::apply(&mut tx, binding_id, &binding, &delete)
        .await
        .map_err(ReplayDeleteError::Write)?;
    let after = current_epoch(&mut tx, binding.repository_id)
        .await
        .map_err(ReplayDeleteError::Write)?;
    if after != expected_epoch {
        return Err(ReplayDeleteError::EpochMoved);
    }
    tx.commit().await?;
    Ok(())
}

fn claims_of(item: &IngestItem) -> &[kb_contract::RelationClaim] {
    item.relations.as_deref().unwrap_or_default()
}

async fn write_item(
    scope: &TenantScope,
    tx: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    item: &IngestItem,
    epoch: i64,
) -> Result<WriteResult, WriteError> {
    if item.binding.as_str() != binding.binding_key
        || item.source.provider.as_str() != binding.provider
        || item.source.instance.as_str() != binding.source_instance
    {
        return Err(WriteError::BindingMismatch);
    }
    // The contract rules of the object hold for every caller, not only for /v1/ingest, which
    // decodes through the contract: a commit object must be its own revision.
    if item.object.validate().is_err() {
        return Err(WriteError::Invalid("the object breaks the contract"));
    }
    // Before anything is looked up: an item the database can not hold is refused the same way
    // whether or not its evidence turns out to be revoked.
    let claims = candidates::Claims::new(claims_of(item))?;
    let checked_at = checked_at_to_store(tx, item).await?;
    let id = derive_id(scope, binding, item)?;
    let outcome = if insert_evidence(tx, &id, binding_id, binding, item, epoch, checked_at)
        .await?
        .is_some()
    {
        insert_acl_check(tx, &id, binding.repository_id, item, checked_at).await?;
        enqueue(tx, binding.repository_id, &id).await?;
        insert_basis(tx, &id, binding_id, binding.repository_id, item).await?;
        // Evidence that is revoked as it is written gets no candidates: nobody could see them,
        // and the purge would only delete them again.
        if !revoke_if_covered(tx, &id, binding_id, binding, item).await? {
            candidates::first_set(tx, binding.repository_id, &id, &claims).await?;
        }
        WriteOutcome::Created
    } else {
        resolve_existing(
            scope,
            tx,
            binding_id,
            binding,
            (item, &claims),
            (&id, checked_at),
        )
        .await?
    };
    Ok(WriteResult {
        evidence_id: id,
        outcome,
    })
}

/// The item's identity is already stored. The same digest is `Unchanged`: it records the
/// permission check and, when the claims differ from the newest claim set, appends them as the
/// next set. Another digest is `Conflict`.
async fn resolve_existing(
    scope: &TenantScope,
    tx: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    (item, claims): (&IngestItem, &candidates::Claims<'_>),
    (id, checked_at): (&str, OffsetDateTime),
) -> Result<WriteOutcome, WriteError> {
    let stored = find_by_identity(scope, tx, binding_id, &item.source, &item.object)
        .await?
        .ok_or(WriteError::Invalid("evidence vanished during the write"))?;
    // The stored row is the truth. An ID derived now that differs from it means a key in the
    // ID (the repository's or the binding's) changed after the write: stop, write nothing.
    if stored.evidence_id != id {
        return Err(WriteError::Invalid(
            "the repository or binding key changed since this evidence was written",
        ));
    }
    let repository_id = binding.repository_id;
    if stored.content_digest != item.content_digest.as_str() {
        return Ok(WriteOutcome::Conflict);
    }
    candidates::append_if_changed(tx, repository_id, id, claims).await?;
    insert_acl_check(tx, id, repository_id, item, checked_at).await?;
    Ok(WriteOutcome::Unchanged)
}

/// What the ingest path compares: which row an identity maps to and its digest. Not the body.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Stored {
    pub evidence_id: String,
    pub content_digest: String,
}

const FIND_BY_IDENTITY_SQL: &str = "SELECT e.evidence_id, e.content_digest FROM evidence e \
     JOIN repositories r ON r.repository_id = e.repository_id \
     WHERE r.tenant_key = $1 AND e.binding_id = $2 AND e.source_provider = $3 \
       AND e.source_instance = $4 AND e.object_type = $5 AND e.native_id = $6 \
       AND e.revision = $7 AND e.fragment = $8";

/// The row of `object` as written under `source` in `binding_id`, if the binding is in the
/// caller's tenant. The key is the unique key of the table, so there is at most one.
///
/// For the comparison in [`write_evidence`] only. It ignores time, retention and permission age,
/// so it must not feed a reader: it returns no content for that reason.
pub(crate) async fn find_by_identity(
    scope: &TenantScope,
    conn: &mut PgConnection,
    binding_id: i64,
    source: &Source,
    object: &Object,
) -> Result<Option<Stored>, sqlx::Error> {
    sqlx::query_as(FIND_BY_IDENTITY_SQL)
        .bind(scope.tenant_key())
        .bind(binding_id)
        .bind(source.provider.as_str())
        .bind(source.instance.as_str())
        .bind(object.object_type.as_str())
        .bind(object.native_id.as_str())
        .bind(object.revision.as_str())
        .bind(object.fragment.as_ref().map_or("", |f| f.as_str()))
        .fetch_optional(conn)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lookup_for_ingest_selects_no_content() {
        // The select list is everything between SELECT and FROM.
        let list = FIND_BY_IDENTITY_SQL
            .split(" FROM ")
            .next()
            .unwrap_or_default();
        assert_eq!(list, "SELECT e.evidence_id, e.content_digest");
    }

    #[test]
    fn the_lookup_for_ingest_names_the_tenant_and_the_whole_identity() {
        for part in [
            "r.tenant_key = $1",
            "e.binding_id = $2",
            "e.source_provider = $3",
            "e.source_instance = $4",
            "e.object_type = $5",
            "e.native_id = $6",
            "e.revision = $7",
            "e.fragment = $8",
        ] {
            assert!(FIND_BY_IDENTITY_SQL.contains(part), "{part}");
        }
    }
}

/// The lookup against a real database. The integration tests under `tests/` cannot call it.
#[cfg(all(test, feature = "db-tests"))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod db_tests {
    use super::*;
    use serde_json::json;

    use crate::test_support::TestDb;

    fn item(instance: &str, native_id: &str) -> IngestItem {
        serde_json::from_value(json!({
            "binding": "tracker-east",
            "source": {"provider": "tracker", "instance": instance},
            "object": {"type": "issue", "native_id": native_id, "revision": "3"},
            "locator": "https://tracker.example.invalid/issues/42?rev=3",
            "content_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "retrieved_at": "2026-01-04T08:00:00Z",
            "event_time": "2026-01-03T00:00:00Z",
            "valid_from": "2026-01-03T00:00:00Z",
            "sensitivity": "restricted",
            "acl_version": "acl-1",
            "acl_checked_at": "2026-01-04T08:00:00Z",
            "retention": {"policy": "standard"},
            "content": "SECRET-BODY-TEXT"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn it_returns_the_digest_and_never_the_body_inside_the_tenant_only() {
        let db = TestDb::migrated().await;
        let repository = db
            .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
            .await;
        let east = db
            .binding(
                repository,
                "tracker-east",
                ("tracker", "tracker-east.example.invalid"),
                3600,
            )
            .await;
        let scope = TenantScope::new("tenant-a");
        let it = item("tracker-east.example.invalid", "42");
        let written = write_evidence(&scope, &db.api, east, &it).await.unwrap();
        let mut conn = db.api.acquire().await.unwrap();

        let found = find_by_identity(&scope, &mut conn, east, &it.source, &it.object)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.evidence_id, written.evidence_id);
        assert_eq!(found.content_digest, it.content_digest.as_str());
        assert!(!format!("{found:?}").contains("SECRET-BODY-TEXT"));

        let other_tenant = TenantScope::new("tenant-b");
        assert!(
            find_by_identity(&other_tenant, &mut conn, east, &it.source, &it.object)
                .await
                .unwrap()
                .is_none()
        );
        let other_source = item("tracker-west.example.invalid", "42");
        assert!(
            find_by_identity(&scope, &mut conn, east, &other_source.source, &it.object)
                .await
                .unwrap()
                .is_none()
        );
        drop(conn);
        db.finish().await;
    }
}
