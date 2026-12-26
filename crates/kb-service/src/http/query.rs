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
    Filter, GAP_PERMISSION_UNVERIFIED, Window, database_now, find, recheck, repository_id,
};
use crate::share::{ShareContext, share};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{NonEmpty, QueryRequest, QueryResponse};
use sqlx::postgres::PgConnection;
use std::collections::HashSet;
use std::num::NonZeroU32;
use std::time::Duration;

const DEFAULT_LIMIT: u32 = 50;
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

/// Runs the retrieval for at most the caller's `deadline_ms`, and never longer than the service's
/// cap. Past the deadline the answer is empty and says so.
async fn retrieve_within_deadline(
    state: &AppState,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<QueryResponse, ApiError> {
    let wanted = request
        .deadline_ms
        .map_or(state.query_max_ms, |ms| u64::from(ms.get()));
    let deadline = Duration::from_millis(wanted.min(state.query_max_ms));
    match tokio::time::timeout(deadline, retrieve(state, principal, request)).await {
        Ok(result) => result,
        Err(_) => Ok(reply(Vec::new(), vec![GAP_DEADLINE_EXCEEDED])),
    }
}

/// Both reads of permission: `find`, then `recheck` with a fresh clock. Returns the rows that
/// passed both, and the gaps found on the way.
async fn read_twice(
    scope: &TenantScope,
    conn: &mut PgConnection,
    request: &QueryRequest,
) -> Result<(Vec<EvidenceRow>, Vec<&'static str>), ApiError> {
    let db_error = |_| internal("query_db_error");
    let window = Window {
        as_of: request.as_of,
        now: database_now(conn).await.map_err(db_error)?,
    };
    let filter = Filter {
        repo: &request.repo,
        window: &window,
        objects: request.objects.as_deref(),
        text: request.text.as_ref().map(NonEmpty::as_str),
        purpose: request.purpose.as_str(),
        limit: request.limit.map_or(DEFAULT_LIMIT, NonZeroU32::get),
    };
    let found = find(scope, conn, &filter).await.map_err(db_error)?;
    let recheck_window = Window {
        now: database_now(conn).await.map_err(db_error)?,
        ..window
    };
    let ids: Vec<String> = found
        .items
        .iter()
        .map(|row| row.evidence_id.clone())
        .collect();
    let still: HashSet<String> = recheck(
        scope,
        conn,
        &request.repo,
        &recheck_window,
        filter.purpose,
        &ids,
    )
    .await
    .map_err(db_error)?
    .into_iter()
    .collect();
    let mut gaps = found.gaps;
    let before = found.items.len();
    let rows: Vec<EvidenceRow> = found
        .items
        .into_iter()
        .filter(|row| still.contains(&row.evidence_id))
        .collect();
    if rows.len() < before && !gaps.contains(&GAP_PERMISSION_UNVERIFIED) {
        gaps.push(GAP_PERMISSION_UNVERIFIED);
    }
    Ok((rows, gaps))
}

async fn retrieve(
    state: &AppState,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<QueryResponse, ApiError> {
    let scope = &principal.scope;
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|_| internal("pool_error"))?;
    let (rows, mut gaps) = read_twice(scope, &mut conn, request).await?;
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
