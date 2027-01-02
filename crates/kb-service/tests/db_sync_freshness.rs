#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Source capabilities and the freshness of a binding's sync (migration 0011, issue #147): the
//! columns the owner sets, and the bindings a reader is told are out of date. The data is synthetic.

mod common;
use common::{TestDb, sqlstate};
use kb_contract::{RepoRef, Timestamp};
use kb_service::TenantScope;
use kb_service::db::sync::{SyncGap, find_sync_gaps};

const DENIED: &str = "42501";
const CHECK_VIOLATION: &str = "23514";

struct Fixture {
    db: TestDb,
    repository: i64,
}

async fn fixture() -> Fixture {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    Fixture { db, repository }
}

fn repo() -> RepoRef {
    serde_json::from_value(serde_json::json!({
        "org": "example-org",
        "provider_instance": "scm.example.invalid",
        "repository": "repo-17"
    }))
    .unwrap()
}

/// A binding made the way an operator would, so it keeps the default limit.
async fn binding_for(f: &Fixture, repository: i64, key: &str, purpose: &str) -> i64 {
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
    .fetch_one(&f.db.owner)
    .await
    .unwrap()
}

async fn tracked(f: &Fixture, key: &str) -> i64 {
    binding_for(f, f.repository, key, "review").await
}

async fn set_limit(f: &Fixture, binding: i64, seconds: Option<i32>) {
    sqlx::query("UPDATE source_bindings SET freshness_limit_seconds = $2 WHERE binding_id = $1")
        .bind(binding)
        .bind(seconds)
        .execute(&f.db.owner)
        .await
        .unwrap();
}

/// The binding's cursor moves at the database's clock, as an ingest batch moves it.
async fn advance(f: &Fixture, binding: i64) {
    sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) VALUES ($1, $2, 1, 'p') \
         ON CONFLICT (binding_id) DO UPDATE SET seq = sync_cursors.seq + 1",
    )
    .bind(binding)
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap();
}

async fn db_now(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT extract(epoch FROM now())::bigint")
        .fetch_one(&f.db.owner)
        .await
        .unwrap()
}

async fn gaps_for(f: &Fixture, tenant: &str, purpose: &str, unix: i64) -> Vec<SyncGap> {
    let mut conn = f.db.api.acquire().await.unwrap();
    find_sync_gaps(
        &TenantScope::for_tests(tenant),
        &mut conn,
        &repo(),
        purpose,
        Timestamp::from_unix(unix),
    )
    .await
    .unwrap()
}

async fn gaps_at(f: &Fixture, unix: i64) -> Vec<SyncGap> {
    gaps_for(f, "tenant-a", "review", unix).await
}

fn names(gaps: &[SyncGap]) -> Vec<&str> {
    gaps.iter().map(|g| g.binding_key.as_str()).collect()
}

#[tokio::test]
async fn capabilities_default_to_off_and_the_limit_to_a_day() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    let row: (bool, bool, bool, Option<i32>) = sqlx::query_as(
        "SELECT supports_backfill, supports_deletion_lookup, supports_permission_recheck, \
         freshness_limit_seconds FROM source_bindings WHERE binding_id = $1",
    )
    .bind(binding)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(row, (false, false, false, Some(86_400)));
    f.db.finish().await;
}

#[tokio::test]
async fn only_the_owner_sets_capabilities_and_the_limit_and_the_limit_is_positive() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    for column in [
        "supports_backfill = true",
        "supports_deletion_lookup = true",
        "supports_permission_recheck = true",
        "freshness_limit_seconds = 60",
    ] {
        let statement = format!("UPDATE source_bindings SET {column} WHERE binding_id = $1");
        for (who, pool) in [("api", &f.db.api), ("worker", &f.db.worker)] {
            let err = sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .bind(binding)
                .execute(pool)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&err).as_deref(), Some(DENIED), "{who}: {column}");
        }
    }
    for bad in [0, -5] {
        let err = sqlx::query(
            "UPDATE source_bindings SET freshness_limit_seconds = $2 WHERE binding_id = $1",
        )
        .bind(binding)
        .bind(bad)
        .execute(&f.db.owner)
        .await
        .unwrap_err();
        assert_eq!(sqlstate(&err).as_deref(), Some(CHECK_VIOLATION), "{bad}");
    }
    // The service reads the new columns.
    let read: bool = sqlx::query_scalar("SELECT supports_backfill FROM source_bindings")
        .fetch_one(&f.db.api)
        .await
        .unwrap();
    assert!(!read);
    f.db.finish().await;
}

#[tokio::test]
async fn a_binding_that_never_synced_is_named_without_a_time() {
    let f = fixture().await;
    tracked(&f, "tracker-east").await;
    let gaps = gaps_at(&f, db_now(&f).await).await;
    assert_eq!(
        gaps,
        [SyncGap {
            binding_key: "tracker-east".to_owned(),
            last_sync: None
        }]
    );
    assert_eq!(gaps[0].to_string(), "sync_never binding=tracker-east");
    f.db.finish().await;
}

#[tokio::test]
async fn a_fresh_binding_is_not_named_and_a_stale_one_is_named_with_its_last_sync() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    set_limit(&f, binding, Some(600)).await;
    advance(&f, binding).await;
    let synced: i64 =
        sqlx::query_scalar("SELECT extract(epoch FROM updated_at)::bigint FROM sync_cursors")
            .fetch_one(&f.db.owner)
            .await
            .unwrap();

    // Exactly the limit is fresh, as for a permission check; one second more is stale.
    assert!(gaps_at(&f, synced + 600).await.is_empty());
    let gaps = gaps_at(&f, synced + 601).await;
    assert_eq!(names(&gaps), ["tracker-east"]);
    let stamp = Timestamp::from_unix(synced).to_string();
    assert_eq!(
        gaps[0].to_string(),
        format!("sync_stale binding=tracker-east last_sync={stamp}")
    );
    f.db.finish().await;
}

#[tokio::test]
async fn a_later_advance_makes_a_stale_binding_fresh_again() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    set_limit(&f, binding, Some(600)).await;
    advance(&f, binding).await;
    assert_eq!(gaps_at(&f, db_now(&f).await + 10_000).await.len(), 1);
    advance(&f, binding).await;
    assert!(gaps_at(&f, db_now(&f).await).await.is_empty());
    f.db.finish().await;
}

#[tokio::test]
async fn a_binding_without_a_limit_is_not_tracked() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    set_limit(&f, binding, None).await;
    assert!(gaps_at(&f, db_now(&f).await + 10_000_000).await.is_empty());
    f.db.finish().await;
}

#[tokio::test]
async fn bindings_the_reader_can_not_see_are_never_named() {
    let f = fixture().await;
    tracked(&f, "tracker-east").await;
    // A binding made for another purpose, one of another repository of the same tenant, and one of
    // the same repository name under another tenant. All are stale and none may be named.
    binding_for(&f, f.repository, "wiki-private", "audit").await;
    let other =
        f.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    binding_for(&f, other, "tracker-other", "review").await;
    let foreign =
        f.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-17")
            .await;
    binding_for(&f, foreign, "tracker-foreign", "review").await;

    let now = db_now(&f).await + 10_000_000;
    let gaps = gaps_at(&f, now).await;
    assert_eq!(names(&gaps), ["tracker-east"]);
    let text: String = gaps.iter().map(ToString::to_string).collect();
    for hidden in ["wiki-private", "tracker-other", "tracker-foreign"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    // The tenant of the scope decides, not the repository name.
    assert_eq!(
        names(&gaps_for(&f, "tenant-b", "review", now).await),
        ["tracker-foreign"]
    );
    assert!(gaps_for(&f, "tenant-c", "review", now).await.is_empty());
    f.db.finish().await;
}

#[tokio::test]
async fn gaps_come_in_the_order_of_the_binding_keys() {
    let f = fixture().await;
    tracked(&f, "tracker-west").await;
    tracked(&f, "tracker-east").await;
    let gaps = gaps_at(&f, db_now(&f).await).await;
    assert_eq!(names(&gaps), ["tracker-east", "tracker-west"]);
    f.db.finish().await;
}
