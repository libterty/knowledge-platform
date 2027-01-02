//! Delete tombstones (#148): a connector says an object is gone from its source.
//!
//! A delete is one row of the revocation ledger with the target `delete` and the reason `deleted`
//! (migration 0012), and then the purge path of a revocation: every revision of the object that the
//! connector retrieved at or before `observed_at` is marked in `revoked_evidence`, so is everything
//! built from it (the lineage walk of `revoke::REVOKE_SQL`), and a `purge` job is queued for each.
//! Readers exclude revoked evidence, so the delete is in force when the transaction commits.
//!
//! What makes a delete different from a revocation is which writes it covers. A revocation of an
//! object covers every revision, also later ones, and is never undone. A delete covers the
//! revisions retrieved at or before `observed_at`, whenever they are written (`evidence::
//! revoke_if_covered` looks the ledger up for each new write), and nothing retrieved after it:
//! that is a recreate, new evidence under another revision, and it reads. The rule compares the
//! connector's timestamps and not the order of arrival, so a delete, a late older write and a
//! recreate leave the same state in any order, which is what the replay and shuffle tests check.
//! Nothing is ever taken out of `revoked_evidence`. A revision that is stored already and deleted
//! stays deleted when it is sent again: evidence rows are never rewritten, so a recreate needs a
//! revision the service has not stored.
//!
//! The caller holds the repository's exclusive lock (as a revocation does), so no writer runs
//! between the walk and the commit and a write that starts after it sees the ledger row.

use super::evidence::{BindingRow, WriteError};
use super::revoke::{KIND_PURGE, REVOKE_SQL};
use kb_contract::{DeleteStatus, IngestDelete, Timestamp};
use sqlx::postgres::PgConnection;
use time::OffsetDateTime;

/// How far ahead of the database clock `observed_at` may be, in seconds (the allowance of every
/// other connector timestamp). A delete dated further ahead would cover what the connector has not
/// read yet.
const MAX_CLOCK_SKEW_SECONDS: i32 = 60;

/// The reason every delete row carries.
const REASON: &str = "deleted";

fn to_time(timestamp: Timestamp) -> Result<OffsetDateTime, WriteError> {
    OffsetDateTime::from_unix_timestamp(timestamp.unix())
        .map_err(|_| WriteError::Invalid("timestamp out of range"))
}

/// The newest delete of the object that reaches `observed_at` or later, as (revocation id,
/// fragment, time). A delete of the whole object covers one of a single fragment, not the other
/// way round.
async fn covering_delete(
    conn: &mut PgConnection,
    binding_id: i64,
    delete: &IngestDelete,
    observed_at: OffsetDateTime,
) -> Result<Option<(i64, Option<String>, OffsetDateTime)>, WriteError> {
    Ok(sqlx::query_as(
        "SELECT rv.revocation_id, rv.fragment, rv.effective_at FROM revocations rv \
         WHERE rv.binding_id = $1 AND rv.target = 'delete' AND rv.object_type = $2 \
           AND rv.native_id = $3 AND (rv.fragment IS NULL OR rv.fragment = $4) \
           AND rv.effective_at >= $5 \
         ORDER BY rv.effective_at DESC, rv.revocation_id DESC LIMIT 1",
    )
    .bind(binding_id)
    .bind(delete.object.object_type.as_str())
    .bind(delete.object.native_id.as_str())
    .bind(delete.object.fragment.as_ref().map(|f| f.as_str()))
    .bind(observed_at)
    .fetch_optional(conn)
    .await?)
}

/// Appends a delete row to the ledger and returns its id. The trigger gives it the next epoch.
async fn append(
    conn: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    delete: &IngestDelete,
    fragment: Option<&str>,
    observed_at: OffsetDateTime,
) -> Result<i64, WriteError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, \
             fragment, reason, effective_at) \
         VALUES ($1, $2, 'delete', $3, $4, $5, $6, $7) RETURNING revocation_id",
    )
    .bind(binding.repository_id)
    .bind(binding_id)
    .bind(delete.object.object_type.as_str())
    .bind(delete.object.native_id.as_str())
    .bind(fragment)
    .bind(REASON)
    .bind(observed_at)
    .fetch_one(conn)
    .await?)
}

/// The lineage walk of a revocation for what the delete row covers. Returns how many pieces of
/// evidence it newly marked (evidence marked already is walked through and not counted).
async fn purge_covered(
    conn: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    delete: &IngestDelete,
    (revocation_id, fragment, observed_at): (i64, Option<&str>, OffsetDateTime),
) -> Result<u64, WriteError> {
    let walked = sqlx::query(REVOKE_SQL)
        .bind(binding.repository_id)
        .bind(binding_id)
        .bind(delete.object.object_type.as_str())
        .bind(delete.object.native_id.as_str())
        .bind(fragment)
        .bind(revocation_id)
        .bind(KIND_PURGE)
        .bind(observed_at)
        .execute(conn)
        .await?;
    Ok(walked.rows_affected())
}

/// Records one delete and purges what it covers.
///
/// A delete of the object at this time or later may be recorded already. Then no row is added for
/// the repeat, but the walk still runs for what that row covers and is not marked yet: a `kb-api`
/// older than migration 0012 does not know delete rows and stores a late older write live, and a
/// resend is the remedy (see operations). When the walk marks something new, the repeat takes an
/// epoch too (a ledger row of the same object and time, so a running query drops its answer) and
/// is `Deleted`. Otherwise nothing is written and it is `Unchanged`.
///
/// # Errors
/// [`WriteError::BindingMismatch`] when the delete names another binding or source than the
/// client's, [`WriteError::Invalid`] when `observed_at` is out of range or more than 60 seconds
/// ahead of the database clock, and [`WriteError::Db`] when the database refuses a statement.
pub(super) async fn apply(
    conn: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    delete: &IngestDelete,
) -> Result<DeleteStatus, WriteError> {
    if delete.binding.as_str() != binding.binding_key
        || delete.source.provider.as_str() != binding.provider
        || delete.source.instance.as_str() != binding.source_instance
    {
        return Err(WriteError::BindingMismatch);
    }
    let observed_at = to_time(delete.observed_at)?;
    let too_late: bool =
        sqlx::query_scalar("SELECT $1::timestamptz > now() + make_interval(secs => $2)")
            .bind(observed_at)
            .bind(MAX_CLOCK_SKEW_SECONDS)
            .fetch_one(&mut *conn)
            .await?;
    if too_late {
        return Err(WriteError::Invalid("observed_at is in the future"));
    }
    if let Some((existing, fragment, at)) =
        covering_delete(conn, binding_id, delete, observed_at).await?
    {
        let covered = (existing, fragment.as_deref(), at);
        if purge_covered(conn, binding_id, binding, delete, covered).await? == 0 {
            return Ok(DeleteStatus::Unchanged);
        }
        append(conn, binding_id, binding, delete, fragment.as_deref(), at).await?;
        return Ok(DeleteStatus::Deleted);
    }
    let fragment = delete.object.fragment.as_ref().map(|f| f.as_str());
    let revocation_id = append(conn, binding_id, binding, delete, fragment, observed_at).await?;
    purge_covered(
        conn,
        binding_id,
        binding,
        delete,
        (revocation_id, fragment, observed_at),
    )
    .await?;
    Ok(DeleteStatus::Deleted)
}

/// Applies the deletes of a batch in order. The caller holds the repository's exclusive lock.
///
/// # Errors
/// As [`apply`], for any delete; the first error ends the batch.
pub(super) async fn apply_all(
    conn: &mut PgConnection,
    binding_id: i64,
    binding: &BindingRow,
    deletes: &[IngestDelete],
) -> Result<Vec<DeleteStatus>, WriteError> {
    let mut statuses = Vec::with_capacity(deletes.len());
    for one in deletes {
        statuses.push(apply(conn, binding_id, binding, one).await?);
    }
    Ok(statuses)
}
