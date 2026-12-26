//! `POST /v1/query`.
//!
//! Permission is checked twice: before retrieval (tenant, repository, purpose and audience here,
//! then the time, retention and permission-age rules inside the SQL of `db::query::find_rows`) and
//! again just before sharing (`db::query::recheck`, then the sensitivity and recipient rules in
//! `share`). An answer only ever loses items between the two checks. A revocation that commits
//! between the first read and the end of the excerpt reads drops every item and gives the gap
//! `policy_changed` (see `read_guarded`).
//!
//! One deadline covers the whole request: waiting for a connection, authentication, authorization
//! and both reads. It starts when the handler starts. See [`Budget`].
//!
//! What a deadline means depends on how far the request got. Once the caller is authenticated and
//! authorized, running out of time (or of connections) gives an empty answer with the gap
//! `deadline_exceeded`. Before that point the service does not yet know who is asking or whether
//! they may, so it never answers 200 and never 401 (a valid token must not look invalid): it is
//! `503` with `Retry-After: 1`. The body counts too: it is read for at most the shorter of
//! `BODY_READ_TIMEOUT` and the service's query cap (a slower client gets `408`), and a body that
//! arrives after the request's own `deadline_ms` is the same `503`, before any database work.

use super::error::internal;
use super::{ApiError, AppState, QUERY_BODY_LIMIT, authorization, decode_request, read_body};
use crate::TenantScope;
use crate::auth::{Principal, Role, authenticate, bearer_token};
use crate::db::evidence::EvidenceRow;
use crate::db::query::{
    Filter, GAP_PERMISSION_UNVERIFIED, Window, apply_recheck, as_of_is_future, database_now,
    excerpt, find_gaps, find_rows, policy_epoch, recheck, repository_id,
};
use crate::share::{BodySource, ShareContext, attach_bodies, share};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{NonEmpty, QueryRequest, QueryResponse};
use sqlx::postgres::PgConnection;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DEFAULT_LIMIT: u32 = 50;
/// SQLSTATE `query_canceled`, what the database answers when `statement_timeout` ends a statement.
const STATEMENT_TIMEOUT_SQLSTATE: &str = "57014";
/// How much later than the deadline the outer timer fires, so the database's cancellation wins.
const OUTER_GRACE: Duration = Duration::from_millis(100);
const GAP_DEADLINE_EXCEEDED: &str = "deadline_exceeded";
const GAP_SNAPSHOT_UNAVAILABLE: &str = "snapshot_unavailable";
/// A revocation of the repository was committed while the query ran. What was read under the old
/// policy is dropped, so the answer holds nothing a revocation might have withdrawn.
const GAP_POLICY_CHANGED: &str = "policy_changed";

pub(super) async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match run(&state, &headers, body).await {
        Ok(response) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            response,
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

/// Why a request ended without an answer.
enum Stop {
    /// The deadline passed: in the database (`statement_timeout`), while waiting for a connection,
    /// or on the outer timer. The answer is empty and says so.
    Deadline,
    Api(ApiError),
}

impl From<ApiError> for Stop {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        let cancelled = error
            .as_database_error()
            .and_then(|e| e.code())
            .is_some_and(|code| code == STATEMENT_TIMEOUT_SQLSTATE);
        if cancelled || matches!(error, sqlx::Error::PoolTimedOut) {
            Self::Deadline
        } else {
            Self::Api(internal("query_db_error"))
        }
    }
}

/// The time a request has. It starts at `started`, when the handler starts, and every statement
/// is limited to what is left of it, so five statements can not each use the whole deadline.
#[derive(Clone, Copy)]
struct Budget {
    started: Instant,
    deadline: Duration,
}

impl Budget {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_sub(self.started.elapsed())
    }

    /// Limits the next statement of the current transaction to what is left. Call it before every
    /// statement. The value is an integer we computed, bound as a parameter, never request text.
    /// The limit is `SET LOCAL` (`set_config(.., true)`), so it ends with the transaction.
    async fn arm(&self, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
        let ms = u64::try_from(self.remaining().as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(ms.to_string())
            .execute(conn)
            .await?;
        Ok(())
    }
}

/// The deadline the request asks for, never above the service's cap. A body that is not JSON, or
/// names none, gets the cap; the decoding step will refuse such a body later, after authentication.
fn deadline_of(body: &[u8], cap_ms: u64) -> Duration {
    let wanted = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("deadline_ms").and_then(serde_json::Value::as_u64))
        .filter(|ms| *ms > 0)
        .unwrap_or(cap_ms);
    Duration::from_millis(wanted.min(cap_ms))
}

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let started = Instant::now();
    // No token in a form that could be looked up: refuse before reading anything.
    if authorization(headers).and_then(bearer_token).is_none() {
        return Err(ApiError::Unauthorized);
    }
    // The body is read within the shortest time the service ever gives a query, counted from the
    // first byte: a client that is too slow gets a 408 and holds nothing. The request's own
    // deadline is only known once the body is here.
    let body_time = state
        .body_read_timeout
        .min(Duration::from_millis(state.query_max_ms));
    let bytes = read_body(headers, body, QUERY_BODY_LIMIT, body_time).await?;
    let budget = Budget {
        started,
        deadline: deadline_of(&bytes, state.query_max_ms),
    };
    // The body took longer than the request allows: stop before any authentication or database
    // work. Nothing is known about the caller yet, so this is the same 503 as any other deadline
    // that passes before authorization.
    if budget.remaining().is_zero() {
        return Err(ApiError::Unavailable);
    }
    // Set once authentication and authorization have succeeded. The outer timer drops the work
    // from outside, so the work reports its progress through this cell.
    let authorized = AtomicBool::new(false);
    let work = answer(state, headers, &bytes, budget, &authorized);
    let outcome = tokio::time::timeout(budget.remaining() + OUTER_GRACE, work).await;
    let response = match outcome {
        Ok(Ok(response)) => response,
        Ok(Err(Stop::Api(error))) => return Err(error),
        Ok(Err(Stop::Deadline)) | Err(_) if authorized.load(Ordering::Relaxed) => {
            reply(Vec::new(), vec![GAP_DEADLINE_EXCEEDED])
        }
        Ok(Err(Stop::Deadline)) | Err(_) => return Err(ApiError::Unavailable),
    };
    serde_json::to_vec(&response).map_err(|_| internal("encode_error"))
}

/// Everything from the first connection to the shared answer, in one transaction. The outer timer
/// of [`run`] is only the bound if the database's own limit does not fire first. Dropping this
/// future alone would leave a statement running on a connection nobody can use.
async fn answer(
    state: &AppState,
    headers: &HeaderMap,
    bytes: &[u8],
    budget: Budget,
    authorized: &AtomicBool,
) -> Result<QueryResponse, Stop> {
    let mut tx = tokio::time::timeout(budget.remaining(), state.pool.begin())
        .await
        .map_err(|_| Stop::Deadline)??;
    budget.arm(&mut tx).await?;
    let principal = authenticate(&mut *tx, authorization(headers))
        .await?
        .ok_or(ApiError::Unauthorized)?;
    let request: QueryRequest = decode_request(bytes)?;
    let repository = authorize(&mut tx, budget, &principal, &request).await?;
    authorized.store(true, Ordering::Relaxed);
    if request.snapshot.is_some() || request.revision.is_some() {
        // No snapshot exists yet, and a revision is never answered from the default branch.
        return Ok(reply(Vec::new(), vec![GAP_SNAPSHOT_UNAVAILABLE]));
    }
    let Some((rows, gaps)) =
        read_guarded(&principal.scope, &mut tx, budget, &request, repository).await?
    else {
        return Ok(reply(Vec::new(), vec![GAP_POLICY_CHANGED]));
    };
    tx.commit().await?;
    Ok(share_rows(&principal.scope, &request, rows, gaps))
}

/// The first check: the role, the repository and the purpose and audience. A repository of another
/// tenant, one the client is not bound to and one that does not exist all give the same `NotFound`.
/// Returns the ID of the repository.
async fn authorize(
    conn: &mut PgConnection,
    budget: Budget,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<i64, Stop> {
    let Role::Reader {
        repository_id: bound,
        purposes,
        audiences,
    } = &principal.role
    else {
        return Err(ApiError::Forbidden.into());
    };
    budget.arm(conn).await?;
    let found = repository_id(&principal.scope, conn, &request.repo).await?;
    if found != Some(*bound) {
        return Err(ApiError::NotFound.into());
    }
    let allowed = |list: &[String], wanted: &NonEmpty| list.iter().any(|v| v == wanted.as_str());
    if allowed(purposes, &request.purpose) && allowed(audiences, &request.audience) {
        Ok(*bound)
    } else {
        Err(ApiError::UnsupportedAudience.into())
    }
}

fn reply(items: Vec<kb_contract::QueryItem>, gaps: Vec<&'static str>) -> QueryResponse {
    let gaps: Vec<NonEmpty> = gaps
        .into_iter()
        .filter_map(|gap| NonEmpty::parse(gap).ok())
        .collect();
    QueryResponse {
        schema: Tag::new(),
        snapshot: None,
        revision: None,
        complete: gaps.is_empty(),
        gaps,
        items,
    }
}

/// Everything the answer is built from: [`read_permissions`], then the excerpts, guarded by the
/// policy epoch of the repository, read before the first read and again as the very last statement
/// of the transaction. A revocation commits its epoch together with everything it revoked, so if
/// the two differ one was committed in between, and what was read, an excerpt included, may be
/// what it withdrew. Then `None`: the caller drops every item and the one gap says why. A
/// revocation that committed before the first read is seen by every read, and one that commits
/// after the last is after the answer: neither changes the epoch between them.
async fn read_guarded(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    repository: i64,
) -> Result<Option<(Vec<EvidenceRow>, Vec<&'static str>)>, Stop> {
    budget.arm(conn).await?;
    let before = policy_epoch(scope, conn, repository).await?;
    let (mut rows, gaps) = read_permissions(scope, conn, budget, request).await?;
    fetch_excerpts(scope, conn, budget, request, &mut rows).await?;
    budget.arm(conn).await?;
    if policy_epoch(scope, conn, repository).await? != before {
        return Ok(None);
    }
    Ok(Some((rows, gaps)))
}

/// Both reads of permission: `find`, then `recheck` with a fresh clock. Returns the rows that
/// passed both, with the binding settings and sensitivity the second read saw, and the gaps found
/// on the way. Each statement gets what is left of the deadline.
async fn read_permissions(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
) -> Result<(Vec<EvidenceRow>, Vec<&'static str>), Stop> {
    budget.arm(conn).await?;
    let now = database_now(conn).await?;
    if request
        .as_of
        .is_some_and(|as_of| as_of_is_future(as_of, now))
    {
        return Err(ApiError::InvalidRequest.into());
    }
    let window = Window {
        as_of: request.as_of,
        now,
    };
    let filter = Filter {
        repo: &request.repo,
        window: &window,
        objects: request.objects.as_deref(),
        text: request.text.as_ref().map(NonEmpty::as_str),
        purpose: request.purpose.as_str(),
        limit: request.limit.map_or(DEFAULT_LIMIT, NonZeroU32::get),
    };
    budget.arm(conn).await?;
    let items = find_rows(scope, conn, &filter).await?;
    budget.arm(conn).await?;
    let mut gaps = find_gaps(scope, conn, &filter).await?;
    budget.arm(conn).await?;
    let recheck_window = Window {
        now: database_now(conn).await?,
        ..window
    };
    let ids: Vec<String> = items.iter().map(|row| row.evidence_id.clone()).collect();
    budget.arm(conn).await?;
    let checked = recheck(
        scope,
        conn,
        &request.repo,
        &recheck_window,
        filter.purpose,
        &ids,
    )
    .await?;
    let before = items.len();
    let rows = apply_recheck(items, checked);
    if rows.len() < before && !gaps.contains(&GAP_PERMISSION_UNVERIFIED) {
        gaps.push(GAP_PERMISSION_UNVERIFIED);
    }
    Ok((rows, gaps))
}

fn share_context<'a>(scope: &'a TenantScope, request: &'a QueryRequest) -> ShareContext<'a> {
    let reason = match (&request.objects, &request.text) {
        (Some(_), _) => "requested_object",
        (None, Some(_)) => "text_match",
        (None, None) => "recent",
    };
    ShareContext {
        tenant: scope.tenant_key(),
        repo: &request.repo,
        recipients: request.recipients.as_deref().unwrap_or_default(),
        max_excerpt_chars: request.max_excerpt_chars.map(NonZeroU32::get),
        reason,
    }
}

/// Reads the bodies of the rows that may be shared, after both permission reads and only for them,
/// each cut in the database to what is left of the excerpt budget. Each statement gets what is
/// left of the deadline. A query that may share nothing reads no body at all.
async fn fetch_excerpts(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    rows: &mut [EvidenceRow],
) -> Result<(), Stop> {
    let ctx = share_context(scope, request);
    let mut source = PgBodies {
        scope,
        conn,
        budget,
    };
    attach_bodies(rows, &ctx, &mut source).await?;
    Ok(())
}

/// Bodies from the database, each statement limited to what is left of the deadline.
struct PgBodies<'a> {
    scope: &'a TenantScope,
    conn: &'a mut PgConnection,
    budget: Budget,
}

impl BodySource for PgBodies<'_> {
    type Error = sqlx::Error;

    async fn fetch(
        &mut self,
        evidence_id: &str,
        max_chars: usize,
    ) -> Result<Option<String>, sqlx::Error> {
        self.budget.arm(self.conn).await?;
        excerpt(self.scope, self.conn, evidence_id, max_chars).await
    }
}

fn share_rows(
    scope: &TenantScope,
    request: &QueryRequest,
    rows: Vec<EvidenceRow>,
    mut gaps: Vec<&'static str>,
) -> QueryResponse {
    let shared = share(rows, &share_context(scope, request));
    for gap in shared.gaps {
        if !gaps.contains(&gap) {
            gaps.push(gap);
        }
    }
    reply(shared.items, gaps)
}
