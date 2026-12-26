#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A revocation that commits between the two permission reads of a query. The data is synthetic.
//!
//! To make that moment happen on purpose, the test pauses the query between its reads. The query
//! asks the database for the time once before the first read and once between the reads, with
//! `floor(extract(epoch FROM clock_timestamp()))`. The test runs the query on a connection whose
//! search_path puts a `floor(numeric)` of its own ahead of the built-in one; the second call waits
//! for an advisory lock the test holds. The query code is the production code. If `database_now`
//! stops calling `floor` twice, this test fails instead of passing by luck.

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

const PAUSE_KEY: i64 = 4242;

struct World {
    db: TestDb,
    repository: i64,
    reader: String,
    hooked: sqlx::PgPool,
}

async fn world() -> World {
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
    for ddl in [
        "CREATE TABLE hook (calls int NOT NULL)".to_owned(),
        "INSERT INTO hook VALUES (0)".to_owned(),
        "GRANT SELECT, UPDATE ON hook TO kb_api".to_owned(),
        format!(
            "CREATE FUNCTION floor(numeric) RETURNS numeric LANGUAGE plpgsql AS $$ \
             DECLARE n int; \
             BEGIN \
                 UPDATE hook SET calls = calls + 1 RETURNING calls INTO n; \
                 IF n = 2 THEN PERFORM pg_advisory_xact_lock_shared({PAUSE_KEY}); END IF; \
                 RETURN pg_catalog.floor($1); \
             END $$"
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&db.owner)
            .await
            .unwrap();
    }
    // Our `floor` comes first; the built-in schema is still there, after it.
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
    }
}

async fn ask(w: &World) -> (StatusCode, QueryResponse) {
    let router = app_with_pool(w.hooked.clone(), 20_000);
    let request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    let (status, body) = post_json(&router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (status, decode(&body).unwrap())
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

#[tokio::test]
async fn without_a_revocation_in_between_the_query_answers_normally() {
    let w = world().await;
    let (_, response) = ask(&w).await;
    assert_eq!(response.items.len(), 2);
    assert!(response.complete);
    let calls: i32 = sqlx::query_scalar("SELECT calls FROM hook")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert!(
        calls >= 2,
        "the query no longer asks for the time twice: {calls}"
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_revocation_between_the_two_reads_drops_every_item_and_says_so() {
    let w = world().await;
    // The test holds the lock the second call waits for.
    let mut holder = w.db.owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(PAUSE_KEY)
        .execute(&mut *holder)
        .await
        .unwrap();
    let query = {
        let (hooked, reader) = (w.hooked.clone(), w.reader.clone());
        tokio::spawn(async move {
            let router = app_with_pool(hooked, 20_000);
            let request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
            post_json(&router, "/v1/query", Some(&reader), &request).await
        })
    };
    // Wait until the query is stopped between its reads.
    let mut waiting = 0_i64;
    for _ in 0..200 {
        waiting = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND classid = 0 AND objid = $1",
        )
        .bind(i32::try_from(PAUSE_KEY).unwrap())
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(waiting, 1, "the query never reached the pause");

    revoke_43(&w).await;
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(PAUSE_KEY)
        .execute(&mut *holder)
        .await
        .unwrap();
    drop(holder);

    let (status, body) = query.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    // 42 was not revoked, and is dropped too: the answer was read under a policy that is gone.
    assert!(response.items.is_empty(), "{body}");
    assert!(!response.complete);
    let gaps: Vec<&str> = response
        .gaps
        .iter()
        .map(kb_contract::NonEmpty::as_str)
        .collect();
    assert_eq!(gaps, ["policy_changed"]);
    // Asking again, now that the policy is stable, gives the evidence that is still allowed.
    sqlx::query("UPDATE hook SET calls = 100")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let (_, again) = ask(&w).await;
    assert_eq!(again.items.len(), 1);
    assert!(again.complete);
    w.hooked.close().await;
    w.db.finish().await;
}
