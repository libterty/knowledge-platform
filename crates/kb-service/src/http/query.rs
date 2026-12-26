//! `POST /v1/query`.
//!
//! Permission is checked twice: before retrieval (tenant, repository, purpose and audience here,
//! then the time, retention and permission-age rules inside the SQL of `db::query::find`) and again
//! just before sharing (`db::query::recheck`, then the recipient rules in `share`). An answer
//! only ever loses items between the two checks.

use super::error::internal;
use super::{ApiError, AppState, QUERY_BODY_LIMIT, decode_request, principal, read_body};
use crate::TenantScope;
use crate::auth::{Principal, Role};
use crate::db::evidence::EvidenceRow;
use crate::db::query::{
    Filter, GAP_PERMISSION_UNVERIFIED, Window, apply_recheck, database_now, find, recheck,
    repository_id,
};
use crate::share::{ShareContext, share};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{NonEmpty, QueryRequest, QueryResponse};
use sqlx::postgres::PgConnection;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

const DEFAULT_LIMIT: u32 = 50;
/// SQLSTATE `query_canceled`, what the database answers when `statement_timeout` ends a statement.
const STATEMENT_TIMEOUT_SQLSTATE: &str = "57014";
/// How much later than the deadline the outer timer fires, so the database's cancellation wins.
const OUTER_GRACE: Duration = Duration::from_millis(100);
const GAP_DEADLINE_EXCEEDED: &str = "deadline_exceeded";
const GAP_SNAPSHOT_UNAVAILABLE: &str = "snapshot_unavailable";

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

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let principal = principal(state, headers).await?;
    let bytes = read_body(headers, body, QUERY_BODY_LIMIT).await?;
    let request: QueryRequest = decode_request(&bytes)?;
    authorize(state, &principal, &request).await?;
    let response = if request.snapshot.is_some() || request.revision.is_some() {
        // No snapshot exists yet, and a revision is never answered from the default branch.
        reply(Vec::new(), vec![GAP_SNAPSHOT_UNAVAILABLE])
    } else {
        retrieve_within_deadline(state, &principal, &request).await?
    };
    serde_json::to_vec(&response).map_err(|_| internal("encode_error"))
}

/// The first check: the role, the repository and the purpose and audience. A repository of another
/// tenant, one the client is not bound to and one that does not exist all give the same `NotFound`.
async fn authorize(
    state: &AppState,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<(), ApiError> {
    let Role::Reader {
        repository_id: bound,
        purposes,
        audiences,
    } = &principal.role
    else {
        return Err(ApiError::Forbidden);
    };
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|_| internal("pool_error"))?;
    let found = repository_id(&principal.scope, &mut conn, &request.repo)
        .await
        .map_err(|_| internal("repository_db_error"))?;
    if found != Some(*bound) {
        return Err(ApiError::NotFound);
    }
    let allowed = |list: &[String], wanted: &NonEmpty| list.iter().any(|v| v == wanted.as_str());
    if allowed(purposes, &request.purpose) && allowed(audiences, &request.audience) {
        Ok(())
    } else {
        Err(ApiError::UnsupportedAudience)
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

/// Why a retrieval ended without an answer.
enum Stop {
    /// The deadline passed: in the database (`statement_timeout`), while waiting for a connection,
    /// or on the outer timer. The answer is empty and says so.
    Deadline,
    Api(ApiError),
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

/// Runs the retrieval for at most the caller's `deadline_ms`, and never longer than the service's
/// cap. Past the deadline the answer is empty and says so.
///
/// The deadline is kept in the database, not only here: the reads run in a transaction whose
/// `statement_timeout` is what is left of the deadline, so the server cancels a slow statement and
/// the connection goes back to the pool. The timer here is the outer bound, a little later so the
/// database's own cancellation normally comes first. Dropping a future alone would leave the
/// statement running on a connection nobody can use.
async fn retrieve_within_deadline(
    state: &AppState,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<QueryResponse, ApiError> {
    let wanted = request
        .deadline_ms
        .map_or(state.query_max_ms, |ms| u64::from(ms.get()));
    let deadline = Duration::from_millis(wanted.min(state.query_max_ms));
    let started = Instant::now();
    let work = retrieve(state, principal, request, deadline, started);
    match tokio::time::timeout(deadline + OUTER_GRACE, work).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(Stop::Api(error))) => Err(error),
        Ok(Err(Stop::Deadline)) | Err(_) => Ok(reply(Vec::new(), vec![GAP_DEADLINE_EXCEEDED])),
    }
}

/// Limits every statement of the current transaction to the time left. The value is an integer we
/// computed, bound as a parameter, never text from the request.
async fn limit_statements(conn: &mut PgConnection, remaining: Duration) -> Result<(), sqlx::Error> {
    let ms = u64::try_from(remaining.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(ms.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

/// Both reads of permission: `find`, then `recheck` with a fresh clock. Returns the rows that
/// passed both, with the binding settings the second read saw, and the gaps found on the way.
async fn read_twice(
    scope: &TenantScope,
    conn: &mut PgConnection,
    request: &QueryRequest,
) -> Result<(Vec<EvidenceRow>, Vec<&'static str>), sqlx::Error> {
    let window = Window {
        as_of: request.as_of,
        now: database_now(conn).await?,
    };
    let filter = Filter {
        repo: &request.repo,
        window: &window,
        objects: request.objects.as_deref(),
        text: request.text.as_ref().map(NonEmpty::as_str),
        purpose: request.purpose.as_str(),
        limit: request.limit.map_or(DEFAULT_LIMIT, NonZeroU32::get),
    };
    let found = find(scope, conn, &filter).await?;
    let recheck_window = Window {
        now: database_now(conn).await?,
        ..window
    };
    let ids: Vec<String> = found
        .items
        .iter()
        .map(|row| row.evidence_id.clone())
        .collect();
    let checked = recheck(
        scope,
        conn,
        &request.repo,
        &recheck_window,
        filter.purpose,
        &ids,
    )
    .await?;
    let mut gaps = found.gaps;
    let before = found.items.len();
    let rows = apply_recheck(found.items, checked);
    if rows.len() < before && !gaps.contains(&GAP_PERMISSION_UNVERIFIED) {
        gaps.push(GAP_PERMISSION_UNVERIFIED);
    }
    Ok((rows, gaps))
}

async fn retrieve(
    state: &AppState,
    principal: &Principal,
    request: &QueryRequest,
    deadline: Duration,
    started: Instant,
) -> Result<QueryResponse, Stop> {
    let scope = &principal.scope;
    let mut tx = state.pool.begin().await?;
    limit_statements(&mut tx, deadline.saturating_sub(started.elapsed())).await?;
    let (rows, mut gaps) = read_twice(scope, &mut tx, request).await?;
    tx.commit().await?;
    let reason = match (&request.objects, &request.text) {
        (Some(_), _) => "requested_object",
        (None, Some(_)) => "text_match",
        (None, None) => "recent",
    };
    let shared = share(
        rows,
        &ShareContext {
            tenant: scope.tenant_key(),
            repo: &request.repo,
            recipients: request.recipients.as_deref().unwrap_or_default(),
            max_excerpt_chars: request.max_excerpt_chars.map(NonZeroU32::get),
            reason,
        },
    );
    for gap in shared.gaps {
        if !gaps.contains(&gap) {
            gaps.push(gap);
        }
    }
    Ok(reply(shared.items, gaps))
}
