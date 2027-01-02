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
use kb_service::db::sync::{MAX_SYNC_GAPS, SyncGap, SyncGaps, find_sync_gaps};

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

async fn all_gaps_for(f: &Fixture, tenant: &str, purpose: &str, unix: i64) -> SyncGaps {
    let mut conn = f.db.api.acquire().await.unwrap();
    find_sync_gaps(
        &TenantScope::for_tests(tenant),
        &mut conn,
        &repo(),
        purpose,
        Some(Timestamp::from_unix(unix)),
    )
    .await
    .unwrap()
}

async fn gaps_for(f: &Fixture, tenant: &str, purpose: &str, unix: i64) -> Vec<SyncGap> {
    all_gaps_for(f, tenant, purpose, unix).await.named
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
        format!("sync_stale last_sync={stamp} binding=tracker-east")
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
async fn without_a_time_the_database_clock_decides() {
    let f = fixture().await;
    let fresh = tracked(&f, "tracker-east").await;
    tracked(&f, "tracker-west").await;
    advance(&f, fresh).await;
    let mut conn = f.db.api.acquire().await.unwrap();
    let gaps = find_sync_gaps(
        &TenantScope::for_tests("tenant-a"),
        &mut conn,
        &repo(),
        "review",
        None,
    )
    .await
    .unwrap();
    assert_eq!(names(&gaps.named), ["tracker-west"]);
    drop(conn);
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

#[tokio::test]
async fn a_revoked_binding_is_never_named() {
    let f = fixture().await;
    let binding = tracked(&f, "tracker-east").await;
    tracked(&f, "tracker-west").await;
    advance(&f, binding).await;
    let far = db_now(&f).await + 10_000_000;
    assert_eq!(
        names(&gaps_at(&f, far).await),
        ["tracker-east", "tracker-west"]
    );
    sqlx::query(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'owner request (synthetic)', now())",
    )
    .bind(f.repository)
    .bind(binding)
    .execute(&f.db.api)
    .await
    .unwrap();
    assert_eq!(names(&gaps_at(&f, far).await), ["tracker-west"]);
    // An object revocation does not retire the binding.
    sqlx::query(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, reason, effective_at) \
         SELECT $1, binding_id, 'object', 'issue', '1', '3', 'owner request (synthetic)', now() \
         FROM source_bindings WHERE binding_key = 'tracker-west'",
    )
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap();
    assert_eq!(names(&gaps_at(&f, far).await), ["tracker-west"]);
    f.db.finish().await;
}

#[tokio::test]
async fn many_gaps_are_cut_to_a_bound_with_a_count_of_the_rest() {
    let f = fixture().await;
    for n in 0..MAX_SYNC_GAPS + 5 {
        tracked(&f, &format!("tracker-{n:03}")).await;
    }
    let all = all_gaps_for(&f, "tenant-a", "review", db_now(&f).await).await;
    assert_eq!(all.named.len(), MAX_SYNC_GAPS);
    assert_eq!(all.more, 5);
    assert_eq!(all.named[0].binding_key, "tracker-000");
    assert_eq!(all.texts().last().unwrap(), "sync_more count=5");
    assert_eq!(all.texts().len(), MAX_SYNC_GAPS + 1);

    // At the bound exactly, nothing is summarised.
    sqlx::query("DELETE FROM source_bindings WHERE binding_key >= $1")
        .bind(format!("tracker-{MAX_SYNC_GAPS:03}"))
        .execute(&f.db.owner)
        .await
        .unwrap();
    let all = all_gaps_for(&f, "tenant-a", "review", db_now(&f).await).await;
    assert_eq!((all.named.len(), all.more), (MAX_SYNC_GAPS, 0));
    assert_eq!(all.texts().len(), MAX_SYNC_GAPS);
    f.db.finish().await;
}

#[test]
fn a_key_with_spaces_is_the_rest_of_the_text() {
    let gap = SyncGap {
        binding_key: "odd key last_sync=x".to_owned(),
        last_sync: Some(Timestamp::from_unix(0)),
    };
    assert_eq!(
        gap.to_string(),
        "sync_stale last_sync=1970-01-01T00:00:00Z binding=odd key last_sync=x"
    );
}
