//! Relation candidates: the edges a connector sends with an item.
//!
//! They are stored once, with a new piece of evidence, in the same transaction and under the same
//! repository lock (see `evidence::write_batch`). An item that is already stored is never given
//! candidates later, and a resend must carry the same claims (compared as a set: order and
//! repeats do not matter). The target of an edge is text. It may name a node of another
//! repository, and nothing here looks it up.

use super::evidence::WriteError;
use kb_contract::{RelationClaim, Resolution};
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
        }
    }
}

/// The distinct edges of the claims, in a fixed order.
fn distinct(claims: &[RelationClaim]) -> Result<BTreeSet<Edge<'_>>, WriteError> {
    claims.iter().map(Edge::of_claim).collect()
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
    }
}

/// Stores the distinct claims of a new piece of evidence, one statement for all of them.
///
/// The caller holds the repository lock and has written the evidence row in this transaction.
pub(super) async fn insert(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
    claims: &[RelationClaim],
) -> Result<(), WriteError> {
    let edges = distinct(claims)?;
    if edges.is_empty() {
        return Ok(());
    }
    let mut columns = Columns::default();
    edges.iter().for_each(|edge| columns.push(edge));
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             path, line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT $1, t.from_kind, t.from_id, t.to_kind, t.to_id, t.rel_type, t.path, t.line_start, \
             t.line_end, t.revision, t.resolution, t.confidence, $13 \
         FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[], \
             $8::int4[], $9::int4[], $10::text[], $11::text[], $12::float8[]) \
             AS t(from_kind, from_id, to_kind, to_id, rel_type, path, line_start, line_end, \
                  revision, resolution, confidence)",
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
    .bind(evidence_id)
    .execute(conn)
    .await?;
    Ok(())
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
}

/// Whether the candidates of the evidence are exactly the distinct claims. Revoked evidence has
/// no visible candidates (and gets none when it is written revoked), so there is nothing to
/// differ from and the answer is yes. The caller holds the repository lock.
pub(super) async fn same_as_stored(
    conn: &mut PgConnection,
    repository_id: i64,
    evidence_id: &str,
    claims: &[RelationClaim],
) -> Result<bool, WriteError> {
    let wanted = distinct(claims)?;
    let revoked: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM revoked_evidence WHERE evidence_id = $1)")
            .bind(evidence_id)
            .fetch_one(&mut *conn)
            .await?;
    if revoked {
        return Ok(true);
    }
    let rows: Vec<StoredEdge> = sqlx::query_as(
        "SELECT c.from_kind, c.from_id, c.to_kind, c.to_id, c.rel_type, c.path, c.line_start, \
             c.line_end, c.revision, c.resolution, c.confidence \
         FROM relation_candidates c \
         WHERE c.evidence_id = $1 AND c.repository_id = $2",
    )
    .bind(evidence_id)
    .bind(repository_id)
    .fetch_all(conn)
    .await?;
    let stored: BTreeSet<Edge<'_>> = rows.iter().map(Edge::of_row).collect();
    Ok(stored == wanted)
}
