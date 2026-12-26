#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A revocation that commits while a query is running. The data is synthetic.
//!
//! To make that moment happen on purpose, the test pauses the query at one of two points, by
//! running it on a connection whose search_path puts a function of the test's own ahead of the
//! built-in one in `pg_catalog`. The function waits for an advisory lock the test holds; the key is
//! derived from the test's schema, so no other test or process can be the one waiting.
//!
//! - Between the reads: the query asks the database for the time once before its first read and
//!   once between the reads, with `floor(extract(epoch FROM clock_timestamp()))`. The second call
//!   of the test's `floor(numeric)` waits.
//! - At the excerpt read: that statement is `SELECT left(body, n) ...`. The test's
//!   `left(text, integer)` waits.
//!
//! The query code is the production code. If it stops calling those functions the way it does now,
//! the test fails instead of passing by luck.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app_with_pool, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::revoke::revoke;
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;

/// The second part of the two-part advisory lock key; the first part is derived from the schema.
const PAUSE_OBJECT: i32 = 7;

#[derive(Clone, Copy)]
enum Pause {
    BetweenReads,
    AtExcerpt,
}

struct World {
    db: TestDb,
    repository: i64,
    reader: String,
    hooked: sqlx::PgPool,
    /// The first part of the key: positive, so `pg_locks.classid` shows it as it is.
    key: i32,
}

async fn world(pause: Pause) -> World {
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
    db.put_evidence(east, "42", "content of 42").await;
    db.put_evidence(east, "43", "content of 43").await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let key: i32 = sqlx::query_scalar("SELECT hashtext($1) & 2147483647")
        .bind(&db.schema)
        .fetch_one(&db.owner)
        .await
        .unwrap();
    let wait = format!("PERFORM pg_advisory_xact_lock_shared({key}, {PAUSE_OBJECT});");
    let hook = match pause {
        Pause::BetweenReads => format!(
            "CREATE FUNCTION floor(numeric) RETURNS numeric LANGUAGE plpgsql AS $$ \
             DECLARE n int; \
             BEGIN \
                 UPDATE hook SET calls = calls + 1 RETURNING calls INTO n; \
                 IF n = 2 THEN {wait} END IF; \
                 RETURN pg_catalog.floor($1); \
             END $$"
        ),
        Pause::AtExcerpt => format!(
            "CREATE FUNCTION left(text, integer) RETURNS text LANGUAGE plpgsql AS $$ \
             BEGIN UPDATE hook SET calls = calls + 1; {wait} RETURN pg_catalog.left($1, $2); END $$"
        ),
    };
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
    // Our function comes first; the built-in schema is still there, after it.
    let options = PgConnectOptions::from_str(&std::env::var("KB_API_DATABASE_URL").unwrap())
        .unwrap()
        .options([("search_path", format!("{}, pg_catalog", db.schema))]);
    let hooked = PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(options);
    World {
        db,
        repository,
        reader,
        hooked,
        key,
    }
}

fn request() -> serde_json::Value {
    query_request("repo-17", &json!({"recipients": [{"type": "person"}]}))
}

async fn ask(w: &World) -> QueryResponse {
    let router = app_with_pool(w.hooked.clone(), 20_000);
    let (status, body) = post_json(&router, "/v1/query", Some(&w.reader), &request()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    decode(&body).unwrap()
}

async fn revoke_43(w: &World) {
    let request = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "43", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": ago(1)
    }))
    .unwrap();
    revoke(
        &TenantScope::for_tests("tenant-a"),
        &w.db.api,
        w.repository,
        &request,
    )
    .await
    .unwrap();
}

/// Runs a query that stops at the pause, commits a revocation while it is stopped, lets it go on,
/// and returns its answer.
async fn query_with_a_revocation_at_the_pause(w: &World) -> QueryResponse {
    let mut holder = w.db.owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1, $2)")
        .bind(w.key)
        .bind(PAUSE_OBJECT)
        .execute(&mut *holder)
        .await
        .unwrap();
    let query = {
        let (hooked, reader) = (w.hooked.clone(), w.reader.clone());
        tokio::spawn(async move {
            let router = app_with_pool(hooked, 20_000);
            post_json(&router, "/v1/query", Some(&reader), &request()).await
        })
    };
    // The key belongs to this test's schema, so the one waiter is the query.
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

    revoke_43(w).await;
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

fn gaps(response: &QueryResponse) -> Vec<&str> {
    response
        .gaps
        .iter()
        .map(kb_contract::NonEmpty::as_str)
        .collect()
}

#[tokio::test]
async fn without_a_revocation_in_between_the_query_answers_normally() {
    for pause in [Pause::BetweenReads, Pause::AtExcerpt] {
        let w = world(pause).await;
        // Nobody holds the lock, so the pause does not wait.
        let response = ask(&w).await;
        assert_eq!(response.items.len(), 2);
        assert!(response.complete);
        let calls: i32 = sqlx::query_scalar("SELECT calls FROM hook")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
        assert!(calls >= 1, "the query no longer reaches the pause: {calls}");
        w.hooked.close().await;
        w.db.finish().await;
    }
}

#[tokio::test]
async fn a_revocation_between_the_two_reads_drops_every_item_and_says_so() {
    let w = world(Pause::BetweenReads).await;
    let response = query_with_a_revocation_at_the_pause(&w).await;
    // 42 was not revoked, and is dropped too: the answer was read under a policy that is gone.
    assert!(response.items.is_empty());
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["policy_changed"]);
    // Asking again, now that the policy is stable, gives the evidence that is still allowed.
    sqlx::query("UPDATE hook SET calls = 100")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let again = ask(&w).await;
    assert_eq!(again.items.len(), 1);
    assert!(again.complete);
    w.hooked.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_revocation_at_the_excerpt_read_drops_every_item_and_says_so() {
    let w = world(Pause::AtExcerpt).await;
    let response = query_with_a_revocation_at_the_pause(&w).await;
    // Without the last epoch read the revoked item would go out with no excerpt, and `complete`.
    assert!(response.items.is_empty());
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["policy_changed"]);
    w.hooked.close().await;
    w.db.finish().await;
}
