#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Snapshots that exist before migration 0007 are of the default branch: the flag was not there, and
//! an unpinned query read the newest of them. The data is synthetic.

mod common;
use common::TestDb;

const BEFORE_DEFAULT_FLAG: i64 = 7;

#[tokio::test]
async fn snapshots_from_before_the_flag_are_default_and_later_ones_are_not_unless_they_say_so() {
    let db = TestDb::migrated_before(BEFORE_DEFAULT_FLAG).await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    for _ in 0..2 {
        sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, repeat('a', 40))")
            .bind(repository)
            .execute(&db.owner)
            .await
            .unwrap();
    }
    kb_service::db::migrate(&db.owner).await.unwrap();
    sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, repeat('b', 40))")
        .bind(repository)
        .execute(&db.owner)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO snapshots (repository_id, git_sha, is_default) VALUES ($1, repeat('c', 40), true)",
    )
    .bind(repository)
    .execute(&db.owner)
    .await
    .unwrap();
    let flags: Vec<(i64, bool)> =
        sqlx::query_as("SELECT generation, is_default FROM snapshots ORDER BY generation")
            .fetch_all(&db.owner)
            .await
            .unwrap();
    assert_eq!(flags, [(1, true), (2, true), (3, false), (4, true)]);
    db.finish().await;
}
