//! The sync cursor of a binding: how far its connector has read its source.
//!
//! The connector sends the `seq` it last read (`after`). The service compares it with the row
//! under a row lock and refuses a mismatch without writing anything; when they agree, the cursor
//! moves to `after + 1` in the same transaction as the items (see `evidence::write_batch`). The
//! position is text the service never interprets. A binding with no row has never been advanced:
//! seq 0, no position. The migration (0009) keeps the numbering: the first row is seq 1 and every
//! change is by one.

use super::query::scope_where;
use crate::TenantScope;
use kb_contract::{RepoRef, Timestamp};
use sqlx::postgres::PgConnection;
use std::fmt;

/// The largest `seq` the contract allows (2^53 - 1). The table refuses a larger one too.
pub const MAX_SEQ: u64 = 9_007_199_254_740_991;

/// What a connector asks for with one batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// The `seq` the connector last read. 0: it has read none.
    pub after: u64,
    /// With it the cursor moves to `after + 1` and this position, with the batch. Without it the
    /// request only checks the fence.
    pub advance_to: Option<String>,
}

/// A cursor as the service holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub seq: u64,
    /// `None` only while `seq` is 0.
    pub position: Option<String>,
}

impl Cursor {
    /// The cursor of a binding that was never advanced.
    #[must_use]
    pub const fn none_yet() -> Self {
        Self {
            seq: 0,
            position: None,
        }
    }
}

#[derive(sqlx::FromRow)]
struct CursorRow {
    seq: i64,
    position: String,
}

impl CursorRow {
    fn into_cursor(self) -> Result<Cursor, sqlx::Error> {
        // The table keeps seq between 1 and MAX_SEQ.
        let seq = u64::try_from(self.seq).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        Ok(Cursor {
            seq,
            position: Some(self.position),
        })
    }
}

/// The cursor of a binding that belongs to the caller's tenant, or `None` when it was never
/// advanced or the binding is not in the tenant. Another tenant's binding looks the same as one
/// with no cursor.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn read_cursor(
    scope: &TenantScope,
    conn: &mut PgConnection,
    binding_id: i64,
) -> Result<Option<Cursor>, sqlx::Error> {
    let row: Option<CursorRow> = sqlx::query_as(
        "SELECT c.seq, c.position FROM sync_cursors c \
         JOIN repositories r ON r.repository_id = c.repository_id \
         WHERE c.binding_id = $1 AND r.tenant_key = $2",
    )
    .bind(binding_id)
    .bind(scope.tenant_key())
    .fetch_optional(conn)
    .await?;
    row.map(CursorRow::into_cursor).transpose()
}

/// Serialises the requests that carry a checkpoint for this binding, then locks the cursor row and
/// returns it. A binding with no row is [`Cursor::none_yet`].
///
/// The advisory lock comes first because a missing row has nothing to lock: without it a stale
/// `after: 0` check could commit beside another writer's first advance. Its key space
/// (`kb.cursor:`, and the schema, so two schemas of one database, as in the tests, do not wait for
/// each other) is its own, apart from the repository's (`kb.revocation:`) and the claims'
/// (`kb.claims:`). The order everywhere is the repository's shared lock, this lock, the row. Both
/// statements are separate on purpose: the row is read after the wait, by a new snapshot, so it
/// shows what the writer in front committed. The caller has already checked the binding against
/// its tenant.
pub(super) async fn lock_cursor(
    conn: &mut PgConnection,
    binding_id: i64,
) -> Result<Cursor, sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.cursor:' || current_schema() || ':' || $1::text, 0))")
        .bind(binding_id)
        .execute(&mut *conn)
        .await?;
    let row: Option<CursorRow> =
        sqlx::query_as("SELECT seq, position FROM sync_cursors WHERE binding_id = $1 FOR UPDATE")
            .bind(binding_id)
            .fetch_optional(conn)
            .await?;
    Ok(row
        .map(CursorRow::into_cursor)
        .transpose()?
        .unwrap_or_else(Cursor::none_yet))
}

/// What the request's checkpoint leaves after its items are written.
pub(super) enum Settled {
    /// The cursor was advanced to this one. `None`: the request does not advance it.
    Cursor(Option<Cursor>),
    /// Another transaction moved the cursor first.
    Moved,
}

/// Writes the cursor the request asks for, as the last statement before the commit. `held` is what
/// [`lock_cursor`] returned for a request with a checkpoint.
pub(super) async fn settle(
    conn: &mut PgConnection,
    (binding_id, repository_id): (i64, i64),
    checkpoint: Option<&Checkpoint>,
    held: Option<&Cursor>,
) -> Result<Settled, sqlx::Error> {
    let (Some(held), Some(position)) = (
        held,
        checkpoint.and_then(|checkpoint| checkpoint.advance_to.as_deref()),
    ) else {
        return Ok(Settled::Cursor(None));
    };
    Ok(
        match advance(conn, binding_id, repository_id, held, position).await? {
            Some(moved) => Settled::Cursor(Some(moved)),
            None => Settled::Moved,
        },
    )
}

/// Moves the cursor from `held` to `held + 1` and `position`. `None` when it cannot: another
/// transaction created the row first, which is a moved checkpoint as much as a different `seq` is.
///
/// A missing row (`held.seq` is 0) is inserted, with no other statement to serialise it: two first
/// writers both see no row, and the second insert waits for the first one's commit and then finds
/// the row there.
async fn advance(
    conn: &mut PgConnection,
    binding_id: i64,
    repository_id: i64,
    held: &Cursor,
    position: &str,
) -> Result<Option<Cursor>, sqlx::Error> {
    let to_i64 = |n: u64| i64::try_from(n).map_err(|e| sqlx::Error::Decode(Box::new(e)));
    let next = held.seq + 1;
    let done = if held.seq == 0 {
        sqlx::query(
            "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (binding_id) DO NOTHING",
        )
        .bind(binding_id)
        .bind(repository_id)
        .bind(to_i64(next)?)
        .bind(position)
        .execute(conn)
        .await?
    } else {
        sqlx::query(
            "UPDATE sync_cursors SET seq = $2, position = $3 WHERE binding_id = $1 AND seq = $4",
        )
        .bind(binding_id)
        .bind(to_i64(next)?)
        .bind(position)
        .bind(to_i64(held.seq)?)
        .execute(conn)
        .await?
    };
    Ok((done.rows_affected() == 1).then(|| Cursor {
        seq: next,
        position: Some(position.to_owned()),
    }))
}

/// A binding the reader may see whose sync is out of date, as a gap of `/v1/query`. Its text is
/// part of the API (documented in `contracts/README.md`): `sync_never binding=<key>` for a
/// binding that never advanced its cursor, and
/// `sync_stale binding=<key> last_sync=<RFC 3339 UTC time>` for one whose last advance is older
/// than its freshness limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncGap {
    pub binding_key: String,
    /// The last advance of the cursor. `None`: it never advanced.
    pub last_sync: Option<Timestamp>,
}

impl fmt::Display for SyncGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.last_sync {
            Some(at) => write!(f, "sync_stale binding={} last_sync={at}", self.binding_key),
            None => write!(f, "sync_never binding={}", self.binding_key),
        }
    }
}

/// The bindings of the repository that are past their freshness limit at `now`, or never synced.
///
/// Who is named is decided here, by what the reader could already see: a binding of the caller's
/// tenant and repository that lists the query's purpose, the same rule that lets its evidence into
/// an answer. Nothing about evidence goes in, so no hidden item is counted or named, and the
/// answer does not depend on `text`, `objects` or `as_of`. A binding whose limit is NULL is not
/// tracked. Exactly the limit is fresh, one second more is stale (the rule of permission age).
/// Ordered by binding key.
///
/// # Errors
/// Fails when the database refuses the statement or the time is out of range.
pub async fn find_sync_gaps(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repo: &RepoRef,
    purpose: &str,
    now: Timestamp,
) -> Result<Vec<SyncGap>, sqlx::Error> {
    let rows: Vec<(String, Option<i64>)> = sqlx::query_as(concat!(
        "SELECT b.binding_key, extract(epoch FROM c.updated_at)::bigint \
         FROM source_bindings b \
         JOIN repositories r ON r.repository_id = b.repository_id \
         LEFT JOIN sync_cursors c ON c.binding_id = b.binding_id \
         WHERE ",
        scope_where!(),
        " AND $5 = ANY(b.purposes) AND b.freshness_limit_seconds IS NOT NULL \
         AND (c.updated_at IS NULL \
              OR c.updated_at + make_interval(secs => b.freshness_limit_seconds) < $6) \
         ORDER BY b.binding_key"
    ))
    .bind(scope.tenant_key())
    .bind(repo.org.as_str())
    .bind(repo.provider_instance.as_str())
    .bind(repo.repository.as_str())
    .bind(purpose)
    .bind(super::query::to_time(now)?)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(binding_key, synced)| SyncGap {
            binding_key,
            last_sync: synced.map(Timestamp::from_unix),
        })
        .collect())
}
