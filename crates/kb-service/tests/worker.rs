#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The outbox worker against a real database. The data is synthetic.

mod common;
use common::TestDb;
use common::http::{app, ingest_item, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::evidence::write_evidence;
use kb_service::db::outbox::MAX_ATTEMPTS;
use kb_service::worker::{Outcome, run, run_once};
use serde_json::json;

struct World {
    db: TestDb,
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
    World { db, binding }
}

async fn ingest(w: &World, native_id: &str, content: &str) -> String {
    let item = serde_json::from_value(ingest_item(native_id, content)).unwrap();
    write_evidence(
        &TenantScope::for_tests("tenant-a"),
        &w.db.api,
        w.binding,
        &item,
    )
    .await
    .unwrap()
    .evidence_id
}

async fn count(w: &World, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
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

/// Makes every pending row due now, so the next run does not wait for the retry delay.
async fn due_now(w: &World) {
    sqlx::query("UPDATE outbox SET available_at = now() - interval '1 second'")
        .execute(&w.db.owner)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_queue_is_idle() {
    let w = world().await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    w.db.finish().await;
}

#[tokio::test]
async fn a_pending_index_job_is_done_and_the_evidence_is_searchable() {
    let w = world().await;
    ingest(&w, "42", "orderId is a string in the export").await;
    assert_eq!(count(&w, "evidence_search").await, 0);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(job(&w).await, ("done".to_owned(), 0, None));
    assert_eq!(count(&w, "evidence_search").await, 1);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    w.db.finish().await;
}

#[tokio::test]
async fn a_text_query_finds_the_evidence_only_after_the_worker_ran() {
    let w = world().await;
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let token =
        w.db.reader("tenant-a", repository, &["review"], &["self"])
            .await;
    ingest(&w, "42", "orderId is a string in the export").await;
    let router = app(&w.db, 5000);
    let request = query_request("repo-17", &json!({"text": "orderId"}));
    let ask = || async {
        let (_, body) = post_json(&router, "/v1/query", Some(&token), &request).await;
        decode::<QueryResponse>(&body).unwrap().items.len()
    };
    assert_eq!(ask().await, 0);
    run_once(&w.db.worker).await.unwrap();
    assert_eq!(ask().await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_forced_index_failure_counts_an_attempt_and_the_job_stays_pending() {
    let w = world().await;
    ingest(&w, "42", "text").await;
    // Any write to the index now fails inside the job's transaction. Without a savepoint the
    // transaction would be aborted and the failure could not be recorded.
    sqlx::query("ALTER TABLE evidence_search ADD CONSTRAINT no_index CHECK (false)")
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Retry);
    assert_eq!(
        job(&w).await,
        ("pending".to_owned(), 1, Some("db_23514".to_owned()))
    );
    assert_eq!(count(&w, "evidence_search").await, 0);
    // The delay has not passed yet, so the job is not claimed again.
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    // Once the cause is gone, the retry succeeds.
    sqlx::query("ALTER TABLE evidence_search DROP CONSTRAINT no_index")
        .execute(&w.db.owner)
        .await
        .unwrap();
    due_now(&w).await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(job(&w).await.0, "done");
    w.db.finish().await;
}

#[tokio::test]
async fn an_unknown_kind_fails_for_good_after_the_maximum_attempts() {
    let w = world().await;
    let id = ingest(&w, "42", "text").await;
    sqlx::query("UPDATE outbox SET kind = 'relations' WHERE evidence_id = $1")
        .bind(&id)
        .execute(&w.db.owner)
        .await
        .unwrap();
    for attempt in 1..=MAX_ATTEMPTS {
        due_now(&w).await;
        let outcome = run_once(&w.db.worker).await.unwrap();
        let expected = if attempt == MAX_ATTEMPTS {
            Outcome::Failed
        } else {
            Outcome::Retry
        };
        assert_eq!(outcome, expected, "attempt {attempt}");
    }
    assert_eq!(
        job(&w).await,
        (
            "failed".to_owned(),
            MAX_ATTEMPTS,
            Some("unknown_kind".to_owned())
        )
    );
    due_now(&w).await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    assert_eq!(count(&w, "evidence_search").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn two_workers_at_once_process_each_job_exactly_once() {
    let w = world().await;
    for i in 0..20 {
        ingest(&w, &format!("issue-{i}"), "text").await;
    }
    let drain = |pool: sqlx::PgPool| {
        tokio::spawn(async move {
            let mut done = 0;
            loop {
                match run_once(&pool).await.unwrap() {
                    Outcome::Idle => return done,
                    Outcome::Done => done += 1,
                    other => panic!("unexpected {other:?}"),
                }
            }
        })
    };
    let (a, b) = tokio::join!(drain(w.db.worker.clone()), drain(w.db.worker.clone()));
    assert_eq!(a.unwrap() + b.unwrap(), 20);
    assert_eq!(count(&w, "evidence_search").await, 20);
    let not_done: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox WHERE state <> 'done' OR attempts <> 0")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(not_done, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn the_loop_drains_the_queue_and_stops_when_told() {
    let w = world().await;
    ingest(&w, "1", "text").await;
    ingest(&w, "2", "text").await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let pool = w.db.worker.clone();
    let handle = tokio::spawn(async move {
        run(&pool, async {
            let _ = stopped.await;
        })
        .await;
    });
    for _ in 0..100 {
        if count(&w, "evidence_search").await == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(count(&w, "evidence_search").await, 2);
    stop.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("the loop stops")
        .unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn a_body_too_long_to_index_fails_at_once_with_a_fixed_code() {
    let w = world().await;
    let id = ingest(&w, "42", "small").await;
    // Bypass the ingest limit: the owner writes a body that PostgreSQL can not turn into a tsvector.
    sqlx::query(
        "UPDATE evidence SET body = (SELECT string_agg(md5(i::text), ' ') FROM generate_series(1, 40000) i) \
         WHERE evidence_id = $1",
    )
    .bind(&id)
    .execute(&w.db.owner)
    .await
    .unwrap();
    // No retries: the same body fails the same way every time.
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Failed);
    assert_eq!(
        job(&w).await,
        ("failed".to_owned(), 1, Some("body_too_large".to_owned()))
    );
    assert_eq!(count(&w, "evidence_search").await, 0);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    w.db.finish().await;
}

// ---- revocation ----

async fn revoke(w: &World, request: serde_json::Value) {
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    kb_service::db::revoke::revoke(
        &TenantScope::for_tests("tenant-a"),
        &w.db.api,
        repository,
        &kb_contract::schema_tag::decode(&request).unwrap(),
    )
    .await
    .unwrap();
}

async fn revoke_binding(w: &World) {
    revoke(
        w,
        json!({
            "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-east",
            "reason": "owner request (synthetic)", "effective_at": common::http::ago(1)
        }),
    )
    .await;
}

async fn job_of_kind(w: &World, kind: &str) -> (String, i32, Option<String>) {
    sqlx::query_as("SELECT state, attempts, last_error_code FROM outbox WHERE kind = $1")
        .bind(kind)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn body_of(w: &World, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT body FROM evidence WHERE evidence_id = $1")
        .bind(id)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_purge_job_clears_the_body_the_index_entry_and_the_relations_of_revoked_evidence() {
    let w = world().await;
    let id = ingest(&w, "42", "secret orderId").await;
    let kept = ingest(&w, "43", "kept orderId").await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
         path, line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 0, 'symbol', 'a', 'symbol', 'b', 'calls', 'x.rs', 1, 1, 'r', 'resolved', 1, evidence_id \
         FROM evidence",
    )
    .execute(&w.db.owner)
    .await
    .unwrap();
    // Only 42 is revoked.
    revoke(
        &w,
        json!({
            "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
            "object": {"type": "issue", "native_id": "42", "revision": "3"},
            "reason": "owner request (synthetic)", "effective_at": common::http::ago(1)
        }),
    )
    .await;
    assert_eq!(body_of(&w, &id).await.as_deref(), Some("secret orderId"));

    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);

    assert_eq!(job_of_kind(&w, "purge").await, ("done".to_owned(), 0, None));
    assert_eq!(body_of(&w, &id).await, None);
    assert_eq!(body_of(&w, &kept).await.as_deref(), Some("kept orderId"));
    let remaining: Vec<(String,)> =
        sqlx::query_as("SELECT evidence_id FROM evidence_search ORDER BY 1")
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(remaining, [(kept.clone(),)]);
    let relations: Vec<(String,)> = sqlx::query_as("SELECT evidence_id FROM relations")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(relations, [(kept,)]);
    assert_eq!(count(&w, "evidence").await, 2);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Idle);
    w.db.finish().await;
}

#[tokio::test]
async fn an_index_job_that_was_pending_at_the_revocation_writes_no_entry_and_still_completes() {
    let w = world().await;
    let id = ingest(&w, "42", "secret orderId").await;
    revoke_binding(&w).await;
    // Two jobs are due: the index job of ingest, then the purge job of the revocation.
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(job_of_kind(&w, "index").await, ("done".to_owned(), 0, None));
    assert_eq!(count(&w, "evidence_search").await, 0);
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    assert_eq!(job_of_kind(&w, "purge").await, ("done".to_owned(), 0, None));
    assert_eq!(body_of(&w, &id).await, None);
    assert_eq!(count(&w, "evidence_search").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_purge_job_for_evidence_that_is_not_revoked_changes_nothing_and_is_recorded_as_a_failure()
{
    let w = world().await;
    let id = ingest(&w, "42", "live orderId").await;
    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Done);
    sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) SELECT repository_id, 'purge', evidence_id FROM evidence")
        .execute(&w.db.owner)
        .await
        .unwrap();

    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Retry);

    assert_eq!(
        job_of_kind(&w, "purge").await,
        ("pending".to_owned(), 1, Some("not_revoked".to_owned()))
    );
    assert_eq!(body_of(&w, &id).await.as_deref(), Some("live orderId"));
    assert_eq!(count(&w, "evidence_search").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_purge_the_database_refuses_is_recorded_by_sqlstate_and_left_pending() {
    let w = world().await;
    let id = ingest(&w, "42", "secret").await;
    revoke_binding(&w).await;
    sqlx::query("DELETE FROM outbox WHERE kind = 'index'")
        .execute(&w.db.owner)
        .await
        .unwrap();
    sqlx::query("REVOKE EXECUTE ON FUNCTION purge_evidence(text) FROM kb_worker")
        .execute(&w.db.owner)
        .await
        .unwrap();

    assert_eq!(run_once(&w.db.worker).await.unwrap(), Outcome::Retry);

    assert_eq!(
        job_of_kind(&w, "purge").await,
        ("pending".to_owned(), 1, Some("db_42501".to_owned()))
    );
    // The body is still there: the failure is visible and the job will be retried.
    assert_eq!(body_of(&w, &id).await.as_deref(), Some("secret"));
    w.db.finish().await;
}
