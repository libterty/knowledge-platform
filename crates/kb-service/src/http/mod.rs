//! The HTTP API: `POST /v1/query`, `POST /v1/ingest`, `POST /v1/checkpoint`, `POST /v1/revoke` and
//! `POST /v1/rebuild`.
//!
//! Each request is handled in the same order: authenticate from the header alone, then read the
//! body up to a limit and a time, then decode and validate it, then authorize, then touch the data.
//! A caller that is not known never gets a body buffered or parsed. (A query looks the caller up
//! and checks the role before its body too, and looks the caller up again inside its transaction,
//! because the body can take a while and carries the deadline.)
//!
//! What the proxy in front must do. This service reads a body for at most [`BODY_READ_TIMEOUT`],
//! but it sets no timeout on reading the request headers and no limit on connections or on requests
//! per client, so a reverse proxy MUST: terminate TLS, enforce a header read timeout, cap the number
//! of connections, and rate-limit per client. The service listens on loopback by default for that
//! reason.

mod checkpoint;
mod error;
mod ingest;
mod query;
mod rebuild;
mod revoke;

use crate::auth::{Principal, authenticate};
use crate::restore;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use kb_contract::error::ContractError;
use kb_contract::schema_tag::{Record, decode};
use serde::de::DeserializeOwned;
use sqlx::postgres::PgPool;
use std::time::{Duration, Instant};

pub use error::ApiError;

/// The largest query body. A query names a repository, a few filters and at most some hundreds of objects.
const QUERY_BODY_LIMIT: usize = 64 * 1024;
/// The largest ingest body: 8 MiB for the whole request, whatever the items hold. An item may carry
/// up to 512 KiB of content (the contract's limit), so a full batch of 100 would not fit; the
/// request is refused with 413 instead. Raising this to hold 100 full items would let one request
/// take about 50 MiB of memory.
const INGEST_BODY_LIMIT: usize = 8 * 1024 * 1024;

/// How long a request body may take to arrive, from the first byte the handler waits for to the
/// last. A client that sends the headers and then stalls is answered with 408 and freed.
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct AppState {
    /// A pool connected as `kb_api`.
    pub pool: PgPool,
    /// The longest a query may run, in milliseconds: the cap on `deadline_ms` and the deadline of a
    /// query that names none.
    pub query_max_ms: u64,
    /// How long a request body may take to arrive; [`BODY_READ_TIMEOUT`] unless a test says otherwise.
    pub body_read_timeout: Duration,
}

impl AppState {
    #[must_use]
    pub fn new(pool: PgPool, query_max_ms: u64) -> Self {
        Self {
            pool,
            query_max_ms,
            body_read_timeout: BODY_READ_TIMEOUT,
        }
    }
}

/// When the request reached the service, stamped before the quarantine lookup.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestStart(pub(crate) Instant);

/// The longest the quarantine check may wait for a connection and an answer; also capped by
/// `KB_QUERY_MAX_MS`. A request that cannot get a connection within it is answered 503 after at
/// most this long, earlier than the pool's own acquire timeout would end it: failing fast while the
/// pool is full is intended. The request's clock is stamped before the check (`RequestStart`) and
/// a query counts the check against its deadline, so the check adds nothing to a query's wall time.
const QUARANTINE_CHECK_MAX: Duration = Duration::from_secs(1);

/// Refuses every request while the database is quarantined (it was restored and its revocation
/// ledger is not confirmed complete: see `restore`). It runs before authentication and before any
/// body is read, so a refused request touches nothing. A state that cannot be read refuses too.
async fn refuse_while_quarantined(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    // The request's clock starts here, before the state lookup: a query counts the lookup against
    // its deadline (`query::handle` reads this).
    request
        .extensions_mut()
        .insert(RequestStart(Instant::now()));
    let check_max = QUARANTINE_CHECK_MAX.min(Duration::from_millis(state.query_max_ms));
    // A full pool is "busy" (503 with `Retry-After`), not a failure of ours and not an answer about
    // the state. Any other failure to read the state is a 500, and refuses as well.
    match tokio::time::timeout(check_max, restore::is_quarantined(&state.pool)).await {
        Ok(Ok(false)) => next.run(request).await,
        Ok(Ok(true)) => ApiError::Quarantined.into_response(),
        Err(_) | Ok(Err(sqlx::Error::PoolTimedOut)) => ApiError::Unavailable.into_response(),
        Ok(Err(_)) => error::internal("quarantine_state_db_error").into_response(),
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/query", post(query::handle))
        .route("/v1/ingest", post(ingest::handle))
        .route("/v1/checkpoint", post(checkpoint::handle))
        .route("/v1/revoke", post(revoke::handle))
        .route("/v1/rebuild", post(rebuild::handle))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            refuse_while_quarantined,
        ))
        .with_state(state)
}

/// The `Authorization` header as text, if there is one and it is text.
fn authorization(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
}

/// The principal behind the `Authorization` header. A missing, unreadable or unknown header is the
/// same `Unauthorized`.
async fn principal(state: &AppState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    authenticate(&state.pool, authorization(headers))
        .await
        .map_err(|_| error::internal("auth_db_error"))?
        .ok_or(ApiError::Unauthorized)
}

/// The body, if it is no longer than `limit` bytes and arrives within `timeout`. A stream that
/// breaks counts as too large.
async fn read_body(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
    timeout: Duration,
) -> Result<Bytes, ApiError> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(ApiError::PayloadTooLarge);
    }
    tokio::time::timeout(timeout, axum::body::to_bytes(body, limit))
        .await
        .map_err(|_| ApiError::RequestTimeout)?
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
