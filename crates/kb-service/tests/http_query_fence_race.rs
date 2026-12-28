#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A snapshot that is fenced while a query pinned to it is running. The data is synthetic.
//!
//! To make that moment happen on purpose the test pauses the query between its two permission
//! reads, the way `http_policy_changed` does: the query runs on a connection whose search_path puts
//! a `floor(numeric)` of the test's own ahead of the built-in one. The query asks the database for
//! the time once before its first read and once between the reads; the second call waits for an
//! advisory lock the test holds, and the test fences the snapshot meanwhile.
//!
//! The query code is the production code. If it stops calling `floor` the way it does now, the
//! test fails instead of passing by luck.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{app_with_pool, ingest_item, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::evidence::write_evidence;
use kb_service::db::snapshots::create_building;
use kb_service::worker::{Outcome, run_once};
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;

const PAUSE_OBJECT: i32 = 9;
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct World {
    db: TestDb,
    reader: String,
    hooked: sqlx::PgPool,
    key: i32,
    generation: i64,
}

async fn world() -> World {
    world_with(0).await
}

/// The generation holds the edge 43 -> 42 and `more` further edges into 42.
async fn world_with(more: usize) -> World {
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
    let scope = TenantScope::for_tests("tenant-a");
    let item = serde_json::from_value(ingest_item("42", "content of 42")).unwrap();
    write_evidence(&scope, &db.api, binding, &item)
        .await
        .unwrap();
    // Issue 43 refers to issue 42, so the generation holds one edge.
    let item = serde_json::from_value(ingest_item("43", "content of 43")).unwrap();
    let claim = write_evidence(&scope, &db.api, binding, &item)
        .await
        .unwrap()
        .evidence_id;
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(&claim)
    .bind(repository)
    .execute(&db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', '43', 'issue', '42', 'refers_to', 'resolved', 1, $2, 1)",
    )
    .bind(repository)
    .bind(&claim)
    .execute(&db.api)
    .await
    .unwrap();
    for n in 0..more {
        let item = serde_json::from_value(ingest_item(
            &format!("n{n:02}"),
            &format!("content of n{n:02}"),
        ))
        .unwrap();
        let claim = write_evidence(&scope, &db.api, binding, &item)
            .await
            .unwrap()
            .evidence_id;
        sqlx::query(
            "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
        )
        .bind(&claim)
        .bind(repository)
        .execute(&db.api)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, \
                 rel_type, resolution, confidence, evidence_id, claim_set) \
             VALUES ($1, 'issue', $2, 'issue', '42', 'refers_to', 'resolved', 1, $3, 1)",
        )
        .bind(repository)
        .bind(format!("n{n:02}"))
        .bind(&claim)
        .execute(&db.api)
        .await
        .unwrap();
    }
    let mut tx = db.api.begin().await.unwrap();
    let generation = create_building(&scope, &mut tx, repository, SHA, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    while run_once(&db.worker).await.unwrap() != Outcome::Idle {}
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let key: i32 = sqlx::query_scalar("SELECT hashtext($1) & 2147483647")
        .bind(&db.schema)
        .fetch_one(&db.owner)
        .await
        .unwrap();
    let hook = format!(
        "CREATE FUNCTION floor(numeric) RETURNS numeric LANGUAGE plpgsql AS $$ \
         DECLARE n int; \
         BEGIN \
             UPDATE hook SET calls = calls + 1 RETURNING calls INTO n; \
             IF n = 2 THEN PERFORM pg_advisory_xact_lock_shared({key}, {PAUSE_OBJECT}); END IF; \
             RETURN pg_catalog.floor($1); \
         END $$"
    );
    for ddl in [
        "CREATE TABLE hook (calls int NOT NULL)".to_owned(),
        "INSERT INTO hook VALUES (0)".to_owned(),
        "GRANT SELECT, UPDATE ON hook TO kb_api".to_owned(),
        hook,
    ] {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&db.owner)
            .await
            .unwrap();
    }
    let options = PgConnectOptions::from_str(&std::env::var("KB_API_DATABASE_URL").unwrap())
        .unwrap()
        .options([("search_path", format!("{}, pg_catalog", db.schema))]);
    let hooked = PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(options);
    World {
        db,
        reader,
        hooked,
        key,
        generation,
    }
}

/// What the query names: a snapshot, or nothing (it then reads the latest ready generation).
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Pinned,
    Unpinned,
    /// A text query: it reads no neighbors.
    Text,
}

fn request(generation: i64, ask: Ask) -> serde_json::Value {
    let extra = match ask {
        Ask::Pinned => {
            json!({"recipients": [{"type": "person"}], "snapshot": {"generation": generation}})
        }
        Ask::Unpinned => json!({"recipients": [{"type": "person"}], "limit": 100, "objects": [
            {"type": "issue", "native_id": "42", "revision": "3"}]}),
        Ask::Text => json!({"recipients": [{"type": "person"}], "text": "content"}),
    };
    query_request("repo-17", &extra)
}

fn gaps(response: &QueryResponse) -> Vec<&str> {
    response
        .gaps
        .iter()
        .map(kb_contract::NonEmpty::as_str)
        .collect()
}

/// Runs a pinned query that stops at the pause, optionally fences the snapshot while it is
/// stopped, lets it go on, and returns its answer.
async fn query_with_the_pause(w: &World, fence: bool, ask: Ask) -> QueryResponse {
    query_with_the_pause_and(w, fence, ask, None).await
}

/// Like [`query_with_the_pause`]; `during` is a statement the owner runs while the query is stopped.
async fn query_with_the_pause_and(
    w: &World,
    fence: bool,
    ask: Ask,
    during: Option<&str>,
) -> QueryResponse {
    sqlx::query("UPDATE hook SET calls = 0")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let mut holder = w.db.owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1, $2)")
        .bind(w.key)
        .bind(PAUSE_OBJECT)
        .execute(&mut *holder)
        .await
        .unwrap();
    let query = {
        let (hooked, reader, generation) = (w.hooked.clone(), w.reader.clone(), w.generation);
        tokio::spawn(async move {
            let router = app_with_pool(hooked, 20_000);
            post_json(
                &router,
                "/v1/query",
                Some(&reader),
                &request(generation, ask),
            )
            .await
        })
    };
    let mut waiting = 0_i64;
    for _ in 0..200 {
        waiting = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND classid = $1::oid AND objid = $2::oid AND objsubid = 2",
        )
        .bind(w.key)
        .bind(PAUSE_OBJECT)
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(waiting, 1, "the query never reached the pause");
    if let Some(statement) = during {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(&w.db.owner)
            .await
            .unwrap();
    }
    if fence {
        sqlx::query("UPDATE snapshots SET state = 'fenced' WHERE generation = $1")
            .bind(w.generation)
            .execute(&w.db.owner)
            .await
            .unwrap();
    }
    sqlx::query("SELECT pg_advisory_unlock($1, $2)")
        .bind(w.key)
        .bind(PAUSE_OBJECT)
        .execute(&mut *holder)
        .await
        .unwrap();
    drop(holder);
    let (status, body) = query.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    decode(&body).unwrap()
}

#[tokio::test]
async fn a_pinned_query_that_nobody_fences_answers_normally() {
    let w = world().await;
    let response = query_with_the_pause(&w, false, Ask::Pinned).await;
    assert_eq!(response.items.len(), 2);
    assert!(response.complete, "{:?}", response.gaps);
    assert!(response.snapshot.is_some());
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_snapshot_fenced_while_the_query_runs_returns_no_content() {
    let w = world().await;
    let response = query_with_the_pause(&w, true, Ask::Pinned).await;
    assert!(response.items.is_empty(), "no item, locator or excerpt");
    assert!(response.snapshot.is_none() && response.revision.is_none());
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["snapshot_fenced"]);
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn an_unpinned_query_keeps_its_own_hits_when_the_generation_is_fenced_and_drops_the_neighbors()
 {
    let w = world().await;
    // Without the fence: the hit and its neighbor.
    let response = query_with_the_pause(&w, false, Ask::Unpinned).await;
    assert_eq!(response.items.len(), 2, "{:?}", response.gaps);
    // Fenced meanwhile: the caller named no snapshot, so what the query found itself stays; only
    // what came through the fenced generation goes, and the gap says so.
    let response = query_with_the_pause(&w, true, Ask::Unpinned).await;
    let ids: Vec<&str> = response
        .items
        .iter()
        .map(|i| i.evidence.object.native_id.as_str())
        .collect();
    assert_eq!(ids, ["42"]);
    assert!(response.snapshot.is_none());
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["relations_unavailable"]);
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_text_query_reports_nothing_about_a_fenced_generation_because_it_reads_no_neighbors() {
    let w = world().await;
    let response = query_with_the_pause(&w, true, Ask::Text).await;
    assert_eq!(response.items.len(), 2);
    assert!(response.complete, "{:?}", response.gaps);
    assert!(gaps(&response).is_empty());
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn dropping_the_neighbors_of_a_fenced_generation_also_drops_the_cut_they_caused() {
    // 51 neighbors of 42: one more than the cap, so an unfenced answer says relations_truncated.
    let w = world_with(50).await;
    let response = query_with_the_pause(&w, false, Ask::Unpinned).await;
    assert_eq!(gaps(&response), ["relations_truncated"]);
    let response = query_with_the_pause(&w, true, Ask::Unpinned).await;
    assert_eq!(response.items.len(), 1);
    assert_eq!(gaps(&response), ["relations_unavailable"]);
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_neighbor_that_fails_the_second_check_leaves_no_gap_once_the_neighbors_are_dropped() {
    let w = world().await;
    // While the query is stopped, the check of the evidence of issue 43 (the neighbor) turns stale
    // and the generation is fenced. Nothing the query found itself was lost.
    let stale = "UPDATE acl_state SET acl_checked_at = now() - interval '2 hours' \
                 WHERE evidence_id IN (SELECT evidence_id FROM evidence WHERE native_id = '43')";
    let response = query_with_the_pause_and(&w, true, Ask::Unpinned, Some(stale)).await;
    assert_eq!(response.items.len(), 1);
    assert_eq!(gaps(&response), ["relations_unavailable"]);
    w.hooked.close().await;
    w.db.finish().await;
}
