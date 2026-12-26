//! Reading evidence: by exact object, by full text, or both.
//!
//! What a caller may see is decided here, in the query, and not by the caller:
//!
//! - the repository must belong to the caller's tenant;
//! - bitemporal: only what was recorded at or before `as_of` and valid at `as_of`
//!   (`valid_to` is exclusive); `as_of` defaults to now;
//! - retention: evidence past `expires_at` is gone, also for a replay;
//! - permission age: a check older than the binding's `max_permission_age_seconds` excludes the
//!   evidence, also for a replay. The result carries the gap [`GAP_PERMISSION_UNVERIFIED`] when
//!   something was excluded for that reason, with no count and no name.
//!
//! The permission rule is the same as `kb_contract::is_permission_stale`: exactly the maximum age
//! is fresh, one second more is stale, a check dated in the future is stale.

use super::evidence::{EvidenceRow, evidence_columns};
use crate::TenantScope;
use kb_contract::{Object, RepoRef, Timestamp};
use sqlx::postgres::PgConnection;
use time::OffsetDateTime;

/// The gap reported when evidence was left out because its permission check is too old.
pub const GAP_PERMISSION_UNVERIFIED: &str = "permission_unverified";

/// The most rows one call returns, whatever `limit` asks for.
pub const MAX_LIMIT: u32 = 500;

/// Predicates shared with the relation queries. Parameters: `$1` tenant, `$2` org, `$3` provider
/// instance, `$4` repository, `$5` as-of time, `$6` now. Tables: `e` evidence, `r` repositories,
/// `b` source_bindings.
macro_rules! scope_where {
    () => {
        "r.tenant_key = $1 AND r.org_key = $2 AND r.provider_instance = $3 AND r.provider_repo_id = $4"
    };
}
macro_rules! window_where {
    () => {
        "e.recorded_at <= $5 AND e.valid_from <= $5 AND (e.valid_to IS NULL OR e.valid_to > $5) \
         AND (e.expires_at IS NULL OR e.expires_at > $6)"
    };
}
macro_rules! stale_expr {
    () => {
        "(e.acl_checked_at > $6 OR e.acl_checked_at + make_interval(secs => b.max_permission_age_seconds) < $6)"
    };
}
pub(crate) use {scope_where, stale_expr, window_where};

/// Binds `$1` to `$6` of the shared predicates.
macro_rules! bind_scope {
    ($query:expr, $params:expr) => {
        $query
            .bind(&$params.tenant)
            .bind(&$params.org)
            .bind(&$params.provider_instance)
            .bind(&$params.repository)
            .bind($params.as_of)
            .bind($params.now)
    };
}
pub(crate) use bind_scope;

/// The values of `$1` to `$6`.
pub(crate) struct ScopeParams {
    pub tenant: String,
    pub org: String,
    pub provider_instance: String,
    pub repository: String,
    pub as_of: OffsetDateTime,
    pub now: OffsetDateTime,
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
        })
    }
}

/// When to look. `as_of` is the replay cutoff; `now` is the time permissions and retention are judged at.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    pub as_of: Option<Timestamp>,
    pub now: Timestamp,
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
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub items: Vec<EvidenceRow>,
    pub gaps: Vec<&'static str>,
}

macro_rules! evidence_query {
    ($columns:expr, $stale:expr, $tail:expr) => {
        concat!(
            "SELECT ", $columns, " FROM evidence e \
             JOIN repositories r ON r.repository_id = e.repository_id \
             JOIN source_bindings b ON b.binding_id = e.binding_id \
             WHERE ", scope_where!(), " AND ", window_where!(), " AND ", $stale, " \
             AND ($7::text[] IS NULL OR (e.object_type, e.native_id, e.revision, e.fragment) IN \
                  (SELECT * FROM unnest($7::text[], $8::text[], $9::text[], $10::text[]))) \
             AND ($11::text IS NULL OR EXISTS (SELECT 1 FROM evidence_search s \
                  WHERE s.evidence_id = e.evidence_id AND s.repository_id = e.repository_id \
                    AND s.tsv @@ websearch_to_tsquery('simple', $11::text))) ",
            $tail
        )
    };
}

const FRESH_SQL: &str = evidence_query!(
    evidence_columns!(),
    concat!("NOT ", stale_expr!()),
    "ORDER BY e.recorded_at DESC, e.evidence_id LIMIT $12"
);
const STALE_SQL: &str = concat!(
    "SELECT EXISTS (",
    evidence_query!("1", stale_expr!(), ""),
    ")"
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

/// Finds the evidence of one repository that the caller may see.
///
/// # Errors
/// Fails when the database refuses the statement or a timestamp is out of range.
pub async fn find(
    scope: &TenantScope,
    conn: &mut PgConnection,
    filter: &Filter<'_>,
) -> Result<Found, sqlx::Error> {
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

    let items = bind_scope!(sqlx::query_as::<_, EvidenceRow>(FRESH_SQL), params)
        .bind(&types)
        .bind(&ids)
        .bind(&revisions)
        .bind(&fragments)
        .bind(filter.text)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;
    let stale_exists: bool = bind_scope!(sqlx::query_scalar(STALE_SQL), params)
        .bind(&types)
        .bind(&ids)
        .bind(&revisions)
        .bind(&fragments)
        .bind(filter.text)
        .fetch_one(conn)
        .await?;
    let gaps = if stale_exists {
        vec![GAP_PERMISSION_UNVERIFIED]
    } else {
        Vec::new()
    };
    Ok(Found { items, gaps })
}
