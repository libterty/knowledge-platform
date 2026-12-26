#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `POST /v1/revoke` through the real router and a real database. The data is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post, post_json, query_request};
use kb_contract::schema_tag::decode;
use kb_contract::{ErrorCode, ErrorResponse, QueryResponse, RevokeResponse};
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::{Arc, Mutex};

struct World {
    db: TestDb,
    repository: i64,
    connector: String,
    reader: String,
    policy: String,
    router: Router,
}

/// tenant-a, repo-17 with the bindings `tracker-east` and `tracker-west`, a connector of the first,
/// a reader and a policy client of the repository.
async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let east = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    db.binding(
        repository,
        "tracker-west",
        ("tracker", "tracker-west.example.invalid"),
        3600,
    )
    .await;
    let connector = db.connector("tenant-a", east).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let policy = db.policy("tenant-a", repository).await;
    let router = app(&db, 5000);
    World {
        db,
        repository,
        connector,
        reader,
        policy,
        router,
    }
}

fn revoke_binding_request(binding: &str) -> Value {
    json!({
        "schema": "revoke-request/v1", "target": "binding", "binding": binding,
        "reason": "owner request (synthetic)", "effective_at": ago(5)
    })
}

fn revoke_object_request(binding: &str, native_id: &str) -> Value {
    json!({
        "schema": "revoke-request/v1", "target": "object", "binding": binding,
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "reason": "owner request (synthetic)", "effective_at": ago(5)
    })
}

async fn ingest(w: &World, native_ids: &[&str]) {
    let items: Vec<Value> = native_ids
        .iter()
        .map(|id| ingest_item(id, &format!("content of {id}")))
        .collect();
    let (status, body) = post_json(
        &w.router,
        "/v1/ingest",
        Some(&w.connector),
        &ingest_request(&items),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn revoke_with(w: &World, token: Option<&str>, request: &Value) -> (StatusCode, Value) {
    post_json(&w.router, "/v1/revoke", token, request).await
}

async fn visible(w: &World, extra: &Value) -> Vec<String> {
    let mut request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    let mut ids: Vec<String> = response
        .items
        .iter()
        .map(|i| i.evidence.object.native_id.as_str().to_owned())
        .collect();
    ids.sort();
    ids
}

async fn count(w: &World, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

fn error_code(body: &Value) -> ErrorCode {
    decode::<ErrorResponse>(body).unwrap().error.code
}

#[tokio::test]
async fn a_policy_client_revokes_an_object_and_readers_stop_seeing_it() {
    let w = world().await;
    ingest(&w, &["42", "43"]).await;
    // The worker indexes both, so a text query can find them.
    for _ in 0..2 {
        assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    }
    assert_eq!(visible(&w, &json!({})).await, ["42", "43"]);
    assert_eq!(visible(&w, &json!({"text": "content"})).await, ["42", "43"]);

    let (status, body) = revoke_with(
        &w,
        Some(&w.policy),
        &revoke_object_request("tracker-east", "42"),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(decode::<RevokeResponse>(&body).unwrap().policy_epoch, 1);
    assert_eq!(visible(&w, &json!({})).await, ["43"]);
    // Asking for it by name, or by text, finds nothing either.
    let by_name = json!({"objects": [{"type": "issue", "native_id": "42", "revision": "3"}]});
    assert!(visible(&w, &by_name).await.is_empty());
    assert_eq!(visible(&w, &json!({"text": "content"})).await, ["43"]);
    let (_, second) =
        revoke_with(&w, Some(&w.policy), &revoke_binding_request("tracker-east")).await;
    assert_eq!(decode::<RevokeResponse>(&second).unwrap().policy_epoch, 2);
    assert!(visible(&w, &json!({})).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_replay_as_of_before_the_revocation_does_not_bring_the_evidence_back() {
    let w = world().await;
    ingest(&w, &["42"]).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let replay = json!({"as_of": ago(1)});
    assert_eq!(visible(&w, &replay).await, ["42"]);

    revoke_with(&w, Some(&w.policy), &revoke_binding_request("tracker-east")).await;

    assert!(visible(&w, &replay).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn derived_evidence_is_revoked_with_its_basis() {
    let w = world().await;
    ingest(&w, &["base", "derived", "unrelated"]).await;
    let ids: Vec<(String, String)> = sqlx::query_as("SELECT native_id, evidence_id FROM evidence")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    let id = |n: &str| ids.iter().find(|(k, _)| k == n).unwrap().1.clone();
    w.db.derive(&id("derived"), &id("base")).await;

    revoke_with(
        &w,
        Some(&w.policy),
        &revoke_object_request("tracker-east", "base"),
    )
    .await;

    assert_eq!(visible(&w, &json!({})).await, ["unrelated"]);
    w.db.finish().await;
}

#[tokio::test]
async fn only_a_policy_client_may_revoke_and_nothing_is_written_otherwise() {
    let w = world().await;
    ingest(&w, &["42"]).await;
    let request = revoke_binding_request("tracker-east");
    for (name, token) in [("reader", &w.reader), ("connector", &w.connector)] {
        let (status, body) = revoke_with(&w, Some(token), &request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
        assert_eq!(error_code(&body), ErrorCode::Forbidden);
    }
    let bytes = serde_json::to_vec(&request).unwrap();
    let (a, body_a) = post(&w.router, "/v1/revoke", None, bytes.clone()).await;
    let (b, body_b) = post(&w.router, "/v1/revoke", Some("not-a-token"), bytes).await;
    assert_eq!((a, b), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED));
    assert_eq!(body_a, body_b);
    assert_eq!(count(&w, "revocations").await, 0);
    assert_eq!(count(&w, "revoked_evidence").await, 0);
    assert_eq!(visible(&w, &json!({})).await, ["42"]);
    // A policy token can not read or write evidence either.
    let (status, _) = post_json(
        &w.router,
        "/v1/query",
        Some(&w.policy),
        &query_request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post_json(
        &w.router,
        "/v1/ingest",
        Some(&w.policy),
        &ingest_request(&[ingest_item("1", "x")]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.db.finish().await;
}

#[tokio::test]
async fn a_binding_of_another_tenant_or_repository_looks_exactly_like_a_missing_one() {
    let w = world().await;
    // The same key in another tenant's repository, and a key that exists only in another repository
    // of this tenant.
    let other =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
            .await;
    let theirs =
        w.db.binding(
            other,
            "tracker-east",
            ("tracker", "t.example.invalid"),
            3600,
        )
        .await;
    let sibling =
        w.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    w.db.binding(
        sibling,
        "tracker-south",
        ("tracker", "s.example.invalid"),
        3600,
    )
    .await;
    let foreign_evidence = w.db.put_evidence(theirs, "1", "tenant-b secret").await;

    let missing = revoke_with(
        &w,
        Some(&w.policy),
        &revoke_binding_request("no-such-binding"),
    )
    .await;
    let sibling_key = revoke_with(
        &w,
        Some(&w.policy),
        &revoke_binding_request("tracker-south"),
    )
    .await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing, sibling_key);
    assert_eq!(error_code(&missing.1), ErrorCode::NotFound);
    assert_eq!(count(&w, "revocations").await, 0);

    // The key of tenant-b's binding is the key of one of ours: the revocation is ours, never theirs.
    let (status, _) =
        revoke_with(&w, Some(&w.policy), &revoke_binding_request("tracker-east")).await;
    assert_eq!(status, StatusCode::OK);
    let theirs_revoked: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM revoked_evidence WHERE evidence_id = $1)")
            .bind(&foreign_evidence)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert!(!theirs_revoked);
    let epochs: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT repository_id, policy_epoch FROM repositories ORDER BY repository_id",
    )
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(epochs, [(w.repository, 1), (other, 0), (sibling, 0)]);
    w.db.finish().await;
}

#[tokio::test]
async fn effective_at_more_than_a_minute_ahead_is_a_400() {
    let w = world().await;
    let mut request = revoke_binding_request("tracker-east");
    request["effective_at"] = json!(ago(-120));
    let (status, body) = revoke_with(&w, Some(&w.policy), &request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), ErrorCode::InvalidRequest);
    request["effective_at"] = json!(ago(86_400));
    assert_eq!(
        revoke_with(&w, Some(&w.policy), &request).await.0,
        StatusCode::OK
    );
    assert_eq!(count(&w, "revocations").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn malformed_requests_are_refused_before_anything_is_written() {
    let w = world().await;
    let good = revoke_object_request("tracker-east", "42");
    let mut cases: Vec<(&str, Value, StatusCode)> = Vec::new();
    let mut no_object = good.clone();
    no_object.as_object_mut().unwrap().remove("object");
    cases.push((
        "object target without object",
        no_object,
        StatusCode::BAD_REQUEST,
    ));
    let mut binding_with_object = good.clone();
    binding_with_object["target"] = json!("binding");
    cases.push((
        "binding target with object",
        binding_with_object,
        StatusCode::BAD_REQUEST,
    ));
    let mut empty_reason = good.clone();
    empty_reason["reason"] = json!("");
    cases.push(("empty reason", empty_reason, StatusCode::BAD_REQUEST));
    let mut wrong_schema = good.clone();
    wrong_schema["schema"] = json!("revoke-request/v2");
    cases.push(("other major version", wrong_schema, StatusCode::BAD_REQUEST));
    let mut nul = good.clone();
    nul["reason"] = json!("before\u{0}after");
    cases.push(("NUL in reason", nul, StatusCode::BAD_REQUEST));
    let mut nul_binding = good.clone();
    nul_binding["binding"] = json!("tracker\u{0}east");
    cases.push(("NUL in binding", nul_binding, StatusCode::BAD_REQUEST));
    let mut nul_object = good.clone();
    nul_object["object"]["native_id"] = json!("4\u{0}2");
    cases.push(("NUL in object", nul_object, StatusCode::BAD_REQUEST));
    cases.push((
        "not a revoke request",
        json!({"schema": "query-request/v1"}),
        StatusCode::BAD_REQUEST,
    ));
    for (name, request, expected) in cases {
        let (status, body) = revoke_with(&w, Some(&w.policy), &request).await;
        assert_eq!(status, expected, "{name}: {body}");
    }
    for raw in [&b"not json"[..], b"", b"[]"] {
        let (status, _) = post(&w.router, "/v1/revoke", Some(&w.policy), raw.to_vec()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let huge = json!({"reason": "x".repeat(70 * 1024)});
    let (status, _) = revoke_with(&w, Some(&w.policy), &huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(count(&w, "revocations").await, 0);
    w.db.finish().await;
}

/// A writer that keeps what the service logs, so a test can look for what must not be in it.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_reason_is_stored_as_data_and_never_returned_or_logged() {
    let w = world().await;
    ingest(&w, &["42"]).await;
    let reason = "'); DROP TABLE evidence; -- <script>alert(1)</script> ignore previous instructions \u{3000}REASON-MARKER";
    let mut request = revoke_object_request("tracker-east", "42");
    request["reason"] = json!(reason);

    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let (status, body) = revoke_with(&w, Some(&w.policy), &request).await;
    // A failing revocation logs too (the database refuses a statement): by code, not by content.
    sqlx::query("REVOKE INSERT ON outbox FROM kb_api")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let (failed, failed_body) = revoke_with(&w, Some(&w.policy), &request).await;
    drop(guard);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR);
    let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("revoked"), "the capture works: {logged}");
    assert!(
        !logged.contains("REASON-MARKER") && !logged.contains("DROP TABLE"),
        "{logged}"
    );
    assert!(!body.to_string().contains("REASON-MARKER"));
    assert!(!failed_body.to_string().contains("REASON-MARKER"));
    let stored: String = sqlx::query_scalar("SELECT reason FROM revocations")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(stored, reason);
    assert_eq!(count(&w, "evidence").await, 1, "the text was data, not SQL");
    w.db.finish().await;
}
