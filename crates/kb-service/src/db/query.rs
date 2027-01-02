//! Reading evidence: by exact object, by full text, or both.
//!
//! What a caller may see is decided here, in the query, and not by the caller:
//!
//! - the repository must belong to the caller's tenant;
//! - bitemporal: only what was recorded at or before `as_of` and valid at `as_of`
//!   (`valid_to` is exclusive); `as_of` defaults to now;
//! - retention: evidence past `expires_at` is gone, also for a replay;
//! - permission age: a check older than the binding's `max_permission_age_seconds` excludes the
//!   evidence, also for a replay;
//! - revocation: revoked evidence is never returned, whatever `as_of` says (see `revoke`).
//!
//! Permissions are read from `acl_state`, not from the evidence row (see the migration). It holds,
//! per piece of evidence, what all its `acl_checks` rows add up to: the latest check gives the
//! permission age and the ACL version. The sensitivity is the strictest ever recorded, and
//! `valid_to` and `expires_at` are the earliest ever recorded, so a later check can only tighten
//! access. Derived evidence is also at least as strict as every item in its basis, kept by the
//! database (migration 0008). Evidence with no check is not visible.
//!
//! The result carries the gap [`GAP_PERMISSION_UNVERIFIED`] when the repository holds evidence
//! whose permission check is too old. The gap is a fact about the repository, not about the
//! question: it does not look at `text`, `objects` or `as_of`, and has no count and no name.
//! Otherwise a caller could ask "does the stale evidence contain this word" and read the answer
//! from the gap. Retention and validity are the only things it respects: evidence past its `expires_at`
//! is gone, and evidence past its `valid_to` is over, at the time of the call. Neither is reported
//! as anything.
//!
//! The permission rule is the same as `kb_contract::is_permission_stale`: exactly the maximum age
//! is fresh, one second more is stale, a check dated in the future is stale.
//! A write never stores a check dated after the database clock (see `evidence`): a connector whose
//! clock runs a little fast is stored as checked now, so its evidence does not turn stale at once.

use super::evidence::EvidenceRow;
use crate::TenantScope;
use crate::share::SqlRule;
use kb_contract::{CODE_OBJECT_TYPES, Object, Recipient, RepoRef, Timestamp};
use sqlx::postgres::PgConnection;
use time::OffsetDateTime;

/// The gap reported when the repository holds evidence whose permission check is too old.
pub const GAP_PERMISSION_UNVERIFIED: &str = "permission_unverified";

/// The most rows one call returns, whatever `limit` asks for.
pub const MAX_LIMIT: u32 = 500;

/// Predicates shared with the relation queries. Parameters: `$1` tenant, `$2` org, `$3` provider
/// instance, `$4` repository, `$5` as-of time, `$6` now, `$7` the highest `ingest_seq` a pinned
/// query may read (NULL: no limit). Tables: `e` evidence, `r` repositories, `b` source_bindings,
/// `a` the permission state in effect ([`acl_join`]).
macro_rules! scope_where {
    () => {
        "r.tenant_key = $1 AND r.org_key = $2 AND r.provider_instance = $3 AND r.provider_repo_id = $4"
    };
}
/// A pinned query reads no later than its generation's cutoff twice over: the time (`$5` is no
/// later than the cutoff time) and, exactly, the position in the order of writes (`$7`).
macro_rules! window_where {
    () => {
        "e.recorded_at <= $5 AND ($7::bigint IS NULL OR e.ingest_seq <= $7) \
         AND e.valid_from <= $5 AND (a.valid_to IS NULL OR a.valid_to > $5) \
         AND (a.expires_at IS NULL OR a.expires_at > $6)"
    };
}
/// The permission check of `a` is too old at the time in parameter `$now`.
macro_rules! stale_expr {
    ($now:literal) => {
        concat!(
            "(a.acl_checked_at > ",
            $now,
            " OR a.acl_checked_at + make_interval(secs => b.max_permission_age_seconds) < ",
            $now,
            ")"
        )
    };
}
/// Joins `a`: for each piece of evidence `e`, the permission state in effect, kept in `acl_state`
/// when a check is written (see the migration for the rule). No row when the evidence has no
/// check. A level the version does not know, `unknown` included, ranks with `restricted`, so both
/// are treated as the strictest level.
macro_rules! acl_join {
    () => {
        "JOIN acl_state a ON a.evidence_id = e.evidence_id AND a.repository_id = e.repository_id"
    };
}
/// The evidence `e` is not revoked. The one rule every read of evidence applies, whatever the time
/// window: a replay with `as_of` does not bring revoked evidence back.
macro_rules! not_revoked {
    () => {
        "NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = e.evidence_id)"
    };
}
pub(crate) use {acl_join, not_revoked, scope_where, stale_expr, window_where};

/// Binds `$1` to `$7` of the shared predicates.
macro_rules! bind_scope {
    ($query:expr, $params:expr) => {
        $query
            .bind(&$params.tenant)
            .bind(&$params.org)
            .bind(&$params.provider_instance)
            .bind(&$params.repository)
            .bind($params.as_of)
            .bind($params.now)
            .bind($params.max_ingest_seq)
    };
}
pub(crate) use bind_scope;

/// The values of `$1` to `$7`.
pub(crate) struct ScopeParams {
    pub tenant: String,
    pub org: String,
    pub provider_instance: String,
    pub repository: String,
    pub as_of: OffsetDateTime,
    pub now: OffsetDateTime,
    pub max_ingest_seq: Option<i64>,
}

pub(crate) fn to_time(timestamp: Timestamp) -> Result<OffsetDateTime, sqlx::Error> {
    OffsetDateTime::from_unix_timestamp(timestamp.unix())
        .map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

impl ScopeParams {
    pub(crate) fn new(
        scope: &TenantScope,
        repo: &RepoRef,
        window: &Window,
    ) -> Result<Self, sqlx::Error> {
        let now = to_time(window.now)?;
        Ok(Self {
            tenant: scope.tenant_key().to_owned(),
            org: repo.org.as_str().to_owned(),
            provider_instance: repo.provider_instance.as_str().to_owned(),
            repository: repo.repository.as_str().to_owned(),
            as_of: window.as_of.map(to_time).transpose()?.unwrap_or(now),
            now,
            max_ingest_seq: window.max_ingest_seq,
        })
    }
}

/// When to look. `as_of` is the replay cutoff; `now` is the time permissions and retention are judged at.
/// `max_ingest_seq` is set by a query pinned to a snapshot: the `cutoff_seq` of its generation,
/// the exact end of what it may read (see `snapshots::create_building`). `None`: no such limit.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    pub as_of: Option<Timestamp>,
    pub now: Timestamp,
    pub max_ingest_seq: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Filter<'a> {
    pub repo: &'a RepoRef,
    pub window: &'a Window,
    /// Exact identities (type, native ID, revision, fragment). `None` means no restriction;
    /// `Some(&[])` matches nothing.
    pub objects: Option<&'a [Object]>,
    /// Full-text query over indexed evidence. Free text: it is never parsed as SQL or as tsquery syntax.
    pub text: Option<&'a str>,
    /// Only evidence of bindings that list this purpose. Required: a caller cannot forget it.
    pub purpose: &'a str,
    pub limit: u32,
    /// When set, evidence of a code object (commit, file, symbol) is returned only at exactly this
    /// revision; evidence of other objects (issues, tickets) is not affected. A query pinned to a
    /// snapshot sets it to the revision of the snapshot, so the code of another revision never
    /// answers for it. `None` means no restriction.
    pub code_revision: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub items: Vec<EvidenceRow>,
    pub gaps: Vec<&'static str>,
}

/// The columns of [`EvidenceRow`]: what was stored, with the permission fields in effect. The body is
/// not among them (see [`excerpt`]); `has_body` says whether there is one.
macro_rules! effective_columns {
    () => {
        "e.evidence_id, e.repository_id, e.binding_id, b.binding_key, e.source_provider, \
         e.source_instance, b.external_model, b.model_regions, e.object_type, e.native_id, e.revision, \
         e.fragment, e.locator, e.content_digest, NULL::text AS body, \
         (e.body IS NOT NULL AND e.body <> '') AS has_body, e.retrieved_at, e.event_time, e.recorded_at, \
         e.valid_from, a.valid_to, a.sensitivity, a.acl_version, a.acl_checked_at, e.policy_epoch, \
         e.retention_policy, a.expires_at, e.derivation"
    };
}

const FRESH_SQL: &str = concat!(
    "SELECT ",
    effective_columns!(),
    " FROM evidence e \
     JOIN repositories r ON r.repository_id = e.repository_id \
     JOIN source_bindings b ON b.binding_id = e.binding_id ",
    acl_join!(),
    " WHERE ",
    scope_where!(),
    " AND ",
    window_where!(),
    " AND ",
    not_revoked!(),
    " AND NOT ",
    stale_expr!("$6"),
    " AND $8 = ANY(b.purposes) \
     AND ($9::text[] IS NULL OR (e.object_type, e.native_id, e.revision, e.fragment) IN \
          (SELECT * FROM unnest($9::text[], $10::text[], $11::text[], $12::text[]))) \
     AND ($13::text IS NULL OR EXISTS (SELECT 1 FROM evidence_search s \
          WHERE s.evidence_id = e.evidence_id AND s.repository_id = e.repository_id \
            AND s.tsv @@ websearch_to_tsquery('simple', $13::text))) \
     AND ($15::text IS NULL OR e.object_type <> ALL($16::text[]) OR e.revision = $15) \
     ORDER BY e.recorded_at DESC, e.evidence_id LIMIT $14"
);

/// Whether the repository holds retained evidence, valid at `now`, with a stale check. Evidence
/// whose `valid_from` is still ahead, or whose (earliest) `valid_to` has passed, is not a gap: it
/// can not be visible now, whatever its check says. Parameters: `$1` to `$4`
/// the repository, `$5` now, `$6` the purpose, `$7` the pinned code revision and `$8` the code
/// object types, as in [`FRESH_SQL`]: code evidence at another revision than the pin can never be
/// returned, so it is not a gap either. Nothing else the caller chose goes in: no text, no
/// objects, no as-of time. The purpose is there so a binding made for another purpose is not a gap.
const STALE_SQL: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM evidence e \
     JOIN repositories r ON r.repository_id = e.repository_id \
     JOIN source_bindings b ON b.binding_id = e.binding_id ",
    acl_join!(),
    " WHERE ",
    scope_where!(),
    " AND $6 = ANY(b.purposes) AND e.valid_from <= $5 AND (a.expires_at IS NULL OR a.expires_at > $5) \
     AND (a.valid_to IS NULL OR a.valid_to > $5) AND ",
    not_revoked!(),
    " AND ",
    stale_expr!("$5"),
    " AND ($7::text IS NULL OR e.object_type <> ALL($8::text[]) OR e.revision = $7))"
);

struct ObjectColumns {
    types: Vec<String>,
    native_ids: Vec<String>,
    revisions: Vec<String>,
    fragments: Vec<String>,
}

fn object_columns(objects: &[Object]) -> ObjectColumns {
    let text = |f: fn(&Object) -> &str| objects.iter().map(|o| f(o).to_owned()).collect();
    ObjectColumns {
        types: text(|o| o.object_type.as_str()),
        native_ids: text(|o| o.native_id.as_str()),
        revisions: text(|o| o.revision.as_str()),
        fragments: text(|o| o.fragment.as_ref().map_or("", |f| f.as_str())),
    }
}

/// The rows of [`find`]: the evidence of one repository that the caller may see.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn find_rows(
    scope: &TenantScope,
    conn: &mut PgConnection,
    filter: &Filter<'_>,
) -> Result<Vec<EvidenceRow>, sqlx::Error> {
    let params = ScopeParams::new(scope, filter.repo, filter.window)?;
    let objects = filter.objects.map(object_columns);
    let (types, ids, revisions, fragments) = objects.map_or((None, None, None, None), |o| {
        (
            Some(o.types),
            Some(o.native_ids),
            Some(o.revisions),
            Some(o.fragments),
        )
    });
    let limit = i64::from(filter.limit.min(MAX_LIMIT));
    bind_scope!(sqlx::query_as::<_, EvidenceRow>(FRESH_SQL), params)
        .bind(filter.purpose)
        .bind(&types)
        .bind(&ids)
        .bind(&revisions)
        .bind(&fragments)
        .bind(filter.text)
        .bind(limit)
        .bind(filter.code_revision)
        .bind(CODE_OBJECT_TYPES.as_slice())
        .fetch_all(conn)
        .await
}

/// The gaps of [`find`]: [`GAP_PERMISSION_UNVERIFIED`] when the repository holds evidence whose
/// permission check is too old. A separate statement, so a caller with a time budget can limit each
/// statement on its own.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn find_gaps(
    scope: &TenantScope,
    conn: &mut PgConnection,
    filter: &Filter<'_>,
) -> Result<Vec<&'static str>, sqlx::Error> {
    let params = ScopeParams::new(scope, filter.repo, filter.window)?;
    let stale_exists: bool = sqlx::query_scalar(STALE_SQL)
        .bind(&params.tenant)
        .bind(&params.org)
        .bind(&params.provider_instance)
        .bind(&params.repository)
        .bind(params.now)
        .bind(filter.purpose)
        .bind(filter.code_revision)
        .bind(CODE_OBJECT_TYPES.as_slice())
        .fetch_one(conn)
        .await?;
    Ok(if stale_exists {
        vec![GAP_PERMISSION_UNVERIFIED]
    } else {
        Vec::new()
    })
}

/// Finds the evidence of one repository that the caller may see, and the gaps.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn find(
    scope: &TenantScope,
    conn: &mut PgConnection,
    filter: &Filter<'_>,
) -> Result<Found, sqlx::Error> {
    let items = find_rows(scope, conn, filter).await?;
    let gaps = find_gaps(scope, conn, filter).await?;
    Ok(Found { items, gaps })
}

/// The most neighbor evidence one query shows, whatever `limit` asks for.
pub const MAX_RELATED: u32 = 50;

/// The most outgoing-edge evidence one query follows. Only evidence that passes the sharing rules
/// for the recipients counts; a node with more such edges follows the first ones by evidence ID and
/// the answer says `relations_truncated`.
pub const MAX_EDGE_EVIDENCE: usize = 1000;

/// The edges of one generation that touch a requested node at the end `$end_kind`/`$end_id`, as
/// far as the reader may use them: the evidence the edge cites (`e`) passes every rule of
/// [`FRESH_SQL`] (tenant, window, retention, permission age, revocation, purpose), the same as
/// the evidence a query returns. An edge is visible only when its own evidence is, whichever end
/// the node is. It also gives the settings the sharing rules decide with. Parameters as in
/// [`RELATED_SQL`]. The hash next to each equality is what
/// `relations_from_idx` and `relations_to_idx` hold.
macro_rules! visible_edges {
    ($end_kind:literal, $end_id:literal) => {
        concat!(
            "SELECT rel.evidence_id, rel.from_kind, rel.from_id, rel.to_kind, rel.to_id, \
                    a.sensitivity, b.external_model, b.model_regions \
             FROM unnest($11::text[], $12::text[]) AS n(kind, id) \
             JOIN relations rel ON rel.generation = $10 \
              AND hashtextextended(rel.", $end_kind, ", hashtextextended(rel.", $end_id, ", 0)) \
                  = hashtextextended(n.kind, hashtextextended(n.id, 0)) \
              AND rel.", $end_kind, " = n.kind AND rel.", $end_id, " = n.id \
             JOIN evidence e ON e.evidence_id = rel.evidence_id AND e.repository_id = rel.repository_id \
             JOIN repositories r ON r.repository_id = rel.repository_id \
             JOIN source_bindings b ON b.binding_id = e.binding_id ",
            acl_join!(),
            " WHERE ", scope_where!(), " AND ", window_where!(), " AND ", not_revoked!(),
            " AND NOT ", stale_expr!("$6"), " AND $8 = ANY(b.purposes)"
        )
    };
}

/// The evidence one hop from the requested nodes in a generation. For an edge that starts at a
/// requested node, the evidence of the node it points to (type and native ID as the node's kind and
/// ID; a code node only at the revision of the generation, see `$14`); for an edge that ends at
/// one, the evidence that cites the edge. Both kinds of edge come from [`visible_edges`], so an
/// edge counts only when its own evidence may be read, and the evidence found through it is read
/// with the same rules as [`FRESH_SQL`] again. Parameters: `$1` to `$7` as in [`scope_where`] and [`window_where`], `$8`
/// the purpose, `$9` evidence to leave out, `$10` the generation, `$11` and `$12` the kinds and IDs
/// of the nodes, `$13` the limit, `$14` the revision the generation was built for, `$15` the code
/// object types, `$16` the evidence of the outgoing edges that may be followed (see
/// [`EDGE_SETTINGS_SQL`]). Each row also says through which edge evidence an outgoing neighbor was
/// found (`via`, empty when the row cites an edge itself), so the caller can check that evidence
/// again.
///
/// The edge lookups name the repository by the scope condition (through `r`) and refer to nothing
/// of the outer query, so each runs once and the planner can start from the indexes. A subquery
/// that referred to the outer repository row would run once per visible evidence row.
const RELATED_SQL: &str = concat!(
    "WITH citing AS (",
    visible_edges!("to_kind", "to_id"),
    "), pointed_to AS (",
    visible_edges!("from_kind", "from_id"),
    "), reached AS ( \
        SELECT evidence_id, NULL::text AS via FROM citing \
        UNION ALL \
        SELECT e.evidence_id, p.evidence_id FROM pointed_to p \
        JOIN repositories r ON ",
    scope_where!(),
    " JOIN evidence e ON e.repository_id = r.repository_id \
         AND e.object_type = p.to_kind AND e.native_id = p.to_id \
         AND (e.object_type <> ALL($15::text[]) OR e.revision = $14) \
         WHERE p.evidence_id = ANY($16::text[]) \
     ), neighbor AS ( \
        SELECT evidence_id, \
               CASE WHEN bool_or(via IS NULL) THEN ARRAY[]::text[] \
                    ELSE array_agg(DISTINCT via) END AS via \
        FROM reached GROUP BY evidence_id \
     ) \
     SELECT ",
    effective_columns!(),
    ", nb.via FROM neighbor nb \
     JOIN evidence e ON e.evidence_id = nb.evidence_id \
     JOIN repositories r ON r.repository_id = e.repository_id \
     JOIN source_bindings b ON b.binding_id = e.binding_id ",
    acl_join!(),
    " WHERE ",
    scope_where!(),
    " AND ",
    window_where!(),
    " AND ",
    not_revoked!(),
    " AND NOT ",
    stale_expr!("$6"),
    " AND $8 = ANY(b.purposes) AND NOT (e.evidence_id = ANY($9::text[])) \
     ORDER BY e.evidence_id LIMIT $13"
);

/// `share::shareable` as a SQL condition over the settings of a piece of evidence, with the values
/// of a [`SqlRule`] as parameters: the sensitivities, whether every recipient is a person, whether
/// models are possible and their regions. The parity test keeps it the same as the Rust rule.
macro_rules! shareable_where {
    ($sensitivity:expr, $external:expr, $regions:expr, $levels:literal, $persons:literal, $models:literal, $model_regions:literal) => {
        concat!(
            "(",
            $sensitivity,
            " = ANY(",
            $levels,
            "::text[]) AND (",
            $persons,
            "::boolean OR (",
            $models,
            "::boolean AND ",
            $external,
            " AND ",
            $model_regions,
            "::text[] <@ ",
            $regions,
            ")))"
        )
    };
}

/// The sharing settings of the evidence of the outgoing edges of the requested nodes that may be
/// shared with the recipients, from the same [`visible_edges`] as [`RELATED_SQL`], the first `$13`
/// by evidence ID. The sharing rule is applied before the limit, so the bound counts only evidence
/// the recipients may be told about. Parameters as in [`RELATED_SQL`] up to `$12`, then `$14` to
/// `$17` the values of a [`SqlRule`].
const EDGE_SETTINGS_SQL: &str = concat!(
    "WITH pointed_to AS (",
    visible_edges!("from_kind", "from_id"),
    ") SELECT DISTINCT evidence_id FROM pointed_to WHERE ",
    shareable_where!(
        "sensitivity",
        "external_model",
        "model_regions",
        "$14",
        "$15",
        "$16",
        "$17"
    ),
    " ORDER BY evidence_id LIMIT $13"
);

/// Decides [`crate::share::shareable`] in the database with the same predicate the edge read uses, for the parity
/// test. Not used by the service.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn shareable_in_sql(
    conn: &mut PgConnection,
    sensitivity: &str,
    external_model: bool,
    model_regions: &[String],
    recipients: &[Recipient],
) -> Result<bool, sqlx::Error> {
    let rule = SqlRule::for_recipients(recipients);
    sqlx::query_scalar(concat!(
        "SELECT ",
        shareable_where!(
            "$1::text",
            "$2::boolean",
            "$3::text[]",
            "$4",
            "$5",
            "$6",
            "$7"
        )
    ))
    .bind(sensitivity)
    .bind(external_model)
    .bind(model_regions)
    .bind(&rule.sensitivities)
    .bind(rule.every_recipient_is_a_person)
    .bind(rule.models_possible)
    .bind(&rule.model_regions)
    .fetch_one(conn)
    .await
}

/// A generation of a repository's snapshots, as the neighbor read needs it.
#[derive(Debug, Clone, Copy)]
pub struct Generation<'a> {
    pub number: i64,
    /// The revision it was built for: code evidence found through an edge must be at it.
    pub git_sha: &'a str,
}

/// What [`find_related_rows`] looks around: the caller chooses which objects are nodes of the
/// generation (see the handler: a code object at another revision is not).
#[derive(Debug, Clone, Copy)]
pub struct Neighborhood<'a> {
    pub nodes: &'a [Object],
    pub generation: Generation<'a>,
    /// What was found directly, left out.
    pub exclude: &'a [String],
    /// Who the answer is for: the evidence of an outgoing edge must be shareable with all of them.
    /// With none, no outgoing edge is followed and none is read.
    pub recipients: &'a [Recipient],
    /// How many shareable outgoing edges' evidence to follow (see [`MAX_EDGE_EVIDENCE`]).
    pub max_edge_evidence: usize,
}

/// A neighbor, and the evidence of the outgoing edges it was found through.
#[derive(Debug, sqlx::FromRow)]
pub struct RelatedRow {
    #[sqlx(flatten)]
    pub row: EvidenceRow,
    /// Empty when the row cites an edge itself. Otherwise the edge evidence that carried it, which
    /// must pass the second check too before the row is shared.
    pub via: Vec<String>,
}

/// What [`find_related_rows`] found.
#[derive(Debug)]
pub struct Related {
    pub rows: Vec<RelatedRow>,
    /// More outgoing-edge evidence than the bound: only the first was followed.
    pub edges_truncated: bool,
}

/// The evidence of the outgoing edges that may be followed: those shareable with every recipient,
/// chosen in SQL so the bound counts only them. Reads nothing when there is no recipient. The
/// second result says the bound cut some off.
async fn followable_edges(
    conn: &mut PgConnection,
    params: &ScopeParams,
    filter: &Filter<'_>,
    around: &Neighborhood<'_>,
    ends: (&[&str], &[&str]),
) -> Result<(Vec<String>, bool), sqlx::Error> {
    if around.recipients.is_empty() {
        return Ok((Vec::new(), false));
    }
    let bound = i64::try_from(around.max_edge_evidence).unwrap_or(i64::MAX);
    let rule = SqlRule::for_recipients(around.recipients);
    let mut followable: Vec<String> = bind_scope!(sqlx::query_scalar(EDGE_SETTINGS_SQL), params)
        .bind(filter.purpose)
        .bind(around.exclude)
        .bind(around.generation.number)
        .bind(ends.0)
        .bind(ends.1)
        .bind(bound.saturating_add(1))
        .bind(&rule.sensitivities)
        .bind(rule.every_recipient_is_a_person)
        .bind(rule.models_possible)
        .bind(&rule.model_regions)
        .fetch_all(conn)
        .await?;
    let cut = followable.len() > around.max_edge_evidence;
    followable.truncate(around.max_edge_evidence);
    Ok((followable, cut))
}

/// The evidence one hop from the nodes of `around`, at most `limit` rows, ordered by evidence ID.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn find_related_rows(
    scope: &TenantScope,
    conn: &mut PgConnection,
    filter: &Filter<'_>,
    around: &Neighborhood<'_>,
    limit: u32,
) -> Result<Related, sqlx::Error> {
    if around.nodes.is_empty() || limit == 0 {
        return Ok(Related {
            rows: Vec::new(),
            edges_truncated: false,
        });
    }
    let params = ScopeParams::new(scope, filter.repo, filter.window)?;
    let kinds: Vec<&str> = around
        .nodes
        .iter()
        .map(|o| o.object_type.as_str())
        .collect();
    let ids: Vec<&str> = around.nodes.iter().map(|o| o.native_id.as_str()).collect();
    let (followable, edges_truncated) =
        followable_edges(&mut *conn, &params, filter, around, (&kinds, &ids)).await?;
    let rows = bind_scope!(sqlx::query_as::<_, RelatedRow>(RELATED_SQL), params)
        .bind(filter.purpose)
        .bind(around.exclude)
        .bind(around.generation.number)
        .bind(&kinds)
        .bind(&ids)
        .bind(i64::from(limit))
        .bind(around.generation.git_sha)
        .bind(CODE_OBJECT_TYPES.as_slice())
        .bind(&followable)
        .fetch_all(conn)
        .await?;
    Ok(Related {
        rows,
        edges_truncated,
    })
}

const RECHECK_SQL: &str = concat!(
    "SELECT e.evidence_id, a.sensitivity, b.external_model, b.model_regions FROM evidence e \
     JOIN repositories r ON r.repository_id = e.repository_id \
     JOIN source_bindings b ON b.binding_id = e.binding_id ",
    acl_join!(),
    " WHERE ",
    scope_where!(),
    " AND ",
    window_where!(),
    " AND ",
    not_revoked!(),
    " AND NOT ",
    stale_expr!("$6"),
    " AND $8 = ANY(b.purposes) AND e.evidence_id = ANY($9::text[])"
);

/// What the second check read for a piece of evidence that is still allowed: the binding's
/// recipient settings as they are now, not as the first read saw them.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Rechecked {
    pub evidence_id: String,
    /// The sensitivity in effect now: the strictest ever recorded.
    pub sensitivity: String,
    pub external_model: bool,
    pub model_regions: Vec<String>,
}

/// Keeps the rows that passed [`recheck`], in their order, and gives each the recipient settings the
/// recheck read. A share must decide with these, so a binding closed to models since the first
/// read is honoured.
#[must_use]
pub fn apply_recheck(rows: Vec<EvidenceRow>, checked: Vec<Rechecked>) -> Vec<EvidenceRow> {
    let by_id: std::collections::HashMap<String, Rechecked> = checked
        .into_iter()
        .map(|c| (c.evidence_id.clone(), c))
        .collect();
    rows.into_iter()
        .filter_map(|mut row| {
            let current = by_id.get(&row.evidence_id)?;
            row.sensitivity.clone_from(&current.sensitivity);
            row.external_model = current.external_model;
            row.model_regions.clone_from(&current.model_regions);
            Some(row)
        })
        .collect()
}

/// The second permission check, run just before a result is shared: which of `evidence_ids` the
/// caller may still see at `window.now`, with the binding's current recipient settings. It reads the permission state again, so a check that
/// aged out, a retention that ended or a validity that closed since [`find`] returns false here.
/// The rules and the tenant, repository and purpose conditions are those of [`find`]; a row it
/// does not return must not be shared.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn recheck(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repo: &RepoRef,
    window: &Window,
    purpose: &str,
    evidence_ids: &[String],
) -> Result<Vec<Rechecked>, sqlx::Error> {
    let params = ScopeParams::new(scope, repo, window)?;
    bind_scope!(sqlx::query_as(RECHECK_SQL), params)
        .bind(purpose)
        .bind(evidence_ids)
        .fetch_all(conn)
        .await
}

/// The repository of `repo` in the caller's tenant, if there is one. The tenant is part of the
/// condition: another tenant's repository of the same name is not found.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn repository_id(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repo: &RepoRef,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.repository_id FROM repositories r WHERE r.tenant_key = $1 AND r.org_key = $2 \
         AND r.provider_instance = $3 AND r.provider_repo_id = $4",
    )
    .bind(scope.tenant_key())
    .bind(repo.org.as_str())
    .bind(repo.provider_instance.as_str())
    .bind(repo.repository.as_str())
    .fetch_optional(conn)
    .await
}

/// The database clock, cut to the second like `recorded_at`. Reads and writes share this clock, so
/// a reader never asks "as of" a moment before the database wrote something it already stored.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn database_now(conn: &mut PgConnection) -> Result<Timestamp, sqlx::Error> {
    let seconds: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
            .fetch_one(conn)
            .await?;
    Ok(Timestamp::from_unix(seconds))
}

/// Whether `as_of` is later than `now`. A replay can only look at the past: a cutoff in the
/// future would answer with whatever is written next.
#[must_use]
pub fn as_of_is_future(as_of: Timestamp, now: Timestamp) -> bool {
    as_of > now
}

/// The first `max_chars` characters of one piece of evidence's body, cut in the database so a long
/// body never travels. `None` when the evidence is not in the caller's tenant, has no body, or is
/// revoked (its body may still be stored until the purge runs). The
/// caller has already decided that this evidence may be shared: this applies the tenant, nothing else.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn excerpt(
    scope: &TenantScope,
    conn: &mut PgConnection,
    evidence_id: &str,
    max_chars: usize,
) -> Result<Option<String>, sqlx::Error> {
    let max = i32::try_from(max_chars).unwrap_or(i32::MAX);
    let body: Option<Option<String>> = sqlx::query_scalar(
        "SELECT left(e.body, $3) FROM evidence e JOIN repositories r ON r.repository_id = e.repository_id \
         WHERE r.tenant_key = $1 AND e.evidence_id = $2 \
           AND NOT EXISTS (SELECT 1 FROM revoked_evidence rv WHERE rv.evidence_id = e.evidence_id)",
    )
    .bind(scope.tenant_key())
    .bind(evidence_id)
    .bind(max)
    .fetch_optional(conn)
    .await?;
    Ok(body.flatten())
}

/// The number of revocations of the repository so far, or `None` when the repository is not in the
/// caller's tenant.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn policy_epoch(
    scope: &TenantScope,
    conn: &mut PgConnection,
    repository_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.policy_epoch FROM repositories r WHERE r.tenant_key = $1 AND r.repository_id = $2",
    )
    .bind(scope.tenant_key())
    .bind(repository_id)
    .fetch_optional(conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_cutoff_strictly_after_now_is_in_the_future() {
        let now = Timestamp::from_unix(1_000);
        assert!(!as_of_is_future(Timestamp::from_unix(999), now));
        assert!(!as_of_is_future(Timestamp::from_unix(1_000), now));
        assert!(as_of_is_future(Timestamp::from_unix(1_001), now));
    }
}
