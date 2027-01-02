#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `POST /v1/rebuild` through the real router and a real database. The data is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{app, ingest_item, post, post_json};
use kb_contract::schema_tag::decode;
use kb_contract::{ErrorCode, ErrorResponse, RebuildResponse, SnapshotState};
use kb_service::TenantScope;
use kb_service::db::evidence::write_batch;
use kb_service::db::sync::Checkpoint;
use serde_json::{Value, json};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct World {
    db: TestDb,
    binding: i64,
    operator: String,
    router: Router,
}

async fn world() -> World {
    let db = TestDb::migrated_with_own_repository_ids().await;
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
    let operator = db.operator("tenant-a", repository).await;
    let router = app(&db, 5000);
    World {
        db,
        binding,
        operator,
        router,
    }
}

fn request(repository: &str, extra: &Value) -> Value {
    let mut request = json!({
        "schema": "rebuild-request/v1",
        "repo": {"org": "example-org", "provider_instance": "scm.example.invalid", "repository": repository},
        "revision": SHA,
        "reason": "connector config changed (synthetic)"
    });
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    request
}

async fn snapshots(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM snapshots")
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

fn error_code(body: &Value) -> ErrorCode {
    decode::<ErrorResponse>(body).unwrap().error.code
}

#[tokio::test]
async fn an_operator_gets_a_building_generation_and_a_queued_build() {
    let w = world().await;
    let (status, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: RebuildResponse = decode(&body).unwrap();
    assert_eq!(response.generation, 1);
    assert_eq!(response.state, SnapshotState::Building);

    let (state, sha, binding): (String, String, Option<String>) =
        sqlx::query_as("SELECT state, git_sha, requested_binding FROM snapshots")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), sha.as_str(), binding),
        ("building", SHA, None)
    );
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox WHERE kind = 'build_snapshot' AND generation = 1 AND state = 'pending'",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(jobs, 1);

    // A second request is the next generation.
    let (_, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(decode::<RebuildResponse>(&body).unwrap().generation, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn the_binding_is_recorded_and_does_not_narrow_anything() {
    let w = world().await;
    let (status, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({"binding": "tracker-east"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let binding: Option<String> = sqlx::query_scalar("SELECT requested_binding FROM snapshots")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(binding.as_deref(), Some("tracker-east"));
    w.db.finish().await;
}

#[tokio::test]
async fn a_rebuild_is_of_the_default_branch_only_when_it_says_so() {
    let w = world().await;
    for extra in [
        json!({}),
        json!({"default": false}),
        json!({"default": true}),
    ] {
        let (status, body) = post_json(
            &w.router,
            "/v1/rebuild",
            Some(&w.operator),
            &request("repo-17", &extra),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let flags: Vec<bool> =
        sqlx::query_scalar("SELECT is_default FROM snapshots ORDER BY generation")
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(flags, [false, false, true]);

    let (status, _) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({"default": "yes"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(snapshots(&w).await, 3);
    w.db.finish().await;
}

#[tokio::test]
async fn only_an_operator_may_rebuild() {
    let w = world().await;
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let binding: i64 = sqlx::query_scalar("SELECT binding_id FROM source_bindings")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let tokens = [
        w.db.reader("tenant-a", repository, &["review"], &["self"])
            .await,
        w.db.connector("tenant-a", binding).await,
        w.db.policy("tenant-a", repository).await,
    ];
    for token in &tokens {
        let (status, body) = post_json(
            &w.router,
            "/v1/rebuild",
            Some(token),
            &request("repo-17", &json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(error_code(&body), ErrorCode::Forbidden);
    }
    // No token, a wrong token.
    let (status, _) = post_json(
        &w.router,
        "/v1/rebuild",
        None,
        &request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_json(
        &w.router,
        "/v1/rebuild",
        Some("nope"),
        &request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(snapshots(&w).await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn another_tenant_and_an_unbound_repository_are_the_same_not_found() {
    let w = world().await;
    // Same names in another tenant, and another repository of the operator's own tenant.
    let other =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
            .await;
    w.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
        .await;
    let _ = other;
    let mut bodies = Vec::new();
    for name in ["repo-99", "repo-18", "repo-404"] {
        let (status, bytes) = post(
            &w.router,
            "/v1/rebuild",
            Some(&w.operator),
            serde_json::to_vec(&request(name, &json!({}))).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}");
        bodies.push(bytes);
    }
    assert!(bodies.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(snapshots(&w).await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_request_without_a_revision_or_with_a_bad_one_is_refused() {
    let w = world().await;
    let mut no_revision = request("repo-17", &json!({}));
    no_revision.as_object_mut().unwrap().remove("revision");
    let bad = [
        no_revision,
        request("repo-17", &json!({"revision": "main"})),
        request("repo-17", &json!({"revision": SHA.to_uppercase()})),
        request("repo-17", &json!({"binding": "bad\u{0}binding"})),
        json!({"schema": "rebuild-request/v1"}),
        json!({"schema": "rebuild-request/v2"}),
    ];
    for body in &bad {
        let (status, _) = post_json(&w.router, "/v1/rebuild", Some(&w.operator), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _) = post(&w.router, "/v1/rebuild", Some(&w.operator), "not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(snapshots(&w).await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let w = world().await;
    let big = request("repo-17", &json!({"reason": "x".repeat(70 * 1024)}));
    let (status, _) = post_json(&w.router, "/v1/rebuild", Some(&w.operator), &big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    w.db.finish().await;
}

/// One committed batch of the connector that advances its cursor by one, from `after`.
async fn advance(w: &World, native_id: &str, after: u64, to: &str) {
    let item = serde_json::from_value(ingest_item(native_id, "text")).unwrap();
    let checkpoint = Checkpoint {
        after,
        advance_to: Some(to.to_owned()),
    };
    write_batch(
        &TenantScope::for_tests("tenant-a"),
        &w.db.api,
        w.binding,
        &[item],
        Some(&checkpoint),
    )
    .await
    .unwrap();
}

async fn rebuild(w: &World) -> Value {
    let (status, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({"default": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn the_response_lists_the_cursor_of_each_binding_as_it_was_at_the_request() {
    let w = world().await;
    advance(&w, "a", 0, "page-1").await;
    let first = rebuild(&w).await;
    assert_eq!(
        first["sources"],
        json!([{"binding": "tracker-east", "checkpoint": "page-1", "seq": 1}])
    );
    advance(&w, "b", 1, "page-2").await;
    let second = rebuild(&w).await;
    assert_eq!(
        second["sources"],
        json!([{"binding": "tracker-east", "checkpoint": "page-2", "seq": 2}])
    );
    // What the first one recorded is what it answered with.
    let recorded: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT generation, seq, position FROM snapshot_sources ORDER BY generation",
    )
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        [(1, 1, "page-1".to_owned()), (2, 2, "page-2".to_owned())]
    );
    decode::<RebuildResponse>(&second).unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn a_repository_whose_connectors_never_advanced_gets_an_empty_list() {
    let w = world().await;
    let body = rebuild(&w).await;
    assert_eq!(body["sources"], json!([]));
    assert_eq!(
        decode::<RebuildResponse>(&body).unwrap().sources,
        Some(Vec::new())
    );
    w.db.finish().await;
}

/// A transaction that holds the repository's shared lock, as every batch of ingest does.
async fn writer_in_flight(w: &World) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let mut writer = w.db.owner.begin().await.unwrap();
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('kb.revocation:' || $1::text, 0))",
    )
    .bind(repository)
    .execute(&mut *writer)
    .await
    .unwrap();
    writer
}

#[tokio::test]
async fn a_rebuild_that_can_not_get_the_lock_in_time_is_a_retryable_503_and_writes_nothing() {
    let w = world().await;
    let writer = writer_in_flight(&w).await;
    let started = std::time::Instant::now();
    let (status, retry, _) = common::http::post_retry_after(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &request("repo-17", &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(retry.as_deref(), Some("1"));
    assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    assert_eq!(snapshots(&w).await, 0);
    writer.commit().await.unwrap();
    // The same request goes through once the batch is done.
    let body = rebuild(&w).await;
    assert_eq!(body["generation"], 1);
    w.db.finish().await;
}

/// The database may default to REPEATABLE READ. The rebuild asks for READ COMMITTED itself, so
/// the cursors it copies include the batch it waited for.
#[tokio::test]
async fn a_repeatable_read_default_does_not_make_the_copied_cursors_lag() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;

    let w = world().await;
    let options = PgConnectOptions::from_str(&std::env::var("KB_API_DATABASE_URL").unwrap())
        .unwrap()
        .options([
            ("search_path", w.db.schema.as_str()),
            ("default_transaction_isolation", "repeatable read"),
        ]);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(options);
    let router = common::http::app_with_pool(pool.clone(), 5000);
    let mut writer = writer_in_flight(&w).await;
    let (operator, request) = (
        w.operator.clone(),
        request("repo-17", &json!({"default": true})),
    );
    let asking =
        tokio::spawn(
            async move { post_json(&router, "/v1/rebuild", Some(&operator), &request).await },
        );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!asking.is_finished(), "the rebuild did not wait");
    // The batch in flight moves the cursor and commits while the rebuild waits.
    sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) \
         SELECT binding_id, repository_id, 1, 'page-1' FROM source_bindings",
    )
    .execute(&mut *writer)
    .await
    .unwrap();
    writer.commit().await.unwrap();
    let (status, body) = asking.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["sources"],
        json!([{"binding": "tracker-east", "checkpoint": "page-1", "seq": 1}])
    );
    pool.close().await;
    w.db.finish().await;
}
