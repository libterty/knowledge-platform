#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The `build_snapshot` job of the outbox worker. The data is synthetic.

mod common;
use common::TestDb;
use kb_contract::RevokeRequest;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::revoke::revoke;
use kb_service::db::snapshots::create_building;
use kb_service::worker::{Outcome, run_once};
use serde_json::json;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    binding: i64,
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
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        repository,
        binding,
    }
}

/// Evidence `native_id` with one claim `native_id -> target`, stored as set 1.
async fn claim(w: &World, native_id: &str, target: &str) -> String {
    let id = w.db.put_evidence(w.binding, native_id, "x").await;
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(&id)
    .bind(w.repository)
    .execute(&w.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', $2, 'symbol', $3, 'mentions', 'resolved', 1, $4, 1)",
    )
    .bind(w.repository)
    .bind(native_id)
    .bind(target)
    .bind(&id)
    .execute(&w.db.api)
    .await
    .unwrap();
    id
}

async fn request_snapshot(w: &World) -> i64 {
    let mut tx = w.db.api.begin().await.unwrap();
    let generation = create_building(&w.scope, &mut tx, w.repository, SHA, true, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    generation
}

async fn state(w: &World, generation: i64) -> (String, bool) {
    sqlx::query_as("SELECT state, published_at IS NOT NULL FROM snapshots WHERE generation = $1")
        .bind(generation)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn relation_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relations")
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn job(w: &World) -> (String, i32, Option<String>) {
    sqlx::query_as("SELECT state, attempts, last_error_code FROM outbox")
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_build_job_makes_the_relations_and_publishes_the_snapshot() {
    let w = world().await;
    claim(&w, "a", "t1").await;
    claim(&w, "b", "t2").await;
    let g = request_snapshot(&w).await;
    assert_eq!(state(&w, g).await, ("building".to_owned(), false));
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(state(&w, g).await, ("ready".to_owned(), true));
    assert_eq!(relation_count(&w).await, 2);
    assert_eq!(job(&w).await, ("done".to_owned(), 0, None));
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    w.db.finish().await;
}

#[tokio::test]
async fn a_build_job_of_a_snapshot_that_is_no_longer_building_is_done_and_changes_nothing() {
    let w = world().await;
    claim(&w, "a", "t1").await;
    let g = request_snapshot(&w).await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    // The same job comes back, as after a crash that lost the commit of `done`.
    sqlx::query("UPDATE outbox SET state = 'pending'")
        .execute(&w.db.owner)
        .await
        .unwrap();
    claim(&w, "late", "t9").await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(state(&w, g).await, ("ready".to_owned(), true));
    assert_eq!(relation_count(&w).await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_revoked_after_the_build_loses_its_relations_to_the_purge_job() {
    let w = world().await;
    claim(&w, "a", "t1").await;
    claim(&w, "b", "t2").await;
    request_snapshot(&w).await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    let request: RevokeRequest = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "a", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(10)
    }))
    .unwrap();
    revoke(&w.scope, &w.db.api, w.repository, &request)
        .await
        .unwrap();
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    let left: Vec<String> = sqlx::query_scalar("SELECT from_id FROM relations")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(left, ["b"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_build_job_that_fails_is_retried_and_leaves_no_relation() {
    let w = world().await;
    claim(&w, "a", "t1").await;
    let g = request_snapshot(&w).await;
    // Make the publish step fail: the snapshot row can not become ready.
    sqlx::query("ALTER TABLE snapshots ADD CONSTRAINT never_ready CHECK (state <> 'ready')")
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Retry);
    assert_eq!(
        job(&w).await,
        ("pending".to_owned(), 1, Some("db_23514".to_owned()))
    );
    assert_eq!(
        relation_count(&w).await,
        0,
        "the relations of the failed attempt are rolled back"
    );
    assert_eq!(state(&w, g).await, ("building".to_owned(), false));
    sqlx::query("ALTER TABLE snapshots DROP CONSTRAINT never_ready")
        .execute(&w.db.owner)
        .await
        .unwrap();
    sqlx::query("UPDATE outbox SET available_at = now() - interval '1 second'")
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(state(&w, g).await, ("ready".to_owned(), true));
    assert_eq!(relation_count(&w).await, 1);
    w.db.finish().await;
}
