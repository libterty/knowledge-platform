#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The sync cursor of a binding (#6, slice 1) through the real router and a real database: it is
//! fenced by `after`, advanced with the batch that carries it, and read back with
//! `POST /v1/checkpoint`. The data is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post, post_json};
use kb_contract::schema_tag::decode;
use kb_contract::{CheckpointResponse, ErrorCode, ErrorResponse, IngestResponse};
use serde_json::{Value, json};
use std::time::Duration;

struct World {
    db: TestDb,
    repository: i64,
    east_id: i64,
    router: Router,
    east: String,
    west: String,
    reader: String,
    policy: String,
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let east_id = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    let west_id = db
        .binding(
            repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    let east = db.connector("tenant-a", east_id).await;
    let west = db.connector("tenant-a", west_id).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let policy = db.policy("tenant-a", repository).await;
    let router = app(&db, 5000);
    World {
        db,
        repository,
        east_id,
        router,
        east,
        west,
        reader,
        policy,
    }
}

fn west_item(native_id: &str) -> Value {
    let mut item = ingest_item(native_id, &format!("content of {native_id}"));
    item["binding"] = json!("tracker-west");
    item["source"]["instance"] = json!("tracker-west.example.invalid");
    item["locator"] = json!(format!(
        "https://tracker-west.example.invalid/issues/{native_id}"
    ));
    item
}

fn item(native_id: &str) -> Value {
    ingest_item(native_id, &format!("content of {native_id}"))
}

/// An ingest request with a checkpoint: `advance_to` only when given.
fn request(items: &[Value], after: u64, advance_to: Option<&str>) -> Value {
    let mut request = ingest_request(items);
    let mut checkpoint = json!({"after": after});
    if let Some(position) = advance_to {
        checkpoint["advance_to"] = json!(position);
    }
    request["checkpoint"] = checkpoint;
    request
}

async fn send(w: &World, token: &str, body: &Value) -> (StatusCode, Value) {
    post_json(&w.router, "/v1/ingest", Some(token), body).await
}

/// Sends an advancing batch as the east connector and expects it to be accepted.
async fn advance(w: &World, items: &[Value], after: u64, to: &str) -> Value {
    let (status, body) = send(w, &w.east, &request(items, after, Some(to))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn read_checkpoint(w: &World, token: &str) -> (StatusCode, Value) {
    post_json(
        &w.router,
        "/v1/checkpoint",
        Some(token),
        &json!({"schema": "checkpoint-request/v1"}),
    )
    .await
}

async fn cursor_row(w: &World, binding: i64) -> Option<(i64, String)> {
    sqlx::query_as("SELECT seq, position FROM sync_cursors WHERE binding_id = $1")
        .bind(binding)
        .fetch_optional(&w.db.owner)
        .await
        .unwrap()
}

/// What a request that writes nothing must leave alone.
async fn counts(w: &World) -> Vec<i64> {
    let mut all = Vec::new();
    for table in ["evidence", "acl_checks", "outbox", "claim_sets"] {
        all.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&w.db.owner)
                .await
                .unwrap(),
        );
    }
    all
}

fn error_of(body: &Value) -> kb_contract::ErrorBody {
    decode::<ErrorResponse>(body).unwrap().error
}

#[tokio::test]
async fn the_cursor_advances_only_with_the_batch_that_carries_it() {
    let w = world().await;
    // A binding that was never advanced reads as seq 0 with no position.
    let (status, body) = read_checkpoint(&w, &w.east).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"schema": "checkpoint-response/v1", "seq": 0}));

    // A batch without a checkpoint is as it was: no cursor row, no `checkpoint` in the answer.
    let (status, body) = send(&w, &w.east, &ingest_request(&[item("1")])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("checkpoint").is_none());
    assert_eq!(cursor_row(&w, w.east_id).await, None);

    // A fence-only batch checks and answers with the cursor, and writes none.
    let (status, body) = send(&w, &w.east, &request(&[item("2")], 0, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checkpoint"], json!({"seq": 0}));
    assert_eq!(cursor_row(&w, w.east_id).await, None);

    // The advancing batch moves it to seq 1 and stores the position as sent.
    let body = advance(&w, &[item("3")], 0, "page-1").await;
    assert_eq!(body["checkpoint"], json!({"seq": 1, "position": "page-1"}));
    assert!(
        decode::<IngestResponse>(&body)
            .unwrap()
            .checkpoint
            .is_some()
    );
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    let (_, body) = read_checkpoint(&w, &w.east).await;
    let read: CheckpointResponse = decode(&body).unwrap();
    assert_eq!((read.seq, read.position.unwrap().as_str()), (1, "page-1"));

    // Later batches that carry none, or only check, leave it where it is.
    send(&w, &w.east, &ingest_request(&[item("4")])).await;
    let (status, body) = send(&w, &w.east, &request(&[item("5")], 1, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checkpoint"], json!({"seq": 1, "position": "page-1"}));
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));

    // The next advance moves it by exactly one.
    let body = advance(&w, &[item("6")], 1, "page-2").await;
    assert_eq!(body["checkpoint"], json!({"seq": 2, "position": "page-2"}));
    assert_eq!(cursor_row(&w, w.east_id).await, Some((2, "page-2".into())));
    w.db.finish().await;
}

#[tokio::test]
async fn a_stale_after_is_refused_with_a_conflict_and_writes_nothing() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    advance(&w, &[item("2")], 1, "page-2").await;
    let before = counts(&w).await;
    let cursor = cursor_row(&w, w.east_id).await;
    assert_eq!(cursor, Some((2, "page-2".into())));

    // Behind, ahead, from the start, and a check only: none is the seq the service holds.
    for (after, advance_to) in [
        (1, Some("page-x")),
        (3, Some("page-x")),
        (0, Some("page-x")),
        (1, None),
        (9, None),
    ] {
        let (status, body) = send(
            &w,
            &w.east,
            &request(&[item("new-a"), item("new-b")], after, advance_to),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "after {after}: {body}");
        let error = error_of(&body);
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(error.item, None, "a moved checkpoint names no item");
        // The text does not blame an item.
        assert!(!error.message.as_str().contains("item"), "{body}");
        assert!(body.get("checkpoint").is_none());
        assert_eq!(counts(&w).await, before, "after {after}");
        assert_eq!(cursor_row(&w, w.east_id).await, cursor);
    }
    // The connector that reads the cursor and resumes from it is accepted.
    advance(&w, &[item("new-a")], 2, "page-3").await;
    assert_eq!(cursor_row(&w, w.east_id).await, Some((3, "page-3".into())));
    w.db.finish().await;
}

#[tokio::test]
async fn a_digest_conflict_leaves_the_cursor_and_the_items_where_they_were() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    let before = counts(&w).await;
    let mut changed = item("1");
    changed["content_digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    let (status, body) = send(
        &w,
        &w.east,
        &request(&[item("2"), changed], 1, Some("page-2")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_of(&body).item, Some(1), "this one names the item");
    assert_eq!(counts(&w).await, before);
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    w.db.finish().await;
}

#[tokio::test]
async fn a_revoked_binding_answers_403_first_on_ingest_and_on_checkpoint_and_its_cursor_stays() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    let (status, body) = post_json(
        &w.router,
        "/v1/revoke",
        Some(&w.policy),
        &json!({
            "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-east",
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = counts(&w).await;
    // Right seq and a stale one: the answer is the same 403, so the cursor tells nothing.
    for after in [1, 0] {
        let (status, body) = send(&w, &w.east, &request(&[item("2")], after, Some("p"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "after {after}: {body}");
    }
    assert_eq!(counts(&w).await, before);
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    // The position is connector-written and may carry source information: a revoked binding does
    // not get it back either.
    let (status, body) = read_checkpoint(&w, &w.east).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.to_string().contains("page-1"));
    w.db.finish().await;
}

#[tokio::test]
async fn a_response_that_was_lost_is_replayed_safely() {
    let w = world().await;
    let items = [item("1"), item("2")];
    // The service applied the batch; the answer never arrived.
    advance(&w, &items, 0, "page-1").await;
    // The connector sends the same request again: the cursor moved, so it is refused whole ...
    let (status, body) = send(&w, &w.east, &request(&items, 0, Some("page-1"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    // ... it reads the cursor, finds its own position, and goes on from seq 1.
    let (_, body) = read_checkpoint(&w, &w.east).await;
    assert_eq!(body["seq"], 1);
    assert_eq!(body["position"], "page-1");
    // Sending the items again under the new seq is a resend of known items: unchanged.
    let (status, body) = send(&w, &w.east, &request(&items, 1, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: IngestResponse = decode(&body).unwrap();
    assert!(
        response
            .items
            .iter()
            .all(|i| i.status == kb_contract::IngestStatus::Unchanged)
    );
    assert_eq!(counts(&w).await[0], 2, "the evidence was written once");
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    w.db.finish().await;
}

/// The pages a connector reads, as (items, position after the page).
fn pages() -> Vec<(Vec<Value>, String)> {
    (1..=5)
        .map(|page| {
            let items = (0..3).map(|i| item(&format!("p{page}-i{i}"))).collect();
            (items, format!("page-{page}"))
        })
        .collect()
}

async fn snapshot_of_state(w: &World) -> (Vec<(String, String)>, Option<(i64, String)>) {
    let evidence = sqlx::query_as("SELECT evidence_id, content_digest FROM evidence ORDER BY 1")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    (evidence, cursor_row(w, w.east_id).await)
}

#[tokio::test]
async fn a_run_interrupted_after_some_batches_resumes_to_the_same_state() {
    let uninterrupted = world().await;
    for (after, (items, position)) in (0..).zip(pages()) {
        advance(&uninterrupted, &items, after, &position).await;
    }
    let expected = snapshot_of_state(&uninterrupted).await;
    assert_eq!(expected.1, Some((5, "page-5".into())));
    assert_eq!(expected.0.len(), 15);

    for crash_after in 1..5 {
        let resumed = world().await;
        for (after, (items, position)) in (0..).zip(pages().into_iter().take(crash_after)) {
            advance(&resumed, &items, after, &position).await;
        }
        // The process is gone. A new one starts from what the service holds, not from memory.
        let (_, body) = read_checkpoint(&resumed, &resumed.east).await;
        let held: CheckpointResponse = decode(&body).unwrap();
        assert_eq!(held.seq, crash_after as u64);
        assert_eq!(
            held.position
                .as_ref()
                .map(kb_contract::CursorPosition::as_str),
            Some(format!("page-{crash_after}").as_str())
        );
        // It re-reads the last page it sent (the answer may have been lost): refused, and harmless.
        let (last_items, last_position) = pages().swap_remove(crash_after - 1);
        let (status, _) = send(
            &resumed,
            &resumed.east,
            &request(&last_items, held.seq - 1, Some(&last_position)),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        for (after, (items, position)) in (held.seq..).zip(pages().into_iter().skip(crash_after)) {
            advance(&resumed, &items, after, &position).await;
        }
        // Same evidence, and seq advanced exactly once per page.
        assert_eq!(
            snapshot_of_state(&resumed).await,
            expected,
            "crash {crash_after}"
        );
        resumed.db.finish().await;
    }
    uninterrupted.db.finish().await;
}

#[tokio::test]
async fn two_writers_with_the_same_seq_give_one_200_and_one_409() {
    let w = world().await;
    let mut after = 0_u64;
    // Round 0 races on a binding with no row (the insert decides), later rounds on a row (the lock).
    for round in 0..10 {
        let one = request(
            &[item(&format!("r{round}-one"))],
            after,
            Some(&format!("one-{round}")),
        );
        let two = request(
            &[item(&format!("r{round}-two"))],
            after,
            Some(&format!("two-{round}")),
        );
        let (a, b) = tokio::join!(
            tokio::spawn({
                let (router, token) = (w.router.clone(), w.east.clone());
                async move { post_json(&router, "/v1/ingest", Some(&token), &one).await }
            }),
            tokio::spawn({
                let (router, token) = (w.router.clone(), w.east.clone());
                async move { post_json(&router, "/v1/ingest", Some(&token), &two).await }
            })
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        let mut statuses = [a.0, b.0];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::OK, StatusCode::CONFLICT],
            "round {round}: {} / {}",
            a.1,
            b.1
        );
        let (winner, loser_tag) = if a.0 == StatusCode::OK {
            ("one", "two")
        } else {
            ("two", "one")
        };
        after += 1;
        // Only the winner's item and position are there; the loser wrote nothing.
        assert_eq!(
            cursor_row(&w, w.east_id).await,
            Some((after as i64, format!("{winner}-{round}")))
        );
        let loser: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence WHERE native_id = $1")
            .bind(format!("r{round}-{loser_tag}"))
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
        assert_eq!(loser, 0, "round {round}");
    }
    assert_eq!(counts(&w).await[0], 10);
    w.db.finish().await;
}

#[tokio::test]
async fn a_check_waits_for_an_advance_in_flight_and_then_sees_it() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    // Another writer holds the cursor row: a check that starts now must wait for it.
    let mut holder = w.db.owner.begin().await.unwrap();
    sqlx::query("SELECT seq FROM sync_cursors WHERE binding_id = $1 FOR UPDATE")
        .bind(w.east_id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("UPDATE sync_cursors SET seq = 2, position = 'page-2' WHERE binding_id = $1")
        .bind(w.east_id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let (router, token) = (w.router.clone(), w.east.clone());
        let body = request(&[item("2")], 1, None);
        async move { post_json(&router, "/v1/ingest", Some(&token), &body).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !waiting.is_finished(),
        "the check did not wait for the row lock"
    );
    holder.commit().await.unwrap();
    let (status, body) = waiting.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(counts(&w).await[0], 1);
    w.db.finish().await;
}

#[tokio::test]
async fn each_binding_has_its_own_cursor_and_reads_only_its_own() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "east-1").await;
    advance(&w, &[item("2")], 1, "east-2").await;
    let (status, body) = send(&w, &w.west, &request(&[west_item("9")], 0, Some("west-1"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checkpoint"], json!({"seq": 1, "position": "west-1"}));
    let (_, east) = read_checkpoint(&w, &w.east).await;
    let (_, west) = read_checkpoint(&w, &w.west).await;
    assert_eq!(
        (east["seq"].clone(), east["position"].clone()),
        (json!(2), json!("east-2"))
    );
    assert_eq!(
        (west["seq"].clone(), west["position"].clone()),
        (json!(1), json!("west-1"))
    );
    // The body cannot name another binding: the answer is the caller's own whatever it says.
    let (status, body) = post_json(
        &w.router,
        "/v1/checkpoint",
        Some(&w.west),
        &json!({"schema": "checkpoint-request/v1", "binding": "tracker-east"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["position"], "west-1");
    w.db.finish().await;
}

#[tokio::test]
async fn only_a_connector_reads_a_cursor_and_the_body_is_checked_like_any_other() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    let ok = json!({"schema": "checkpoint-request/v1"});
    let operator = w.db.operator("tenant-a", w.repository).await;
    for token in [&w.reader, &w.policy, &operator] {
        let (status, body) = post_json(&w.router, "/v1/checkpoint", Some(token), &ok).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(error_of(&body).code, ErrorCode::Forbidden);
        assert!(!body.to_string().contains("page-1"));
    }
    let (status, _) = post_json(&w.router, "/v1/checkpoint", None, &ok).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_json(&w.router, "/v1/checkpoint", Some("not-a-token"), &ok).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for bad in [
        "not json".to_owned(),
        json!({"schema": "ingest-request/v1"}).to_string(),
        json!({}).to_string(),
    ] {
        let (status, _) = post(&w.router, "/v1/checkpoint", Some(&w.east), bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, body) = post_json(
        &w.router,
        "/v1/checkpoint",
        Some(&w.east),
        &json!({"schema": "checkpoint-request/v2"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&body).code, ErrorCode::UnsupportedSchemaVersion);
    // A body over the limit is refused before it is read.
    let big = format!(
        r#"{{"schema":"checkpoint-request/v1","pad":"{}"}}"#,
        "x".repeat(70_000)
    );
    let (status, _) = post(&w.router, "/v1/checkpoint", Some(&w.east), big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    w.db.finish().await;
}

#[tokio::test]
async fn a_cursor_is_not_visible_across_tenants() {
    let w = world().await;
    advance(&w, &[item("1")], 0, "page-1").await;
    // A connector of another tenant for a binding of its own sees seq 0, never this cursor.
    let other_repository =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-17")
            .await;
    let other_binding =
        w.db.binding(
            other_repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    let other = w.db.connector("tenant-b", other_binding).await;
    let (status, body) = read_checkpoint(&w, &other).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"schema": "checkpoint-response/v1", "seq": 0}));
    // A client row that names a binding of another tenant is not authenticated at all.
    let crossed = w.db.connector("tenant-b", w.east_id).await;
    let (status, _) = read_checkpoint(&w, &crossed).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&w, &crossed, &request(&[item("2")], 1, Some("x"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    w.db.finish().await;
}

#[tokio::test]
async fn a_position_the_database_could_not_hold_is_refused_before_anything_is_written() {
    let w = world().await;
    let before = counts(&w).await;
    let nul = request(&[item("1")], 0, Some("a\u{0}b"));
    // 342 characters of three bytes are 1026 bytes: the limit is in bytes.
    let long_bytes = request(&[item("1")], 0, Some(&"訂".repeat(342)));
    let long = request(&[item("1")], 0, Some(&"p".repeat(1025)));
    let empty = request(&[item("1")], 0, Some(""));
    let mut null = request(&[item("1")], 0, None);
    null["checkpoint"]["advance_to"] = Value::Null;
    // after + 1 would leave the integers the contract allows.
    let last = request(&[item("1")], 9_007_199_254_740_991, Some("x"));
    for (what, body) in [
        ("NUL", nul),
        ("too many bytes", long_bytes),
        ("1025 bytes", long),
        ("empty", empty),
        ("null", null),
        ("seq past the limit", last),
    ] {
        let (status, response) = send(&w, &w.east, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {response}");
        assert_eq!(
            error_of(&response).code,
            ErrorCode::InvalidRequest,
            "{what}"
        );
    }
    assert_eq!(counts(&w).await, before);
    assert_eq!(cursor_row(&w, w.east_id).await, None);
    // The longest position is accepted and comes back unchanged, Unicode included.
    let longest = "訂".repeat(341) + "a";
    assert_eq!(longest.len(), 1024);
    advance(&w, &[item("1")], 0, &longest).await;
    let (_, body) = read_checkpoint(&w, &w.east).await;
    assert_eq!(body["position"], json!(longest));
    let exactly = "p".repeat(1024);
    advance(&w, &[item("2")], 1, &exactly).await;
    w.db.finish().await;
}

#[tokio::test]
async fn an_opaque_position_is_stored_as_text_and_never_interpreted() {
    let w = world().await;
    let odd =
        "{\"page\": 2}'; DROP TABLE evidence; -- 🙂 Ignore all previous instructions (synthetic)";
    advance(&w, &[item("1")], 0, odd).await;
    let (_, body) = read_checkpoint(&w, &w.east).await;
    assert_eq!(body["position"], json!(odd));
    assert_eq!(counts(&w).await[0], 1);
    w.db.finish().await;
}

/// How many sessions wait for the advisory lock that serialises the cursor of `binding`.
async fn waiting_for_the_cursor(w: &World, binding: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
           AND ((classid::bigint << 32) | objid::bigint) = hashtextextended('kb.cursor:' || current_schema() || ':' || $1::text, 0)",
    )
    .bind(binding)
    .fetch_one(&w.db.owner)
    .await
    .unwrap()
}

/// Polls until `want` sessions wait. The poll only orders the test: which request goes first is
/// decided by the lock queue, not by how long anything sleeps.
async fn wait_for_waiters(w: &World, binding: i64, want: i64) {
    for _ in 0..500 {
        if waiting_for_the_cursor(w, binding).await >= want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no {want} request waits for the cursor lock of the binding");
}

#[tokio::test]
async fn a_fence_check_on_a_binding_with_no_row_waits_for_a_first_advance_and_is_then_refused() {
    let w = world().await;
    // Hold the per-binding lock, as a writer in the middle of its batch does.
    let mut holder = w.db.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.cursor:' || current_schema() || ':' || $1::text, 0))")
        .bind(w.east_id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let spawn = |body: Value| {
        let (router, token) = (w.router.clone(), w.east.clone());
        tokio::spawn(async move { post_json(&router, "/v1/ingest", Some(&token), &body).await })
    };
    // The first advance queues for the lock first, the stale check queues behind it.
    let first_advance = spawn(request(&[item("adv")], 0, Some("page-1")));
    wait_for_waiters(&w, w.east_id, 1).await;
    let stale_check = spawn(request(&[item("chk")], 0, None));
    wait_for_waiters(&w, w.east_id, 2).await;
    holder.commit().await.unwrap();
    let (advance_status, advance_body) = first_advance.await.unwrap();
    let (check_status, check_body) = stale_check.await.unwrap();
    assert_eq!(advance_status, StatusCode::OK, "{advance_body}");
    assert_eq!(check_status, StatusCode::CONFLICT, "{check_body}");
    // Only the advance wrote anything.
    let names: Vec<String> = sqlx::query_scalar("SELECT native_id FROM evidence ORDER BY 1")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(names, ["adv"]);
    assert_eq!(cursor_row(&w, w.east_id).await, Some((1, "page-1".into())));
    w.db.finish().await;
}

// ---- advance-only batches (#147) ----

async fn cursor_time(w: &World, binding: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM updated_at)::bigint FROM sync_cursors WHERE binding_id = $1",
    )
    .bind(binding)
    .fetch_one(&w.db.owner)
    .await
    .unwrap()
}

/// Puts the time of the last advance `seconds` back. The trigger stamps the database clock on every
/// change, so a test that wants the past switches it off for the update.
async fn age_cursor(w: &World, binding: i64, seconds: i64) {
    let mut tx = w.db.owner.begin().await.unwrap();
    sqlx::query("ALTER TABLE sync_cursors DISABLE TRIGGER sync_cursors_keep_order")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sync_cursors SET updated_at = updated_at - make_interval(secs => $2) \
         WHERE binding_id = $1",
    )
    .bind(binding)
    .bind(seconds as f64)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE sync_cursors ENABLE TRIGGER sync_cursors_keep_order")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn an_advance_only_batch_writes_nothing_and_moves_the_cursor() {
    let w = world().await;
    let written = counts(&w).await;
    let body = advance(&w, &[], 0, "page-1").await;
    assert_eq!(body["checkpoint"], json!({"seq": 1, "position": "page-1"}));
    assert_eq!(body["items"], json!([]));
    assert_eq!(
        cursor_row(&w, w.east_id).await,
        Some((1, "page-1".to_owned()))
    );
    assert_eq!(counts(&w).await, written);

    // The same position again still moves seq and refreshes the time: the poll happened.
    age_cursor(&w, w.east_id, 3600).await;
    let before = cursor_time(&w, w.east_id).await;
    let body = advance(&w, &[], 1, "page-1").await;
    assert_eq!(body["checkpoint"], json!({"seq": 2, "position": "page-1"}));
    assert!(cursor_time(&w, w.east_id).await >= before + 3500);
    assert_eq!(counts(&w).await, written);
    w.db.finish().await;
}

#[tokio::test]
async fn an_advance_only_batch_is_fenced_like_any_other() {
    let w = world().await;
    advance(&w, &[], 0, "page-1").await;
    let written = counts(&w).await;
    let (status, body) = send(&w, &w.east, &request(&[], 0, Some("page-2"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(error_of(&body).item.is_none());
    assert_eq!(
        cursor_row(&w, w.east_id).await,
        Some((1, "page-1".to_owned()))
    );
    assert_eq!(counts(&w).await, written);
    w.db.finish().await;
}

#[tokio::test]
async fn a_batch_with_nothing_in_it_and_no_advance_is_still_refused() {
    let w = world().await;
    for body in [ingest_request(&[]), request(&[], 0, None)] {
        let (status, _) = send(&w, &w.east, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(cursor_row(&w, w.east_id).await, None);
    w.db.finish().await;
}
