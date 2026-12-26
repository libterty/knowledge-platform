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

#[tokio::test]
async fn migrating_an_empty_database_creates_the_tables() {
    let db = TestDb::empty().await;
    kb_service::db::migrate(&db.owner).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = $1 AND table_name <> '_sqlx_migrations' ORDER BY 1",
    )
    .bind(&db.schema)
    .fetch_all(&db.owner)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "api_clients",
            "evidence",
            "evidence_search",
            "outbox",
            "relations",
            "repositories",
            "source_bindings"
        ]
    );
    db.finish().await;
}

#[tokio::test]
async fn a_second_migration_does_nothing() {
    let db = TestDb::empty().await;
    kb_service::db::migrate(&db.owner).await.unwrap();
    let before: Vec<(i64, String)> =
        sqlx::query_as("SELECT version, installed_on::text FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&db.owner)
            .await
            .unwrap();
    assert_eq!(before.len(), 1);

    kb_service::db::migrate(&db.owner).await.unwrap();
    let after: Vec<(i64, String)> =
        sqlx::query_as("SELECT version, installed_on::text FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&db.owner)
            .await
            .unwrap();
    assert_eq!(before, after);
    db.finish().await;
}
