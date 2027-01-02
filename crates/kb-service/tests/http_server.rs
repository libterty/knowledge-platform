#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! What only a real socket shows: a client that sends the headers and then stops.

mod common;
use common::TestDb;
use kb_service::http::{AppState, router};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn stalled_request(db: &TestDb, path: &str, token: &str) -> (String, Duration) {
    let state = AppState {
        body_read_timeout: Duration::from_millis(300),
        ..AppState::new(db.api.clone(), 5000)
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router(state)).await });
    let mut socket = TcpStream::connect(addr).await.unwrap();
    // 1000 bytes announced, 1 sent.
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {token}\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{{"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    let started = Instant::now();
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut answer))
        .await
        .expect("the server answered a stalled body")
        .unwrap();
    server.abort();
    (
        String::from_utf8_lossy(&answer).into_owned(),
        started.elapsed(),
    )
}

#[tokio::test]
async fn a_body_that_never_arrives_is_answered_with_a_408_and_a_fixed_message() {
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
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let connector = db.connector("tenant-a", binding).await;
    for (path, token) in [("/v1/query", &reader), ("/v1/ingest", &connector)] {
        let (answer, elapsed) = stalled_request(&db, path, token).await;
        assert!(answer.starts_with("HTTP/1.1 408"), "{path}: {answer}");
        assert!(
            answer.contains("the request body was not received in time"),
            "{answer}"
        );
        assert!(!answer.contains(token), "{answer}");
        assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    }
    db.finish().await;
}

/// Sends a query whose body arrives in two parts, `delay` apart. Returns what the server answered
/// and when.
async fn slow_query(
    state: AppState,
    token: &str,
    request: &serde_json::Value,
    delay: Duration,
) -> (String, Duration) {
    let body = serde_json::to_vec(request).unwrap();
    let (first, rest) = body.split_at(body.len() / 2);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router(state)).await });
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /v1/query HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let started = Instant::now();
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(first).await.unwrap();
    let rest = rest.to_vec();
    let (mut read, mut write) = socket.into_split();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = write.write_all(&rest).await; // the server may have answered and closed already
        write
    });
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), read.read_to_end(&mut answer))
        .await
        .expect("the server answered")
        .unwrap();
    let elapsed = started.elapsed();
    writer.abort();
    server.abort();
    (String::from_utf8_lossy(&answer).into_owned(), elapsed)
}

#[tokio::test]
async fn a_body_that_arrives_after_the_requests_own_deadline_is_a_503_and_not_an_answer() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let token = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    // The caller is looked up before the body is read. The pool is closed after that lookup and
    // before the body is complete, so any query after the late body fails as a 500; the 503 shows
    // none was issued.
    let pool = db.api_pool(1);
    let closer = {
        let pool = pool.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            pool.close().await;
        })
    };
    let request = common::http::query_request("repo-17", &serde_json::json!({"deadline_ms": 200}));
    let (answer, elapsed) = slow_query(
        AppState::new(pool.clone(), 5000),
        &token,
        &request,
        Duration::from_millis(600),
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(
        answer.to_ascii_lowercase().contains("retry-after: 1"),
        "{answer}"
    );
    assert!(answer.contains(r#"{"error":"unavailable"}"#), "{answer}");
    assert!(
        elapsed >= Duration::from_millis(550),
        "answered before the body was complete: {elapsed:?}"
    );
    closer.await.unwrap();
    db.finish().await;
}

#[tokio::test]
async fn a_body_slower_than_the_server_cap_is_a_408_at_the_cap() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let token = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    // The cap is 300 ms; the general body timeout (10 s) is much longer; the body takes 1.5 s.
    let request = common::http::query_request("repo-17", &serde_json::json!({}));
    let (answer, elapsed) = slow_query(
        AppState::new(db.api.clone(), 300),
        &token,
        &request,
        Duration::from_millis(1500),
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    assert!(elapsed < Duration::from_millis(1200), "{elapsed:?}");
    db.finish().await;
}
