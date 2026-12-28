#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;
use common::TestDb;
use kb_contract::IngestItem;
use kb_service::TenantScope;
use kb_service::db::evidence::write_evidence;
use kb_service::db::outbox::{
    ErrorCode, FailureOutcome, MAX_ATTEMPTS, claim_next, mark_done, record_failure, tenant_of,
};
use serde_json::json;

fn item(native_id: &str) -> IngestItem {
    serde_json::from_value(json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id, "revision": "1"},
        "locator": "https://tracker.example.invalid/issues/1",
        "content_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "retrieved_at": "2026-01-04T08:00:00Z",
        "event_time": "2026-01-03T00:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": "internal",
        "acl_version": "acl-1",
        "acl_checked_at": "2026-01-04T08:00:00Z",
        "retention": {"policy": "standard"},
        "content": "text"
    }))
    .unwrap()
}

/// A migrated database with `n` evidence rows, each with one pending outbox row.
async fn queue(n: usize) -> (TestDb, Vec<String>) {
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
    let mut ids = Vec::new();
    for i in 0..n {
        let written = write_evidence(&scope, &db.api, binding, &item(&format!("issue-{i}")))
            .await
            .unwrap();
        ids.push(written.evidence_id);
    }
    (db, ids)
}

fn code(text: &str) -> ErrorCode {
    ErrorCode::parse(text).unwrap()
}

#[tokio::test]
async fn claim_next_returns_a_pending_row_and_nothing_when_the_queue_is_empty() {
    let (db, ids) = queue(1).await;
    let mut tx = db.worker.begin().await.unwrap();
    let job = claim_next(&mut tx).await.unwrap().unwrap();
    assert_eq!(job.evidence_id.as_deref(), Some(ids[0].as_str()));
    assert_eq!(job.kind, "index");
    assert_eq!(job.attempts, 0);
    assert!(mark_done(&mut tx, job.outbox_id).await.unwrap());
    tx.commit().await.unwrap();

    let mut tx = db.worker.begin().await.unwrap();
    assert!(claim_next(&mut tx).await.unwrap().is_none());
    let state: String = sqlx::query_scalar("SELECT state FROM outbox")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    assert_eq!(state, "done");
    tx.rollback().await.unwrap();
    db.finish().await;
}

#[tokio::test]
async fn a_second_transaction_does_not_get_a_row_the_first_holds() {
    let (db, ids) = queue(2).await;
    let mut first = db.worker.begin().await.unwrap();
    let mut second = db.worker.begin().await.unwrap();
    let a = claim_next(&mut first).await.unwrap().unwrap();
    let b = claim_next(&mut second).await.unwrap().unwrap();
    assert_ne!(a.outbox_id, b.outbox_id);
    let mut seen = [a.evidence_id.unwrap(), b.evidence_id.unwrap()];
    seen.sort();
    let mut want = [ids[0].clone(), ids[1].clone()];
    want.sort();
    assert_eq!(seen, want);
    // Both rows are held now.
    let mut third = db.worker.begin().await.unwrap();
    assert!(claim_next(&mut third).await.unwrap().is_none());
    for tx in [first, second, third] {
        tx.rollback().await.unwrap();
    }
    db.finish().await;
}

#[tokio::test]
async fn a_row_comes_back_when_the_transaction_ends_without_a_commit() {
    let (db, _) = queue(1).await;
    {
        let mut tx = db.worker.begin().await.unwrap();
        assert!(claim_next(&mut tx).await.unwrap().is_some());
        // A crash or a dropped transaction: no commit.
    }
    let mut tx = db.worker.begin().await.unwrap();
    assert!(claim_next(&mut tx).await.unwrap().is_some());
    tx.rollback().await.unwrap();
    db.finish().await;
}

#[tokio::test]
async fn a_failure_counts_an_attempt_and_delays_the_next_try() {
    let (db, _) = queue(1).await;
    let mut tx = db.worker.begin().await.unwrap();
    let job = claim_next(&mut tx).await.unwrap().unwrap();
    let outcome = record_failure(&mut tx, job.outbox_id, &code("source_timeout"))
        .await
        .unwrap();
    assert_eq!(outcome, Some(FailureOutcome::Retry));
    tx.commit().await.unwrap();

    let (attempts, state, error, delayed): (i32, String, Option<String>, bool) = sqlx::query_as(
        "SELECT attempts, state, last_error_code, available_at > now() + interval '1 second' FROM outbox",
    )
    .fetch_one(&db.owner)
    .await
    .unwrap();
    assert_eq!(
        (attempts, state.as_str(), error.as_deref(), delayed),
        (1, "pending", Some("source_timeout"), true)
    );

    let mut tx = db.worker.begin().await.unwrap();
    assert!(claim_next(&mut tx).await.unwrap().is_none(), "not due yet");
    tx.rollback().await.unwrap();
    db.finish().await;
}

#[tokio::test]
async fn the_delay_grows_with_each_failure() {
    let (db, _) = queue(1).await;
    let mut delays = Vec::new();
    for _ in 0..3 {
        sqlx::query("UPDATE outbox SET available_at = now()")
            .execute(&db.owner)
            .await
            .unwrap();
        let mut tx = db.worker.begin().await.unwrap();
        let job = claim_next(&mut tx).await.unwrap().unwrap();
        record_failure(&mut tx, job.outbox_id, &code("e"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let seconds: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM available_at - now())::float8 FROM outbox",
        )
        .fetch_one(&db.owner)
        .await
        .unwrap();
        delays.push(seconds);
    }
    assert!(delays[0] < delays[1] && delays[1] < delays[2], "{delays:?}");
    db.finish().await;
}

#[tokio::test]
async fn the_last_allowed_attempt_marks_the_row_failed_for_good() {
    let (db, _) = queue(1).await;
    let mut last = None;
    for _ in 0..MAX_ATTEMPTS {
        sqlx::query("UPDATE outbox SET available_at = now()")
            .execute(&db.owner)
            .await
            .unwrap();
        let mut tx = db.worker.begin().await.unwrap();
        let job = claim_next(&mut tx).await.unwrap().unwrap();
        last = record_failure(&mut tx, job.outbox_id, &code("parse_error"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(last, Some(FailureOutcome::Failed));
    let (state, attempts): (String, i32) = sqlx::query_as("SELECT state, attempts FROM outbox")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    assert_eq!((state.as_str(), attempts), ("failed", MAX_ATTEMPTS));

    sqlx::query("UPDATE outbox SET available_at = now()")
        .execute(&db.owner)
        .await
        .unwrap();
    let mut tx = db.worker.begin().await.unwrap();
    assert!(claim_next(&mut tx).await.unwrap().is_none());
    // A row that is not pending cannot be failed again.
    assert_eq!(record_failure(&mut tx, 1, &code("e")).await.unwrap(), None);
    tx.rollback().await.unwrap();
    db.finish().await;
}

#[tokio::test]
async fn the_database_refuses_an_error_code_that_is_free_text() {
    let (db, _) = queue(1).await;
    let result = sqlx::query("UPDATE outbox SET last_error_code = 'Failed: token abc in body'")
        .execute(&db.owner)
        .await;
    assert!(result.is_err());
    db.finish().await;
}

#[tokio::test]
async fn tenant_of_names_the_tenant_of_a_repository_and_nothing_for_an_unknown_one() {
    let (db, _) = queue(1).await;
    let mut conn = db.worker.acquire().await.unwrap();
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    let scope = tenant_of(&mut conn, repository).await.unwrap().unwrap();
    assert_eq!(scope, TenantScope::for_tests("tenant-a"));
    assert!(
        tenant_of(&mut conn, repository + 1000)
            .await
            .unwrap()
            .is_none()
    );
    drop(conn);
    db.finish().await;
}
