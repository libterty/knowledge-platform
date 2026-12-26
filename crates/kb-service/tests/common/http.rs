//! Calling the router in a test, without a socket.
#![allow(dead_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use kb_service::http::{AppState, router};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;

use super::TestDb;

pub fn app(db: &TestDb, query_max_ms: u64) -> Router {
    router(AppState::new(db.api.clone(), query_max_ms))
}

pub fn app_with_pool(pool: sqlx::PgPool, query_max_ms: u64) -> Router {
    router(AppState::new(pool, query_max_ms))
}

/// POSTs `body` to `path`, with a bearer token when there is one. Returns the status and the raw body.
pub async fn post(
    app: &Router,
    path: &str,
    token: Option<&str>,
    body: impl Into<Body>,
) -> (StatusCode, Vec<u8>) {
    let mut request = Request::post(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(body.into()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

/// Like [`post`], with the `Retry-After` header too.
pub async fn post_retry_after(
    app: &Router,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut request = Request::post(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(Body::from(serde_json::to_vec(body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let retry = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, retry, bytes.to_vec())
}

pub async fn post_json(
    app: &Router,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let (status, bytes) = post(app, path, token, serde_json::to_vec(body).unwrap()).await;
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

/// `now - seconds_ago` as a contract timestamp.
pub fn ago(seconds_ago: i64) -> String {
    let at = OffsetDateTime::now_utc().unix_timestamp() - seconds_ago;
    kb_contract::Timestamp::from_unix(at).to_string()
}

/// A synthetic ingest item for binding `tracker-east`, permission checked a minute ago.
pub fn ingest_item(native_id: &str, content: &str) -> Value {
    json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "locator": format!("https://tracker-east.example.invalid/issues/{native_id}"),
        "content_digest": format!("sha256:{}", "a".repeat(64)),
        "retrieved_at": ago(120),
        "event_time": ago(3600),
        "valid_from": ago(3600),
        "sensitivity": "internal",
        "acl_version": "acl-7",
        "acl_checked_at": ago(60),
        "retention": {"policy": "default"},
        "content": content
    })
}

pub fn ingest_request(items: &[Value]) -> Value {
    json!({"schema": "ingest-request/v1", "items": items})
}

pub fn query_request(repository: &str, extra: &Value) -> Value {
    let mut request = json!({
        "schema": "query-request/v1",
        "repo": {
            "org": "example-org",
            "provider_instance": "scm.example.invalid",
            "repository": repository
        },
        "purpose": "review",
        "audience": "self"
    });
    if let (Some(base), Some(more)) = (request.as_object_mut(), extra.as_object()) {
        base.extend(more.clone());
    }
    request
}
