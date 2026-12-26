//! The full-text index of evidence. Built by the worker, read by `query`.

use super::revoke::lock_repository;
use crate::TenantScope;
use sqlx::Transaction;
use sqlx::postgres::Postgres;

/// Builds or rebuilds the search entry of one piece of evidence from its body. Text search
/// configuration `simple`: no stemming and no language guess, so any language matches literally.
///
/// Returns `false` when the evidence is not in the caller's tenant or is revoked. Nothing is
/// written then. A revocation waits for an index write in progress (see `revoke`), so an entry is
/// never added after the purge of its evidence has run. That needs the lock to last until the write
/// commits, so this takes a transaction.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn index_evidence(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    evidence_id: &str,
) -> Result<bool, sqlx::Error> {
    let repository: Option<i64> = sqlx::query_scalar(
        "SELECT e.repository_id FROM evidence e JOIN repositories r ON r.repository_id = e.repository_id \
         WHERE r.tenant_key = $1 AND e.evidence_id = $2",
    )
    .bind(scope.tenant_key())
    .bind(evidence_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(repository) = repository else {
        return Ok(false);
    };
    lock_repository(tx, repository).await?;
    let done = sqlx::query(
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv, indexed_at) \
         SELECT e.evidence_id, e.repository_id, to_tsvector('simple', coalesce(e.body, '')), now() \
         FROM evidence e JOIN repositories r ON r.repository_id = e.repository_id \
         WHERE r.tenant_key = $1 AND e.evidence_id = $2 \
           AND NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = e.evidence_id) \
         ON CONFLICT (evidence_id) DO UPDATE SET tsv = EXCLUDED.tsv, indexed_at = EXCLUDED.indexed_at",
    )
    .bind(scope.tenant_key())
    .bind(evidence_id)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}
