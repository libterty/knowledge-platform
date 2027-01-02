//! `POST /v1/checkpoint`: a connector reads the sync cursor of the binding it is bound to.
//!
//! The binding comes from the client row, never from the body, so a connector can read its own
//! cursor and no other, and a revoked binding is refused with 403 as on ingest. Nothing else is
//! read or written. A binding that was never advanced answers `seq` 0 with no position, and so
//! does a binding of another tenant, which the lookup does not see.

use super::error::internal;
use super::{ApiError, AppState, decode_request, principal, read_body};
use crate::auth::Role;
use crate::db::evidence::binding_is_revoked;
use crate::db::sync::{Cursor, read_cursor};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{CheckpointRequest, CheckpointResponse, CursorPosition};

/// The largest checkpoint body. A request holds nothing but its schema tag.
const CHECKPOINT_BODY_LIMIT: usize = 64 * 1024;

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
    let Role::Connector { binding_id } = principal.role else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(
        headers,
        body,
        CHECKPOINT_BODY_LIMIT,
        state.body_read_timeout,
    )
    .await?;
    let _request: CheckpointRequest = decode_request(&bytes)?;
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|_| internal("checkpoint_db_error"))?;
    // Like ingest: the position is connector-written and may carry source information, and a
    // revocation covers what is derived from the binding.
    if binding_is_revoked(&mut conn, binding_id)
        .await
        .map_err(|_| internal("checkpoint_db_error"))?
    {
        return Err(ApiError::Forbidden);
    }
    let cursor = read_cursor(&principal.scope, &mut conn, binding_id)
        .await
        .map_err(|_| internal("checkpoint_db_error"))?
        .unwrap_or_else(Cursor::none_yet);
    serde_json::to_vec(&CheckpointResponse {
        schema: Tag::new(),
        seq: cursor.seq,
        position: position_of(&cursor)?,
    })
    .map_err(|_| internal("encode_error"))
}

/// The stored position as a contract value. The table keeps it within the contract's limits.
pub(super) fn position_of(cursor: &Cursor) -> Result<Option<CursorPosition>, ApiError> {
    cursor
        .position
        .as_deref()
        .map(CursorPosition::parse)
        .transpose()
        .map_err(|_| internal("cursor_position_error"))
}
