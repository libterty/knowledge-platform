#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Sync gaps in `POST /v1/query` (#6 slice 4, issue #147) through the real router and a real
//! database: a binding the reader may see that never synced, or synced longer ago than its
//! freshness limit, is named in `gaps`; an ingest that advances the cursor makes it fresh. The data
//! is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{app, ingest_item, ingest_request, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use serde_json::json;

struct World {
    db: TestDb,
    repository: i64,
    router: Router,
    connector: String,
    reader: String,
}

/// tenant-a, repo-17 with the binding `tracker-east` (purpose `review`) made the way an operator
/// would, so it has the default freshness limit and has never synced.
async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let east = operator_binding(&db, repository, "tracker-east", "review").await;
    let connector = db.connector("tenant-a", east).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let router = app(&db, 5000);
    World {
        db,
        repository,
        router,
        connector,
        reader,
    }
}

async fn operator_binding(db: &TestDb, repository: i64, key: &str, purpose: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO source_bindings (repository_id, binding_key, config_version, provider, source_instance, \
         owner, purposes, region, retention_policy, max_permission_age_seconds) \
         VALUES ($1, $2, 1, 'tracker', $3, 'team-a', ARRAY[$4], 'region-a', 'standard', 3600) \
         RETURNING binding_id",
    )
    .bind(repository)
    .bind(key)
    .bind(format!("{key}.example.invalid"))
    .bind(purpose)
    .fetch_one(&db.owner)
    .await
    .unwrap()
}

async fn ask(w: &World) -> QueryResponse {
    let request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    decode(&body).unwrap()
}

fn gap_texts(response: &QueryResponse) -> Vec<&str> {
    response.gaps.iter().map(|g| g.as_str()).collect()
}

/// One advancing batch from the east connector: the cursor moves to `after + 1`.
async fn sync_once(w: &World, after: u64) {
    let mut request = ingest_request(&[ingest_item("1", "Order events carry orderId.")]);
    request["checkpoint"] = json!({"after": after, "advance_to": format!("page-{after}")});
    let (status, body) = post_json(&w.router, "/v1/ingest", Some(&w.connector), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Makes the last advance of every cursor older by `seconds`. The trigger stamps the database
/// clock on every change, so a test that wants the past has to switch it off.
async fn age_cursors(w: &World, seconds: i64) {
    let mut tx = w.db.owner.begin().await.unwrap();
    sqlx::query("ALTER TABLE sync_cursors DISABLE TRIGGER sync_cursors_keep_order")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE sync_cursors SET updated_at = updated_at - make_interval(secs => $1)")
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
async fn a_binding_that_never_synced_is_named_and_the_answer_is_incomplete() {
    let w = world().await;
    let response = ask(&w).await;
    assert!(!response.complete);
    assert_eq!(gap_texts(&response), ["sync_never binding=tracker-east"]);
    w.db.finish().await;
}

#[tokio::test]
async fn an_ingest_that_advances_the_cursor_makes_the_binding_fresh() {
    let w = world().await;
    sync_once(&w, 0).await;
    let response = ask(&w).await;
    assert!(response.complete, "{:?}", response.gaps);
    assert!(response.gaps.is_empty());
    assert_eq!(response.items.len(), 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_batch_without_a_checkpoint_does_not_count_as_a_sync() {
    let w = world().await;
    let request = ingest_request(&[ingest_item("1", "Order events carry orderId.")]);
    let (status, _) = post_json(&w.router, "/v1/ingest", Some(&w.connector), &request).await;
    assert_eq!(status, StatusCode::OK);
    let response = ask(&w).await;
    assert_eq!(gap_texts(&response), ["sync_never binding=tracker-east"]);
    assert_eq!(response.items.len(), 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_binding_past_its_limit_is_named_with_its_last_sync_until_it_syncs_again() {
    let w = world().await;
    sync_once(&w, 0).await;
    // The default limit is a day: two days ago is stale.
    age_cursors(&w, 2 * 86_400).await;
    let synced: String = sqlx::query_scalar(
        "SELECT to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') FROM sync_cursors",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    let response = ask(&w).await;
    assert!(!response.complete);
    assert_eq!(
        gap_texts(&response),
        [format!(
            "sync_stale last_sync={synced} binding=tracker-east"
        )]
    );
    // Its evidence is still answered: the gap says how old, it does not hide anything.
    assert_eq!(response.items.len(), 1);

    sync_once(&w, 1).await;
    assert!(ask(&w).await.complete);
    w.db.finish().await;
}

#[tokio::test]
async fn a_shorter_limit_set_by_the_owner_is_used() {
    let w = world().await;
    sync_once(&w, 0).await;
    sqlx::query("UPDATE source_bindings SET freshness_limit_seconds = 600")
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert!(ask(&w).await.complete);
    age_cursors(&w, 601).await;
    assert_eq!(ask(&w).await.gaps.len(), 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_binding_the_reader_may_not_see_is_not_named_and_not_counted() {
    let w = world().await;
    sync_once(&w, 0).await;
    // Stale bindings the reader's purpose or tenant does not reach.
    operator_binding(&w.db, w.repository, "wiki-private", "audit").await;
    let other =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-17")
            .await;
    operator_binding(&w.db, other, "tracker-foreign", "review").await;

    let response = ask(&w).await;
    assert!(response.complete, "{:?}", response.gaps);
    assert!(response.gaps.is_empty());
    let text = serde_json::to_string(&response.gaps).unwrap();
    assert!(!text.contains("wiki-private") && !text.contains("tracker-foreign"));

    // A binding the reader may see is still named next to them, and nothing is counted.
    operator_binding(&w.db, w.repository, "tracker-west", "review").await;
    let response = ask(&w).await;
    assert_eq!(gap_texts(&response), ["sync_never binding=tracker-west"]);
    w.db.finish().await;
}

#[tokio::test]
async fn the_gap_does_not_depend_on_what_the_query_asked() {
    let w = world().await;
    sync_once(&w, 0).await;
    operator_binding(&w.db, w.repository, "tracker-west", "review").await;
    let mut seen = Vec::new();
    for extra in [
        json!({}),
        json!({"text": "nothing matches this"}),
        json!({"limit": 1}),
    ] {
        let mut request = query_request("repo-17", &extra);
        request["recipients"] = json!([{"type": "person"}]);
        let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: QueryResponse = decode(&body).unwrap();
        seen.push(
            response
                .gaps
                .iter()
                .map(|g| g.as_str().to_owned())
                .collect::<Vec<_>>(),
        );
    }
    assert!(
        seen.iter()
            .all(|g| g == &["sync_never binding=tracker-west"]),
        "{seen:?}"
    );
    w.db.finish().await;
}

/// Asks with extra request fields and returns the answer and its gaps as text.
async fn gaps_with(w: &World, extra: &serde_json::Value) -> (QueryResponse, Vec<String>) {
    let mut request = query_request("repo-17", extra);
    request["recipients"] = json!([{"type": "person"}]);
    let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    let gaps = response
        .gaps
        .iter()
        .map(|g| g.as_str().to_owned())
        .collect();
    (response, gaps)
}

#[tokio::test]
async fn a_revoked_binding_stops_being_reported_and_the_answer_is_complete() {
    let w = world().await;
    sync_once(&w, 0).await;
    age_cursors(&w, 2 * 86_400).await;
    let (_, before) = gaps_with(&w, &json!({})).await;
    assert_eq!(before.len(), 1, "{before:?}");

    let policy = w.db.policy("tenant-a", w.repository).await;
    let revoke = json!({
        "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-east",
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(5)
    });
    let (status, body) = post_json(&w.router, "/v1/revoke", Some(&policy), &revoke).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (response, after) = gaps_with(&w, &json!({})).await;
    assert!(after.is_empty(), "{after:?}");
    assert!(response.complete);
    w.db.finish().await;
}

#[tokio::test]
async fn a_replay_with_as_of_carries_no_sync_gaps() {
    let w = world().await;
    // The binding never synced: a current query names it.
    assert_eq!(gaps_with(&w, &json!({})).await.1.len(), 1);
    // A replay at a past time says nothing about today's freshness.
    let (response, gaps) = gaps_with(&w, &json!({"as_of": common::http::ago(60)})).await;
    assert!(gaps.is_empty(), "{gaps:?}");
    assert!(response.complete);
    w.db.finish().await;
}

#[tokio::test]
async fn a_poll_that_found_nothing_keeps_the_binding_fresh_with_an_advance_only_batch() {
    let w = world().await;
    sync_once(&w, 0).await;
    age_cursors(&w, 2 * 86_400).await;
    assert_eq!(gaps_with(&w, &json!({})).await.1.len(), 1);

    let mut request = ingest_request(&[]);
    request["checkpoint"] = json!({"after": 1, "advance_to": "page-0"});
    let (status, body) = post_json(&w.router, "/v1/ingest", Some(&w.connector), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (response, gaps) = gaps_with(&w, &json!({})).await;
    assert!(gaps.is_empty(), "{gaps:?}");
    assert!(response.complete);
    w.db.finish().await;
}
