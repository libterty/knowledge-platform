#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Migration 0002: what a client may ask for and which recipients a binding allows. The defaults
//! are the strictest values, and only the owner can loosen them.

mod common;
use common::{TestDb, random_token_hash, sqlstate};

const DENIED: &str = "42501";

#[tokio::test]
async fn a_new_binding_allows_no_external_model_and_no_region() {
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
    let (external, regions): (bool, Vec<String>) = sqlx::query_as(
        "SELECT external_model, model_regions FROM source_bindings WHERE binding_id = $1",
    )
    .bind(binding)
    .fetch_one(&db.api)
    .await
    .unwrap();
    assert!(!external);
    assert!(regions.is_empty());
    db.finish().await;
}

#[tokio::test]
async fn a_new_client_may_use_no_purpose_and_no_audience() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let hash = random_token_hash(&db.owner).await.1;
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) VALUES ('tenant-a', 'reader', $1, $2)")
        .bind(repository)
        .bind(hash)
        .execute(&db.owner)
        .await
        .unwrap();
    let (purposes, audiences): (Vec<String>, Vec<String>) =
        sqlx::query_as("SELECT purposes, audiences FROM api_clients")
            .fetch_one(&db.api)
            .await
            .unwrap();
    assert!(purposes.is_empty());
    assert!(audiences.is_empty());
    db.finish().await;
}

#[tokio::test]
async fn the_api_and_the_worker_cannot_loosen_or_read_what_they_should_not() {
    let db = TestDb::migrated().await;
    for sql in [
        "UPDATE source_bindings SET external_model = true",
        "UPDATE source_bindings SET model_regions = '{region-a}'",
        "UPDATE api_clients SET purposes = '{review}'",
        "UPDATE api_clients SET audiences = '{self}'",
    ] {
        let error = sqlx::query(sql).execute(&db.api).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}");
    }
    for sql in [
        "SELECT purposes FROM api_clients",
        "SELECT audiences FROM api_clients",
        "SELECT external_model FROM source_bindings",
        "SELECT model_regions FROM source_bindings",
    ] {
        let error = sqlx::query(sql).fetch_all(&db.worker).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}");
    }
    db.finish().await;
}

#[tokio::test]
async fn a_binding_needs_at_least_one_purpose_and_no_empty_entry() {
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
    for bad in [
        "'{}'::text[]",
        "ARRAY[NULL]::text[]",
        "ARRAY['review', 'review']",
        "ARRAY['a', 'b', 'a']",
    ] {
        let sql = format!("UPDATE source_bindings SET purposes = {bad} WHERE binding_id = $1");
        let error = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(binding)
            .execute(&db.owner)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some("23514"), "{bad}");
    }
    let column: Option<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'source_bindings' AND column_name = 'purpose'",
    )
    .fetch_optional(&db.owner)
    .await
    .unwrap();
    assert_eq!(column, None, "the single purpose column is gone");
    db.finish().await;
}

#[tokio::test]
async fn the_key_and_repository_of_a_binding_never_change_but_its_other_settings_may() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
        .await;
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    // An evidence ID is derived from both, and a reader reports the binding key it finds here.
    for sql in [
        "UPDATE source_bindings SET binding_key = 'renamed' WHERE binding_id = $1",
        "UPDATE source_bindings SET repository_id = (SELECT repository_id FROM repositories WHERE provider_repo_id = 'repo-18') WHERE binding_id = $1",
    ] {
        let error = sqlx::query(sql)
            .bind(binding)
            .execute(&db.owner)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some("23514"), "{sql}");
    }
    for sql in [
        "UPDATE source_bindings SET owner = 'team-b' WHERE binding_id = $1",
        "UPDATE source_bindings SET region = 'region-b', max_permission_age_seconds = 60 WHERE binding_id = $1",
        "UPDATE source_bindings SET external_model = true, model_regions = '{r}' WHERE binding_id = $1",
        "UPDATE source_bindings SET binding_key = binding_key WHERE binding_id = $1",
    ] {
        let done = sqlx::query(sql)
            .bind(binding)
            .execute(&db.owner)
            .await
            .unwrap();
        assert_eq!(done.rows_affected(), 1, "{sql}");
    }
    db.finish().await;
}
