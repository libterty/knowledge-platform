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
