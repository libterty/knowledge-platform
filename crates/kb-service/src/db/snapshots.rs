//! Snapshots: a numbered generation of a repository's relation graph.
//!
//! A rebuild request creates a `building` snapshot and queues a `build_snapshot` job (`kb_api`).
//! The worker turns the claims stored up to the snapshot's cutoff into the relations of that
//! generation (`materialize`), then publishes it (`publish`). Readers pin a `ready` generation.
//!
//! Which claims count: for each piece of evidence recorded at or before the cutoff and not revoked,
//! the newest claim set recorded at or before the cutoff; an empty newest set retracts the older
//! ones. An edge with a location counts only where its code revision is the snapshot's `git_sha`;
//! an edge without one always counts. Variants of one edge (same identity, other confidence or
//! resolution) become one relation: the highest confidence, then the strongest resolution, then
//! the earliest stored.
//!
//! Every function takes the tenant scope and joins `repositories` on it, so another tenant's
//! repository is the same as no repository.

use super::revoke::lock_repository;
use crate::TenantScope;
use sqlx::Transaction;
use sqlx::postgres::{PgConnection, Postgres};
use time::OffsetDateTime;

/// The outbox kind that asks a worker to build a snapshot.
pub const KIND_BUILD_SNAPSHOT: &str = "build_snapshot";

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SnapshotRow {
    pub repository_id: i64,
    pub generation: i64,
    pub git_sha: String,
    pub state: String,
    pub index_version: String,
    pub cutoff_at: OffsetDateTime,
    pub created_at: OffsetDateTime,
    pub published_at: Option<OffsetDateTime>,
}

const COLUMNS: &str = "s.repository_id, s.generation, s.git_sha, s.state, s.index_version, \
     s.cutoff_at, s.created_at, s.published_at";

/// Creates a `building` snapshot of the repository at `git_sha` and queues its build, in the
/// caller's transaction. `is_default` says it is of the default branch: only those are read by a
/// query that names no snapshot (`latest_ready`). `requested_binding` is recorded and does not
/// narrow the build. Returns the generation, or `None` when the repository is not in the caller's
/// tenant (nothing is written).
///
/// # Errors
/// Fails when the database refuses a statement.
pub async fn create_building(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
    git_sha: &str,
    is_default: bool,
    requested_binding: Option<&str>,
) -> Result<Option<i64>, sqlx::Error> {
    let generation: Option<i64> = sqlx::query_scalar(
        "INSERT INTO snapshots (repository_id, git_sha, requested_binding, is_default) \
         SELECT r.repository_id, $3, $4, $5 FROM repositories r \
         WHERE r.tenant_key = $1 AND r.repository_id = $2 RETURNING generation",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(git_sha)
    .bind(requested_binding)
    .bind(is_default)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(generation) = generation else {
        return Ok(None);
    };
    sqlx::query("INSERT INTO outbox (repository_id, kind, generation) VALUES ($1, $2, $3)")
        .bind(repository_id)
        .bind(KIND_BUILD_SNAPSHOT)
        .bind(generation)
        .execute(&mut **tx)
        .await?;
    Ok(Some(generation))
}

const MATERIALIZE_SQL: &str = "\
WITH s AS ( \
    SELECT s.repository_id, s.generation, s.git_sha, s.cutoff_at FROM snapshots s \
    JOIN repositories r ON r.repository_id = s.repository_id \
    WHERE r.tenant_key = $1 AND s.repository_id = $2 AND s.generation = $3 AND s.state = 'building' \
), newest AS ( \
    SELECT cs.evidence_id, max(cs.claim_set) AS claim_set FROM claim_sets cs, s \
    WHERE cs.repository_id = s.repository_id AND cs.recorded_at <= s.cutoff_at \
    GROUP BY cs.evidence_id \
) \
INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
    path, line_start, line_end, revision, resolution, confidence, method, evidence_id) \
SELECT DISTINCT ON (c.from_kind, c.from_id, c.to_kind, c.to_id, c.rel_type, c.path, c.line_start, \
        c.line_end, c.revision, c.evidence_id) \
    s.repository_id, s.generation, c.from_kind, c.from_id, c.to_kind, c.to_id, c.rel_type, c.path, \
    c.line_start, c.line_end, c.revision, c.resolution, c.confidence, c.method, c.evidence_id \
FROM s \
JOIN newest n ON true \
JOIN relation_candidates c ON c.repository_id = s.repository_id AND c.evidence_id = n.evidence_id \
    AND c.claim_set = n.claim_set \
JOIN evidence e ON e.evidence_id = c.evidence_id AND e.repository_id = c.repository_id \
WHERE e.recorded_at <= s.cutoff_at \
  AND NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = c.evidence_id) \
  AND (c.path IS NULL OR c.revision = s.git_sha) \
ORDER BY c.from_kind, c.from_id, c.to_kind, c.to_id, c.rel_type, c.path, c.line_start, c.line_end, \
    c.revision, c.evidence_id, c.confidence DESC, \
    CASE c.resolution WHEN 'resolved' THEN 0 WHEN 'inferred' THEN 1 ELSE 2 END, \
    c.method COLLATE \"C\" ASC NULLS LAST, c.candidate_pk \
ON CONFLICT ON CONSTRAINT relations_identity_key DO NOTHING";

/// Writes the relations of a `building` snapshot from the claims up to its cutoff. Returns the
/// number of rows written: a second call finds them there and writes none, and a snapshot that is
/// not building (or not in the caller's tenant) gets none.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn materialize(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
    generation: i64,
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(MATERIALIZE_SQL)
        .bind(scope.tenant_key())
        .bind(repository_id)
        .bind(generation)
        .execute(&mut **tx)
        .await?;
    Ok(done.rows_affected())
}

/// Ends a build: takes the shared lock of the repository, purges what was revoked while the
/// build read, and makes the snapshot `ready`. Returns `false` when there is no building snapshot
/// to publish.
///
/// The lock comes first and the purge is a statement of its own after it, so it sees every
/// revocation committed before the lock was granted; a revocation that starts later waits for this
/// transaction and finds the relations committed, which its purge job then deletes (see `revoke`).
///
/// # Errors
/// Fails when the database refuses a statement.
pub async fn publish(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
    generation: i64,
) -> Result<bool, sqlx::Error> {
    lock_repository(tx, repository_id).await?;
    sqlx::query(
        "SELECT count(*) FROM (SELECT purge_evidence(x.evidence_id) FROM ( \
             SELECT DISTINCT rel.evidence_id FROM relations rel \
             JOIN revoked_evidence rv ON rv.evidence_id = rel.evidence_id \
             JOIN repositories r ON r.repository_id = rel.repository_id \
             WHERE r.tenant_key = $1 AND rel.repository_id = $2 AND rel.generation = $3) x) y",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    let done = sqlx::query(
        "UPDATE snapshots s SET state = 'ready' FROM repositories r \
         WHERE r.repository_id = s.repository_id AND r.tenant_key = $1 \
           AND s.repository_id = $2 AND s.generation = $3 AND s.state = 'building'",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// One snapshot of the repository, in any state.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn get(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
    generation: i64,
) -> Result<Option<SnapshotRow>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM snapshots s JOIN repositories r ON r.repository_id = s.repository_id \
         WHERE r.tenant_key = $1 AND s.repository_id = $2 AND s.generation = $3"
    )))
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(generation)
    .fetch_optional(conn)
    .await
}

/// The newest `ready` snapshot of the repository's default branch: what a query that names no
/// snapshot reads. A newer one built for a pull request head is not it.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn latest_ready(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
) -> Result<Option<SnapshotRow>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM snapshots s JOIN repositories r ON r.repository_id = s.repository_id \
         WHERE r.tenant_key = $1 AND s.repository_id = $2 AND s.state = 'ready' \
         AND s.is_default ORDER BY s.generation DESC LIMIT 1"
    )))
    .bind(scope.tenant_key())
    .bind(repository_id)
    .fetch_optional(conn)
    .await
}

/// The newest `ready` snapshot built for `git_sha`.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn latest_ready_for_revision(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
    git_sha: &str,
) -> Result<Option<SnapshotRow>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM snapshots s JOIN repositories r ON r.repository_id = s.repository_id \
         WHERE r.tenant_key = $1 AND s.repository_id = $2 AND s.state = 'ready' AND s.git_sha = $3 \
         ORDER BY s.generation DESC LIMIT 1"
    )))
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(git_sha)
    .fetch_optional(conn)
    .await
}

/// Whether the snapshot is still `ready`: not fenced or purged since a reader chose it. A reader
/// asks again as the last read of its transaction, so a fence that commits while it runs is seen.
/// `false` also when there is no such snapshot in the caller's tenant.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn is_ready(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
    generation: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM snapshots s JOIN repositories r ON r.repository_id = s.repository_id \
         WHERE r.tenant_key = $1 AND s.repository_id = $2 AND s.generation = $3 AND s.state = 'ready')",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .bind(generation)
    .fetch_one(conn)
    .await
}
