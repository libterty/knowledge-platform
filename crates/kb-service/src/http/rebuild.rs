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
use crate::db::snapshots::{SourceRow, create_building, sources};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{NonEmpty, RebuildRequest, RebuildResponse, SnapshotState, SourceCheckpoint};
use std::num::NonZeroU64;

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
    let db_error = |error: sqlx::Error| rebuild_error(&error);
    let mut tx = begin_read_committed(&state.pool).await.map_err(db_error)?;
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
    // Read in the same transaction, so a failure here leaves no generation the caller never heard
    // of. It is one short statement under the repository lock.
    let recorded = sources(&principal.scope, &mut tx, bound, generation)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    let generation = u64::try_from(generation).map_err(|_| internal("rebuild_generation"))?;
    // Ids only: the reason and the names in the request are not logged.
    tracing::info!(repository_id = bound, generation, "rebuild requested");
    response_body(generation, recorded)
}

fn response_body(generation: u64, recorded: Vec<SourceRow>) -> Result<Vec<u8>, ApiError> {
    let sources = recorded
        .into_iter()
        .map(source_checkpoint)
        .collect::<Result<Vec<_>, _>>()?;
    serde_json::to_vec(&RebuildResponse {
        schema: Tag::new(),
        generation,
        state: SnapshotState::Building,
        sources: Some(sources),
    })
    .map_err(|_| internal("encode_error"))
}

/// A recorded cursor as the contract states it. Only an operator gets these (the response of the
/// rebuild): the binding names are not for a reader.
fn source_checkpoint(row: SourceRow) -> Result<SourceCheckpoint, ApiError> {
    let bad = |_| internal("rebuild_source");
    Ok(SourceCheckpoint {
        binding: NonEmpty::parse(&row.binding_key).map_err(bad)?,
        checkpoint: NonEmpty::parse(&row.position).map_err(bad)?,
        seq: Some(NonZeroU64::new(row.seq).ok_or_else(|| internal("rebuild_source"))?),
    })
}

/// The exclusive lock was not granted in time (SQLSTATE 55P03, `lock_timeout`): batches were still
/// in flight, nothing was written, and the request is safe to send again.
fn rebuild_error(error: &sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "55P03")
    {
        tracing::warn!(
            code = "rebuild_lock_timeout",
            status = 503,
            "request failed"
        );
        return ApiError::Unavailable;
    }
    internal("rebuild_db_error")
}

/// The first statement of the transaction sets READ COMMITTED: the cursors the rebuild copies
/// must see what its exclusive lock waited for, which a REPEATABLE READ default of the database
/// would not show (see `create_building`).
async fn begin_read_committed(
    pool: &sqlx::PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
