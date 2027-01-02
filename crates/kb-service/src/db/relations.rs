//! Relations: edges of the code graph, stored as rows with an index on each end.
//!
//! A relation is visible exactly when the evidence it cites is visible (see `query`): same
//! tenant, same time window, same permission age rule, and a binding that lists the purpose.
//! Revoking or ageing out the evidence hides the edge too.

use super::query::{
    ScopeParams, Window, acl_join, bind_scope, not_revoked, repository_id, scope_where, stale_expr,
    window_where,
};
use super::revoke::lock_repository;
use crate::TenantScope;
use kb_contract::{EvidenceId, Location, NodeRef, NonEmpty, RelationMethod, RepoRef, Resolution};
use sqlx::Transaction;
use sqlx::postgres::{PgConnection, Postgres};

#[derive(Debug, Clone, PartialEq)]
pub struct NewRelation {
    pub generation: u64,
    pub from: NodeRef,
    pub to: NodeRef,
    pub relation_type: NonEmpty,
    pub location: Location,
    pub resolution: Resolution,
    pub confidence: f64,
    /// How the edge was detected. Not part of the identity of a relation: see `insert_relation`.
    pub method: Option<RelationMethod>,
    /// Must be evidence of the same repository.
    pub evidence_id: EvidenceId,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct RelationRow {
    pub relation_pk: i64,
    pub repository_id: i64,
    pub generation: i64,
    pub from_kind: String,
    pub from_id: String,
    pub to_kind: String,
    pub to_id: String,
    pub rel_type: String,
    /// The place of the edge, or none for a claim about a non-code object: all four or none.
    pub path: Option<String>,
    pub line_start: Option<i32>,
    pub line_end: Option<i32>,
    pub revision: Option<String>,
    pub resolution: String,
    pub confidence: f64,
    pub evidence_id: String,
    /// How the edge was detected, when the connector said.
    pub method: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Edges that start at the node.
    From,
    /// Edges that end at the node.
    To,
}

const fn resolution_text(resolution: Resolution) -> &'static str {
    match resolution {
        Resolution::Resolved => "resolved",
        Resolution::Inferred => "inferred",
        Resolution::Unknown => "unknown",
    }
}

/// The hash that `relations_from_idx` and `relations_to_idx` hold for an end of an edge (see
/// migration 0005): the kind, seeded with the hash of the id. A lookup states it next to the
/// equalities, so the index is used and a collision is dropped by them.
macro_rules! end_hash {
    ($prefix:literal, $kind:tt, $id:tt) => {
        concat!(
            "hashtextextended(",
            $prefix,
            $kind,
            ", hashtextextended(",
            $prefix,
            $id,
            ", 0))"
        )
    };
}

macro_rules! neighbors_sql {
    ($kind:literal, $id:literal) => {
        concat!(
            "SELECT rel.relation_pk, rel.repository_id, rel.generation, rel.from_kind, rel.from_id, \
                    rel.to_kind, rel.to_id, rel.rel_type, rel.path, rel.line_start, rel.line_end, \
                    rel.revision, rel.resolution, rel.confidence, rel.evidence_id, rel.method \
             FROM relations rel \
             JOIN repositories r ON r.repository_id = rel.repository_id \
             JOIN evidence e ON e.evidence_id = rel.evidence_id AND e.repository_id = rel.repository_id \
             JOIN source_bindings b ON b.binding_id = e.binding_id ", acl_join!(), " \
             WHERE ", scope_where!(), " AND ", window_where!(), " AND ", not_revoked!(), " AND NOT ", stale_expr!("$6"),
            " AND $11 = ANY(b.purposes) AND rel.generation = $8 AND rel.", $kind, " = $9 AND rel.", $id, " = $10 \
             AND ", end_hash!("rel.", $kind, $id), " = ", end_hash!("", "$9", "$10"), " \
             ORDER BY rel.relation_pk LIMIT 1000"
        )
    };
}

/// Edges that start at a node, at most 1000. Parameters: see `query` (`$1` to `$7`), then
/// generation, kind, ID and the purpose.
pub const SQL_OUTGOING: &str = neighbors_sql!("from_kind", "from_id");
/// Edges that end at a node. Same parameters as [`SQL_OUTGOING`].
pub const SQL_INCOMING: &str = neighbors_sql!("to_kind", "to_id");

/// Binds `$1` to `$14` of the two statements in `insert_relation`: the repository, then the
/// columns of `relations_identity_key` except the evidence.
macro_rules! bind_identity {
    ($query:expr, $scope:expr, $repo:expr, $relation:expr, $generation:expr, $lines:expr) => {
        $query
            .bind($scope.tenant_key())
            .bind($repo.org.as_str())
            .bind($repo.provider_instance.as_str())
            .bind($repo.repository.as_str())
            .bind($generation)
            .bind($relation.from.kind.as_str())
            .bind($relation.from.id.as_str())
            .bind($relation.to.kind.as_str())
            .bind($relation.to.id.as_str())
            .bind($relation.relation_type.as_str())
            .bind($relation.location.path.as_str())
            .bind($lines.0)
            .bind($lines.1)
            .bind($relation.location.revision.as_str())
    };
}

/// The row of a relation that is already there. `$15` is the evidence. Not when that is revoked.
const SELECT_EXISTING_SQL: &str = "SELECT rel.relation_pk FROM relations rel \
     JOIN repositories r ON r.repository_id = rel.repository_id \
     WHERE NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = rel.evidence_id) \
       AND r.tenant_key = $1 AND r.org_key = $2 AND r.provider_instance = $3 AND r.provider_repo_id = $4 \
       AND rel.generation = $5 AND rel.from_kind = $6 AND rel.from_id = $7 AND rel.to_kind = $8 \
       AND rel.to_id = $9 AND rel.rel_type = $10 AND rel.path = $11 AND rel.line_start = $12 \
       AND rel.line_end = $13 AND rel.revision = $14 AND rel.evidence_id = $15";

/// The first and last line of the relation, as the database stores them.
fn line_numbers(relation: &NewRelation) -> Result<(i32, i32), sqlx::Error> {
    let to_i32 = |n: u32| i32::try_from(n).map_err(|e| sqlx::Error::Encode(Box::new(e)));
    Ok((
        to_i32(relation.location.line_start.get())?,
        to_i32(relation.location.line_end.get())?,
    ))
}

/// Adds an edge to a repository of the caller's tenant.
///
/// Returns the new row's key, or the key of the row that is already there: the same edge written
/// twice (same repository, generation, ends, type, location and evidence) is one row, so a retried
/// job does not double an edge. `resolution`, `confidence` and `method` are not part of that identity:
/// when the same edge is sent again, the values of the first write stay. Returns `None` when the repository is not in the caller's tenant,
/// the cited evidence is not evidence of that repository, or it is revoked. Nothing is written then.
/// A revocation waits for a write in progress (see `revoke`), which is why this takes a transaction:
/// the lock lasts until the caller commits.
///
/// # Errors
/// Fails when the database refuses the statement, for example a line range or confidence that
/// breaks a column check, or a generation above `i64::MAX`.
pub async fn insert_relation(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    repo: &RepoRef,
    relation: &NewRelation,
) -> Result<Option<i64>, sqlx::Error> {
    let generation =
        i64::try_from(relation.generation).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let lines = line_numbers(relation)?;
    let Some(repository) = repository_id(scope, tx, repo).await? else {
        return Ok(None);
    };
    lock_repository(tx, repository).await?;
    let conn: &mut PgConnection = tx;
    let inserted = bind_identity!(
        sqlx::query_scalar(
            "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
                 path, line_start, line_end, revision, resolution, confidence, method, evidence_id) \
             SELECT r.repository_id, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $18, e.evidence_id \
             FROM repositories r JOIN evidence e ON e.repository_id = r.repository_id \
             WHERE r.tenant_key = $1 AND r.org_key = $2 AND r.provider_instance = $3 AND r.provider_repo_id = $4 \
               AND e.evidence_id = $17 \
               AND NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = e.evidence_id) \
             ON CONFLICT ON CONSTRAINT relations_identity_key DO NOTHING \
             RETURNING relation_pk",
        ),
        scope,
        repo,
        relation,
        generation,
        lines
    )
    .bind(resolution_text(relation.resolution))
    .bind(relation.confidence)
    .bind(relation.evidence_id.as_str())
    .bind(relation.method.as_ref().map(RelationMethod::as_str))
    .fetch_optional(&mut *conn)
    .await?;
    if inserted.is_some() {
        return Ok(inserted);
    }
    // Nothing was inserted: either the edge exists, or the repository or evidence is not the
    // caller's. Only a row of the caller's tenant is returned, so another tenant's row looks the
    // same as no row. A second statement, not a CTE, so it sees a row that a concurrent
    // transaction committed while the insert waited on it.
    bind_identity!(
        sqlx::query_scalar(SELECT_EXISTING_SQL),
        scope,
        repo,
        relation,
        generation,
        lines
    )
    .bind(relation.evidence_id.as_str())
    .fetch_optional(conn)
    .await
}

/// The edges at one end of a node, in one generation, that the caller may see for `purpose`.
///
/// # Errors
/// Fails when the database refuses the statement, or `generation` is above `i64::MAX`.
#[allow(clippy::too_many_arguments)] // the scope, the window, what is asked for and where: no part is optional
pub async fn neighbors(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repo: &RepoRef,
    window: &Window,
    purpose: &str,
    generation: u64,
    direction: Direction,
    node: &NodeRef,
) -> Result<Vec<RelationRow>, sqlx::Error> {
    let params = ScopeParams::new(scope, repo, window)?;
    let generation = i64::try_from(generation).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let sql = match direction {
        Direction::From => SQL_OUTGOING,
        Direction::To => SQL_INCOMING,
    };
    bind_scope!(sqlx::query_as::<_, RelationRow>(sql), params)
        .bind(generation)
        .bind(node.kind.as_str())
        .bind(node.id.as_str())
        .bind(purpose)
        .fetch_all(conn)
        .await
}
