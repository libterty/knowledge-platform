//! `POST /v1/rebuild`: an operator asks for a new snapshot generation of its repository.
//!
//! The repository comes from the client row and is matched against the one the body names: a
//! repository of another tenant, one the client is not bound to and one that does not exist all
//! give the same `NotFound`. The request creates a `building` generation and queues its build in
//! one transaction; the worker does the rest. The binding the body names is recorded with the
//! generation and does not narrow the build. The reason is text a person wrote: it is neither
//! stored nor logged.

use super::error::internal;
use super::{ApiError, AppState, decode_request, principal, read_body};
use crate::auth::Role;
use crate::db::query::repository_id;
use crate::db::snapshots::create_building;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{RebuildRequest, RebuildResponse, SnapshotState};

/// The largest rebuild body. A rebuild names a repository, a revision, a binding and a reason.
const REBUILD_BODY_LIMIT: usize = 64 * 1024;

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
    let Role::Operator {
        repository_id: bound,
    } = principal.role
    else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(headers, body, REBUILD_BODY_LIMIT, state.body_read_timeout).await?;
    let request: RebuildRequest = decode_request(&bytes)?;
    // The contract leaves the revision optional; this service does not guess one.
    let Some(revision) = request.revision.as_ref() else {
        return Err(ApiError::InvalidRequest);
    };
    let binding = request.binding.as_ref().map(kb_contract::NonEmpty::as_str);
    // PostgreSQL text can not hold a NUL character: the caller's text is what is wrong.
    if binding.is_some_and(|text| text.contains('\0')) {
        return Err(ApiError::InvalidRequest);
    }
    let db_error = |_| internal("rebuild_db_error");
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    let found = repository_id(&principal.scope, &mut tx, &request.repo)
        .await
        .map_err(db_error)?;
    if found != Some(bound) {
        return Err(ApiError::NotFound);
    }
    let generation = create_building(
        &principal.scope,
        &mut tx,
        bound,
        revision.as_str(),
        request.default.unwrap_or(false),
        binding,
    )
    .await
    .map_err(db_error)?
    .ok_or(ApiError::NotFound)?;
    tx.commit().await.map_err(db_error)?;
    let generation = u64::try_from(generation).map_err(|_| internal("rebuild_generation"))?;
    // Ids only: the reason and the names in the request are not logged.
    tracing::info!(repository_id = bound, generation, "rebuild requested");
    serde_json::to_vec(&RebuildResponse {
        schema: Tag::new(),
        generation,
        state: SnapshotState::Building,
    })
    .map_err(|_| internal("encode_error"))
}
