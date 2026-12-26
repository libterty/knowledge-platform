//! The HTTP API: `POST /v1/query` and `POST /v1/ingest`.
//!
//! Each request is handled in the same order: authenticate from the header alone, then read the
//! body up to a limit, then decode and validate it, then authorize, then touch the data. A caller
//! that is not known never gets a body buffered or parsed.
//!
//! TLS is the job of a reverse proxy in front of this service; it listens on loopback by default.

mod error;
mod ingest;
mod query;

use crate::auth::{Principal, authenticate};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use axum::routing::post;
use kb_contract::error::ContractError;
use kb_contract::schema_tag::{Record, decode};
use serde::de::DeserializeOwned;
use sqlx::postgres::PgPool;

pub use error::ApiError;

/// The largest query body. A query names a repository, a few filters and at most some hundreds of objects.
const QUERY_BODY_LIMIT: usize = 64 * 1024;
/// The largest ingest body: 100 items (the contract's maximum) of up to about 80 KiB of content each.
const INGEST_BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    /// A pool connected as `kb_api`.
    pub pool: PgPool,
    /// The longest a query may run, in milliseconds: the cap on `deadline_ms` and the deadline of a
    /// query that names none.
    pub query_max_ms: u64,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/query", post(query::handle))
        .route("/v1/ingest", post(ingest::handle))
        .with_state(state)
}

/// The principal behind the `Authorization` header. A missing, unreadable or unknown header is the
/// same `Unauthorized`.
async fn principal(state: &AppState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    authenticate(&state.pool, header)
        .await
        .map_err(|_| error::internal("auth_db_error"))?
        .ok_or(ApiError::Unauthorized)
}

/// The body, if it is no longer than `limit` bytes. A stream that breaks counts as too large too.
async fn read_body(headers: &HeaderMap, body: Body, limit: usize) -> Result<Bytes, ApiError> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(ApiError::PayloadTooLarge);
    }
    axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| ApiError::PayloadTooLarge)
}

/// Decodes a request. Only a version this service does not speak is told apart; for every other
/// failure the answer is the same fixed text, because the parser's message repeats the input.
fn decode_request<T: Record + DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    let value = serde_json::from_slice(bytes).map_err(|_| ApiError::InvalidRequest)?;
    decode(&value).map_err(|error| match error {
        ContractError::UnsupportedMajor { .. } => ApiError::UnsupportedSchemaVersion,
        _ => ApiError::InvalidRequest,
    })
}
