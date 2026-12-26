//! The full-text index of evidence. Built by the worker, read by `query`.

use crate::TenantScope;
use sqlx::postgres::PgConnection;

/// Builds or rebuilds the search entry of one piece of evidence from its body. Text search
/// configuration `simple`: no stemming and no language guess, so any language matches literally.
///
/// Returns `false` when the evidence is not in the caller's tenant. Nothing is written then.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn index_evidence(
    scope: &TenantScope,
    conn: &mut PgConnection,
    evidence_id: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv, indexed_at) \
         SELECT e.evidence_id, e.repository_id, to_tsvector('simple', coalesce(e.body, '')), now() \
         FROM evidence e JOIN repositories r ON r.repository_id = e.repository_id \
         WHERE r.tenant_key = $1 AND e.evidence_id = $2 \
         ON CONFLICT (evidence_id) DO UPDATE SET tsv = EXCLUDED.tsv, indexed_at = EXCLUDED.indexed_at",
    )
    .bind(scope.tenant_key())
    .bind(evidence_id)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}
