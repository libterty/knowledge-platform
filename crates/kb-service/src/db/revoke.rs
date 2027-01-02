//! Revoking a binding or one object, and everything derived from it.
//!
//! A revocation is one transaction: it appends a row to the ledger (which takes the next policy
//! epoch of the repository, see the migration), walks the lineage down from what the revocation
//! names, marks every piece of evidence it reaches as revoked and queues a `purge` job for each.
//! Readers exclude revoked evidence, so the revocation is in force when the transaction commits.
//! The purge, which deletes what is left of the content, follows from the outbox.
//!
//! Writers that could add evidence the walk does not see take a shared advisory lock on the
//! repository (`lock_repository`), and a revocation takes the exclusive one. So a revocation waits
//! for the writes in flight, and a write that starts after it sees the finished revocation.
//! The lock is a statement of its own, before the statements that read: in READ COMMITTED a
//! statement sees what was committed when it started, so a read in the same statement as the lock
//! would not see what the lock waited for.

use crate::TenantScope;
use kb_contract::{RevokeRequest, RevokeTarget, Timestamp};
use sqlx::Transaction;
use sqlx::postgres::{PgConnection, PgPool, Postgres};
use std::fmt;
use time::OffsetDateTime;

/// How far ahead of the database clock `effective_at` may be, in seconds.
const MAX_EFFECTIVE_AHEAD_SECONDS: i32 = 60;
/// The outbox kind that asks a worker to purge the content of revoked evidence.
pub const KIND_PURGE: &str = "purge";

/// What a revocation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revoked {
    /// The epoch the revocation took.
    pub policy_epoch: u64,
    /// The pieces of evidence it newly revoked, derived ones included.
    pub evidence: u64,
}

#[derive(Debug)]
pub enum RevokeError {
    /// No binding with this key in the caller's repository. Another tenant's binding looks the same.
    UnknownBinding,
    /// `effective_at` is more than a minute ahead of the database clock.
    EffectiveAtInFuture,
    /// `revoke_expecting` found the repository's epoch is not the one the caller expected. Nothing
    /// was written.
    EpochMoved,
    Db(sqlx::Error),
}

impl fmt::Display for RevokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBinding => f.write_str("unknown binding"),
            Self::EffectiveAtInFuture => f.write_str("effective_at is in the future"),
            Self::EpochMoved => f.write_str("the policy epoch is not the expected one"),
            Self::Db(error) => write!(f, "database error: {error}"),
        }
    }
}

impl std::error::Error for RevokeError {}

impl From<sqlx::Error> for RevokeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

/// Takes the shared lock of a repository for the rest of the transaction: for a writer of evidence,
/// index entries or relations. Any number of writers hold it together; a revocation waits for them.
///
/// It takes a transaction, not a connection, on purpose: the lock ends with the transaction. On a
/// connection in autocommit mode it would end with its own statement, before the write it is meant
/// to cover, and the type keeps a caller from doing that.
///
/// # Errors
/// Fails when the database refuses the statement.
pub(crate) async fn lock_repository(
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('kb.revocation:' || $1::text, 0))",
    )
    .bind(repository_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The exclusive lock of a repository, for a revocation or the creation of a snapshot: waits for
/// every writer that holds the shared one, and holds the writers that come after it back until the
/// transaction ends.
pub(crate) async fn lock_repository_exclusive(
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.revocation:' || $1::text, 0))")
        .bind(repository_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn to_time(timestamp: Timestamp) -> Result<OffsetDateTime, sqlx::Error> {
    OffsetDateTime::from_unix_timestamp(timestamp.unix())
        .map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// The binding with `binding_key` in the repository, if the repository is in the caller's tenant.
pub(crate) async fn binding_id(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
    binding_key: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT b.binding_id FROM source_bindings b \
         JOIN repositories r ON r.repository_id = b.repository_id \
         WHERE r.tenant_key = $1 AND r.repository_id = $2 AND b.binding_key = $3",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(binding_key)
    .fetch_optional(conn)
    .await
}

/// The ledger row. The epoch is taken by the trigger and comes back here.
async fn append_to_ledger(
    conn: &mut PgConnection,
    repository_id: i64,
    binding_id: i64,
    request: &RevokeRequest,
) -> Result<(i64, i64), RevokeError> {
    let object = request.object.as_ref();
    let target = match request.target {
        RevokeTarget::Binding => "binding",
        RevokeTarget::Object => "object",
    };
    Ok(sqlx::query_as(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, \
             fragment, reason, effective_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING revocation_id, policy_epoch",
    )
    .bind(repository_id)
    .bind(binding_id)
    .bind(target)
    .bind(object.map(|o| o.object_type.as_str()))
    .bind(object.map(|o| o.native_id.as_str()))
    .bind(object.map(|o| o.revision.as_str()))
    .bind(object.and_then(|o| o.fragment.as_ref().map(|f| f.as_str())))
    .bind(request.reason.as_str())
    .bind(to_time(request.effective_at)?)
    .fetch_one(conn)
    .await?)
}

/// Revokes what the ledger row names and everything built from it, and queues the purges. The walk
/// is a recursive query: the first part is the evidence named (all of a binding, or every revision
/// of an object in it), the second part follows `evidence_basis` to what was built from the
/// evidence found so far. `UNION` drops repeats, so a diamond or a cycle ends the walk. Evidence
/// that is revoked already is walked through and not inserted again, so it gets no second purge.
///
/// `$8` is for a delete (see `delete`): when it is set, the first part names only the evidence the
/// connector retrieved at or before it. A revocation passes NULL.
pub(super) const REVOKE_SQL: &str = "WITH RECURSIVE hit AS ( \
        SELECT e.evidence_id FROM evidence e \
        WHERE e.repository_id = $1 AND e.binding_id = $2 \
          AND ($3::text IS NULL OR (e.object_type = $3 AND e.native_id = $4 \
               AND ($5::text IS NULL OR e.fragment = $5))) \
          AND ($8::timestamptz IS NULL OR e.retrieved_at <= $8) \
        UNION \
        SELECT eb.evidence_id FROM evidence_basis eb JOIN hit h ON eb.basis_id = h.evidence_id \
        WHERE eb.repository_id = $1 \
    ), newly AS ( \
        INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) \
        SELECT evidence_id, $1, $6 FROM hit ON CONFLICT DO NOTHING RETURNING evidence_id \
    ) \
    INSERT INTO outbox (repository_id, kind, evidence_id) \
    SELECT $1, $7, evidence_id FROM newly ON CONFLICT DO NOTHING";

/// Whether the evidence is revoked. `false` also when it is not in the caller's tenant.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn is_revoked(
    scope: &TenantScope,
    conn: &mut PgConnection,
    evidence_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revoked_evidence rv \
         JOIN repositories r ON r.repository_id = rv.repository_id \
         WHERE r.tenant_key = $1 AND rv.evidence_id = $2)",
    )
    .bind(scope.tenant_key())
    .bind(evidence_id)
    .fetch_one(conn)
    .await
}

/// Deletes what revoked evidence left behind: its body, search entry, relations, relation
/// candidates and claim sets. Returns
/// `false`, having changed nothing, when the evidence is not revoked. Only `kb_worker` may run it.
/// The work is done by a database function that checks the revocation itself (see the migration).
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn purge_evidence(
    conn: &mut PgConnection,
    evidence_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT purge_evidence($1)")
        .bind(evidence_id)
        .fetch_one(conn)
        .await
}

/// Revokes a binding, or every revision of one object in it, in the repository `repository_id`,
/// together with all evidence derived from it, and returns the epoch the revocation took.
///
/// `repository_id` is the repository of the policy client that asks: the binding is looked up by
/// its key there and nowhere else. The repository must belong to the caller's tenant.
///
/// # Errors
/// [`RevokeError::UnknownBinding`] when the repository has no binding with that key (a binding of
/// another repository or tenant is the same), [`RevokeError::EffectiveAtInFuture`] when
/// `effective_at` is more than a minute ahead of the database clock, and [`RevokeError::Db`] when
/// the database refuses a statement. Nothing is written in any of these cases.
pub async fn revoke(
    scope: &TenantScope,
    pool: &PgPool,
    repository_id: i64,
    request: &RevokeRequest,
) -> Result<Revoked, RevokeError> {
    revoke_inner(scope, pool, repository_id, request, None).await
}

/// Like [`revoke`], for a replay: the revocation must take epoch `expected_epoch`. The check runs
/// inside the transaction, after the repository lock and before the insert, so a revocation that
/// took the epoch first makes this one write nothing.
///
/// # Errors
/// As [`revoke`], and [`RevokeError::EpochMoved`] when the repository's epoch is not
/// `expected_epoch - 1`.
pub async fn revoke_expecting(
    scope: &TenantScope,
    pool: &PgPool,
    repository_id: i64,
    request: &RevokeRequest,
    expected_epoch: i64,
) -> Result<Revoked, RevokeError> {
    revoke_inner(scope, pool, repository_id, request, Some(expected_epoch)).await
}

async fn revoke_inner(
    scope: &TenantScope,
    pool: &PgPool,
    repository_id: i64,
    request: &RevokeRequest,
    expected_epoch: Option<i64>,
) -> Result<Revoked, RevokeError> {
    let mut tx = pool.begin().await?;
    let too_late: bool =
        sqlx::query_scalar("SELECT $1::timestamptz > now() + make_interval(secs => $2)")
            .bind(to_time(request.effective_at)?)
            .bind(MAX_EFFECTIVE_AHEAD_SECONDS)
            .fetch_one(&mut *tx)
            .await?;
    if too_late {
        return Err(RevokeError::EffectiveAtInFuture);
    }
    let binding = binding_id(scope, &mut tx, repository_id, request.binding.as_str())
        .await?
        .ok_or(RevokeError::UnknownBinding)?;
    lock_repository_exclusive(&mut tx, repository_id).await?;
    if let Some(expected) = expected_epoch {
        let current: i64 =
            sqlx::query_scalar("SELECT policy_epoch FROM repositories WHERE repository_id = $1")
                .bind(repository_id)
                .fetch_one(&mut *tx)
                .await?;
        if current + 1 != expected {
            return Err(RevokeError::EpochMoved);
        }
    }
    let (revocation_id, epoch) = append_to_ledger(&mut tx, repository_id, binding, request).await?;
    let object = request.object.as_ref();
    let walked = sqlx::query(REVOKE_SQL)
        .bind(repository_id)
        .bind(binding)
        .bind(object.map(|o| o.object_type.as_str()))
        .bind(object.map(|o| o.native_id.as_str()))
        .bind(object.and_then(|o| o.fragment.as_ref().map(|f| f.as_str())))
        .bind(revocation_id)
        .bind(KIND_PURGE)
        .bind(None::<OffsetDateTime>)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Revoked {
        policy_epoch: u64::try_from(epoch).map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        evidence: walked.rows_affected(),
    })
}
