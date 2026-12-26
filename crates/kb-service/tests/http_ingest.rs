#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `POST /v1/ingest` through the real router and a real database. The data is synthetic.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{app, ingest_item, ingest_request, post, post_json};
use kb_contract::schema_tag::decode;
use kb_contract::{ErrorCode, ErrorResponse, IngestResponse, IngestStatus};
use serde_json::{Value, json};

struct World {
    db: TestDb,
    repository: i64,
    token: String,
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    let token = db.connector("tenant-a", binding).await;
    World {
        db,
        repository,
        token,
    }
}

async fn count(w: &World, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn ingest(w: &World, items: &[Value]) -> (StatusCode, Value) {
    post_json(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&w.token),
        &ingest_request(items),
    )
    .await
}

fn error_code(body: &Value) -> ErrorCode {
    decode::<ErrorResponse>(body).unwrap().error.code
}

#[tokio::test]
async fn an_item_is_written_and_queued_for_indexing() {
    let w = world().await;
    let (status, body) = ingest(&w, &[ingest_item("42", "Order events carry orderId.")]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: IngestResponse = decode(&body).unwrap();
    assert_eq!(response.items.len(), 1);
    assert_eq!(
        response.items.first().unwrap().status,
        IngestStatus::Created
    );
    assert_eq!(count(&w, "evidence").await, 1);
    let (state, kind, repository): (String, String, i64) =
        sqlx::query_as("SELECT state, kind, repository_id FROM outbox")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), kind.as_str(), repository),
        ("pending", "index", w.repository)
    );
    let epoch: i64 = sqlx::query_scalar("SELECT policy_epoch FROM evidence")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(epoch, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn sending_the_same_item_again_is_unchanged_and_queues_nothing() {
    let w = world().await;
    let item = ingest_item("42", "text");
    ingest(&w, std::slice::from_ref(&item)).await;
    let (status, body) = ingest(&w, std::slice::from_ref(&item)).await;
    assert_eq!(status, StatusCode::OK);
    let response: IngestResponse = decode(&body).unwrap();
    assert_eq!(
        response.items.first().unwrap().status,
        IngestStatus::Unchanged
    );
    assert_eq!(count(&w, "outbox").await, 1);
    assert_eq!(count(&w, "acl_checks").await, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn a_reader_token_cannot_ingest() {
    let w = world().await;
    let reader =
        w.db.reader("tenant-a", w.repository, &["review"], &["self"])
            .await;
    let (status, body) = post_json(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&reader),
        &ingest_request(&[ingest_item("42", "text")]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_code(&body), ErrorCode::Forbidden);
    assert_eq!(count(&w, "evidence").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn no_token_or_a_wrong_one_is_a_401_and_writes_nothing() {
    let w = world().await;
    let router = app(&w.db, 5000);
    let body = serde_json::to_vec(&ingest_request(&[ingest_item("42", "text")])).unwrap();
    let (a, bytes_a) = post(&router, "/v1/ingest", None, body.clone()).await;
    let (b, bytes_b) = post(&router, "/v1/ingest", Some("wrong"), body).await;
    assert_eq!((a, b), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED));
    assert_eq!(bytes_a, bytes_b);
    assert_eq!(count(&w, "evidence").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn one_conflicting_item_rejects_the_whole_batch() {
    let w = world().await;
    ingest(&w, &[ingest_item("3", "original")]).await;
    let mut changed = ingest_item("3", "changed");
    changed["content_digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    let (status, body) = ingest(&w, &[ingest_item("1", "a"), ingest_item("2", "b"), changed]).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), ErrorCode::Conflict);
    assert_eq!(count(&w, "evidence").await, 1);
    assert_eq!(count(&w, "outbox").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn an_item_for_another_binding_is_a_403_and_nothing_is_written() {
    let w = world().await;
    w.db.binding(
        w.repository,
        "tracker-west",
        ("tracker", "tracker-west.example.invalid"),
        3600,
    )
    .await;
    let mut foreign = ingest_item("2", "b");
    foreign["binding"] = json!("tracker-west");
    foreign["source"]["instance"] = json!("tracker-west.example.invalid");
    let (status, body) = ingest(&w, &[ingest_item("1", "a"), foreign]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_code(&body), ErrorCode::Forbidden);
    assert_eq!(count(&w, "evidence").await, 0);
    assert_eq!(count(&w, "outbox").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn too_many_items_a_malformed_body_and_a_future_schema_are_400s() {
    let w = world().await;
    let router = app(&w.db, 5000);
    let many: Vec<Value> = (0..101).map(|i| ingest_item(&i.to_string(), "x")).collect();
    let marker = "LEAK-MARKER-77c";
    let mut future = ingest_request(&[ingest_item("1", "x")]);
    future["schema"] = json!("ingest-request/v2");
    let cases: Vec<(Vec<u8>, ErrorCode)> = vec![
        (
            serde_json::to_vec(&ingest_request(&many)).unwrap(),
            ErrorCode::InvalidRequest,
        ),
        (
            serde_json::to_vec(&ingest_request(&[])).unwrap(),
            ErrorCode::InvalidRequest,
        ),
        (
            format!("{{\"items\": \"{marker}").into_bytes(),
            ErrorCode::InvalidRequest,
        ),
        (
            serde_json::to_vec(
                &json!({"schema": "ingest-request/v1", "items": [{"content": marker}]}),
            )
            .unwrap(),
            ErrorCode::InvalidRequest,
        ),
        (
            serde_json::to_vec(&future).unwrap(),
            ErrorCode::UnsupportedSchemaVersion,
        ),
    ];
    for (body, code) in cases {
        let (status, bytes) = post(&router, "/v1/ingest", Some(&w.token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!String::from_utf8_lossy(&bytes).contains(marker));
        assert_eq!(error_code(&serde_json::from_slice(&bytes).unwrap()), code);
    }
    assert_eq!(count(&w, "evidence").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_body_over_the_limit_is_a_413_and_writes_nothing() {
    let w = world().await;
    let (status, bytes) = post(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&w.token),
        vec![b' '; 8 * 1024 * 1024 + 1],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        error_code(&serde_json::from_slice(&bytes).unwrap()),
        ErrorCode::PayloadTooLarge
    );
    assert_eq!(count(&w, "evidence").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_check_dated_far_ahead_is_a_400_and_nothing_is_written() {
    let w = world().await;
    let mut item = ingest_item("1", "a");
    item["acl_checked_at"] = json!(common::http::ago(-7200));
    let (status, body) = ingest(&w, &[ingest_item("0", "b"), item]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), ErrorCode::InvalidRequest);
    assert_eq!(count(&w, "evidence").await, 0);
    w.db.finish().await;
}

/// `words` distinct 8-letter words, so the text can not be squeezed by the full-text index.
fn unique_words(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 16);
    let mut n: u64 = 0;
    while text.len() < bytes {
        text.push_str(&format!("{n:08x} "));
        n += 1;
    }
    text.truncate(bytes);
    text
}

#[tokio::test]
async fn a_body_over_512_kib_is_refused_for_the_whole_batch_and_exactly_512_kib_is_not() {
    let w = world().await;
    let marker = unique_words(1_300_000);
    let (status, body) = ingest(&w, &[ingest_item("1", "small"), ingest_item("2", &marker)]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), ErrorCode::InvalidRequest);
    assert!(!body.to_string().contains("00000010"));
    assert_eq!(count(&w, "evidence").await, 0);
    let (status, _) = ingest(&w, &[ingest_item("3", &unique_words(512 * 1024 + 1))]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = ingest(&w, &[ingest_item("4", &unique_words(512 * 1024))]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(count(&w, "evidence").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn the_whole_request_is_limited_to_8_mib_whatever_each_item_holds() {
    let w = world().await;
    let big = unique_words(512 * 1024);
    let batch =
        |n: usize| -> Vec<Value> { (0..n).map(|i| ingest_item(&i.to_string(), &big)).collect() };
    // 16 items of 512 KiB are 8 MiB of content alone, so with their metadata the body is over the limit.
    let (status, body) = ingest(&w, &batch(16)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), ErrorCode::PayloadTooLarge);
    assert_eq!(count(&w, "evidence").await, 0);
    // 15 items of the largest allowed size are under it.
    let (status, body) = ingest(&w, &batch(15)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(count(&w, "evidence").await, 15);
    w.db.finish().await;
}
