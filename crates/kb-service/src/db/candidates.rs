//! Relation candidates: the edges a connector sends with an item.
//!
//! The claims of an item are a claim set of its evidence. A new item stores its claims as set 1.
//! When the same unchanged item comes again with other claims, they are appended as the next set
//! and become the newest; the older sets stay (nothing is updated), and a resend with the same
//! claims as the newest set writes nothing. Sets are compared as sets of edges: order and repeats
//! do not matter. All of it happens in the transaction of the write, under the repository lock.
//! The target of an edge is text. It may name a node of another repository, and nothing here
//! looks it up.

use super::evidence::WriteError;
use kb_contract::{RelationClaim, RelationMethod, Resolution};
use sqlx::postgres::PgConnection;
use std::collections::BTreeSet;

/// One edge in the form it is stored and compared in. `confidence` is the bit pattern of the
/// value with `-0.0` made `0.0`: a float has no total order, and the database holds both zeros
/// as equal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Edge<'a> {
    from_kind: &'a str,
    from_id: &'a str,
    to_kind: &'a str,
    to_id: &'a str,
    rel_type: &'a str,
    // The location of the edge, or none for a claim about a non-code object.
    path: Option<&'a str>,
    line_start: Option<i32>,
    line_end: Option<i32>,
    revision: Option<&'a str>,
    resolution: &'a str,
    confidence: u64,
    // How the edge was detected. Part of what a claim set is compared by: a connector that sends
    // the same edges with other methods has changed its claims. Not part of a relation's identity.
    method: Option<&'a str>,
}

const fn resolution_text(resolution: Resolution) -> &'static str {
    match resolution {
        Resolution::Resolved => "resolved",
        Resolution::Inferred => "inferred",
        Resolution::Unknown => "unknown",
    }
}

fn line(number: u32) -> Result<i32, WriteError> {
    i32::try_from(number).map_err(|_| WriteError::Invalid("line number out of range"))
}

impl<'a> Edge<'a> {
    fn of_claim(claim: &'a RelationClaim) -> Result<Self, WriteError> {
        let location = claim.location.as_ref();
        Ok(Self {
            from_kind: claim.from.kind.as_str(),
            from_id: claim.from.id.as_str(),
            to_kind: claim.to.kind.as_str(),
            to_id: claim.to.id.as_str(),
            rel_type: claim.relation_type.as_str(),
            path: location.map(|l| l.path.as_str()),
            line_start: location.map(|l| line(l.line_start.get())).transpose()?,
            line_end: location.map(|l| line(l.line_end.get())).transpose()?,
            revision: location.map(|l| l.revision.as_str()),
            resolution: resolution_text(claim.resolution),
            confidence: (claim.confidence + 0.0).to_bits(),
            method: claim.method.as_ref().map(RelationMethod::as_str),
        })
    }

    fn of_row(row: &'a StoredEdge) -> Self {
        Self {
            from_kind: &row.from_kind,
            from_id: &row.from_id,
            to_kind: &row.to_kind,
            to_id: &row.to_id,
            rel_type: &row.rel_type,
            path: row.path.as_deref(),
            line_start: row.line_start,
            line_end: row.line_end,
            revision: row.revision.as_deref(),
            resolution: &row.resolution,
            confidence: (row.confidence + 0.0).to_bits(),
            method: row.method.as_deref(),
        }
    }
}

/// The distinct edges of the claims of one item, in a fixed order, checked for what the database
/// can hold (a line number is an `int4`). Build it first thing for an item, so an item that
/// can not be stored is refused whatever else is true of its evidence.
pub(super) struct Claims<'a>(BTreeSet<Edge<'a>>);

impl<'a> Claims<'a> {
    pub(super) fn new(claims: &'a [RelationClaim]) -> Result<Self, WriteError> {
        claims
            .iter()
            .map(Edge::of_claim)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

/// The columns of an `INSERT`, one list per column, for `unnest`.
#[derive(Default)]
struct Columns<'a> {
    from_kind: Vec<&'a str>,
    from_id: Vec<&'a str>,
    to_kind: Vec<&'a str>,
    to_id: Vec<&'a str>,
    rel_type: Vec<&'a str>,
    path: Vec<Option<&'a str>>,
    line_start: Vec<Option<i32>>,
    line_end: Vec<Option<i32>>,
    revision: Vec<Option<&'a str>>,
    resolution: Vec<&'a str>,
    confidence: Vec<f64>,
    method: Vec<Option<&'a str>>,
}

impl<'a> Columns<'a> {
    fn push(&mut self, edge: &Edge<'a>) {
        self.from_kind.push(edge.from_kind);
        self.from_id.push(edge.from_id);
        self.to_kind.push(edge.to_kind);
        self.to_id.push(edge.to_id);
        self.rel_type.push(edge.rel_type);
        self.path.push(edge.path);
        self.line_start.push(edge.line_start);
        self.line_end.push(edge.line_end);
        self.revision.push(edge.revision);
        self.resolution.push(edge.resolution);
        self.confidence.push(f64::from_bits(edge.confidence));
        self.method.push(edge.method);
    }
}

/// Stores `claims` as set `number` of the evidence: the set row, then one row per distinct claim.
// The row takes its `ingest_seq` from the column default. A snapshot's exact cutoff (migration
// 0010) holds only if the caller holds the repository's shared lock (`lock_repository`); the
// database does not enforce it, so every new insert into `claim_sets` must keep to it.
async fn insert_set(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
    number: i32,
    claims: &Claims<'_>,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, $3)",
    )
    .bind(evidence_id)
    .bind(repository_id)
    .bind(number)
    .execute(&mut *conn)
    .await?;
    if claims.0.is_empty() {
        return Ok(());
    }
    let mut columns = Columns::default();
    claims.0.iter().for_each(|edge| columns.push(edge));
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             path, line_start, line_end, revision, resolution, confidence, method, evidence_id, \
             claim_set) \
         SELECT $1, t.from_kind, t.from_id, t.to_kind, t.to_id, t.rel_type, t.path, t.line_start, \
             t.line_end, t.revision, t.resolution, t.confidence, t.method, $14, $15 \
         FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[], \
             $8::int4[], $9::int4[], $10::text[], $11::text[], $12::float8[], $13::text[]) \
             AS t(from_kind, from_id, to_kind, to_id, rel_type, path, line_start, line_end, \
                  revision, resolution, confidence, method)",
    )
    .bind(repository_id)
    .bind(&columns.from_kind)
    .bind(&columns.from_id)
    .bind(&columns.to_kind)
    .bind(&columns.to_id)
    .bind(&columns.rel_type)
    .bind(&columns.path)
    .bind(&columns.line_start)
    .bind(&columns.line_end)
    .bind(&columns.revision)
    .bind(&columns.resolution)
    .bind(&columns.confidence)
    .bind(&columns.method)
    .bind(evidence_id)
    .bind(number)
    .execute(conn)
    .await?;
    Ok(())
}

/// Stores the claims of a new piece of evidence as its set 1. Nothing for an empty list: evidence
/// without a set reads as one with an empty set.
///
/// The caller holds the repository lock and has written the evidence row in this transaction.
pub(super) async fn first_set(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
    claims: &Claims<'_>,
) -> Result<(), WriteError> {
    if claims.0.is_empty() {
        return Ok(());
    }
    insert_set(conn, repository_id, evidence_id, 1, claims).await
}

#[derive(sqlx::FromRow)]
struct StoredEdge {
    from_kind: String,
    from_id: String,
    to_kind: String,
    to_id: String,
    rel_type: String,
    path: Option<String>,
    line_start: Option<i32>,
    line_end: Option<i32>,
    revision: Option<String>,
    resolution: String,
    confidence: f64,
    method: Option<String>,
}

/// The newest set of the evidence: its number (0 when there is none) and its edges.
async fn newest_set(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
) -> Result<(i32, Vec<StoredEdge>), WriteError> {
    let number: i32 = sqlx::query_scalar(
        "SELECT coalesce(max(claim_set), 0) FROM claim_sets WHERE evidence_id = $1 AND repository_id = $2",
    )
    .bind(evidence_id)
    .bind(repository_id)
    .fetch_one(&mut *conn)
    .await?;
    let rows = sqlx::query_as(
        "SELECT c.from_kind, c.from_id, c.to_kind, c.to_id, c.rel_type, c.path, c.line_start, \
             c.line_end, c.revision, c.resolution, c.confidence, \
             c.method \
         FROM relation_candidates c \
         WHERE c.evidence_id = $1 AND c.repository_id = $2 AND c.claim_set = $3",
    )
    .bind(evidence_id)
    .bind(repository_id)
    .bind(number)
    .fetch_all(conn)
    .await?;
    Ok((number, rows))
}

/// Appends `claims` as the next set of known evidence when they differ from its newest set.
/// Revoked evidence gets nothing: it has no visible candidates (and none when it was written
/// revoked). The caller holds the repository lock.
///
/// Two requests may send the same evidence at once. They take turns on a lock of the evidence
/// that lasts to the end of the transaction, so each reads the newest set the other committed
/// and the numbers are distinct and follow the commit order.
pub(super) async fn append_if_changed(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
    claims: &Claims<'_>,
) -> Result<(), WriteError> {
    let revoked: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM revoked_evidence WHERE evidence_id = $1)")
            .bind(evidence_id)
            .fetch_one(&mut *conn)
            .await?;
    if revoked {
        return Ok(());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.claims:' || $1, 0))")
        .bind(evidence_id)
        .execute(&mut *conn)
        .await?;
    // A statement of its own after the lock: it sees what the lock waited for.
    let (number, rows) = newest_set(conn, repository_id, evidence_id).await?;
    let stored: BTreeSet<Edge<'_>> = rows.iter().map(Edge::of_row).collect();
    if stored == claims.0 {
        return Ok(());
    }
    let next = number
        .checked_add(1)
        .ok_or(WriteError::Invalid("too many claim sets"))?;
    insert_set(conn, repository_id, evidence_id, next, claims).await
}
