#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Each database identity can do its job and nothing else. The connections are real logins as
//! `kb_api` and `kb_worker`, so these tests fail if a grant in the migration is too wide.

mod common;
use common::{TestDb, random_token_hash, sqlstate};

const DENIED: &str = "42501";

struct Fixture {
    db: TestDb,
    repository: i64,
    binding: i64,
}

async fn fixture() -> Fixture {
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
    sqlx::query(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat('a', 64), $1, $2, 'issue', '42', '3', 'https://tracker.example.invalid/42', \
         'sha256:' || repeat('b', 64), now(), now(), 'internal', 'v1', now(), 1, 'standard')",
    )
    .bind(repository)
    .bind(binding)
    .execute(&db.owner)
    .await
    .unwrap();
    sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, 'index', 'ev-' || repeat('a', 64))")
        .bind(repository)
        .execute(&db.owner)
        .await
        .unwrap();
    Fixture {
        db,
        repository,
        binding,
    }
}

async fn denied(pool: &sqlx::PgPool, sql: &'static str) {
    let error = sqlx::query(sql).execute(pool).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
}

#[tokio::test]
async fn the_api_cannot_change_or_delete_evidence() {
    let f = fixture().await;
    denied(&f.db.api, "UPDATE evidence SET body = 'changed'").await;
    denied(&f.db.api, "DELETE FROM evidence").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_cannot_write_the_search_index_or_change_the_outbox() {
    let f = fixture().await;
    denied(
        &f.db.api,
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv) \
         SELECT evidence_id, repository_id, to_tsvector('simple', 'x') FROM evidence",
    )
    .await;
    denied(&f.db.api, "UPDATE outbox SET state = 'done'").await;
    denied(&f.db.api, "DELETE FROM outbox").await;
    denied(
        &f.db.api,
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'a', 'b', 'b', 'calls', 'x', 1, 1, 'r', 'resolved', 1, evidence_id FROM evidence",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_can_read_what_it_serves_and_append_evidence_and_outbox() {
    let f = fixture().await;
    for table in [
        "repositories",
        "source_bindings",
        "api_clients",
        "evidence",
        "evidence_search",
        "relations",
    ] {
        let sql = format!("SELECT count(*) FROM {table}");
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .fetch_one(&f.db.api)
            .await
            .unwrap_or_else(|e| panic!("kb_api reads {table}: {e}"));
    }
    sqlx::query(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat('c', 64), $1, $2, 'issue', '43', '1', 'https://tracker.example.invalid/43', \
         'sha256:' || repeat('b', 64), now(), now(), 'internal', 'v1', now(), 1, 'standard')",
    )
    .bind(f.repository)
    .bind(f.binding)
    .execute(&f.db.api)
    .await
    .unwrap();
    sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, 'index', 'ev-' || repeat('c', 64))")
        .bind(f.repository)
        .execute(&f.db.api)
        .await
        .unwrap();
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_cannot_read_clients_or_write_evidence() {
    let f = fixture().await;
    let hash = random_token_hash(&f.db.owner).await;
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, binding_id, token_sha256) VALUES ('tenant-a', 'connector', $1, $2)")
        .bind(f.binding)
        .bind(hash)
        .execute(&f.db.owner)
        .await
        .unwrap();
    denied(&f.db.worker, "SELECT token_sha256 FROM api_clients").await;
    denied(&f.db.worker, "SELECT count(*) FROM source_bindings").await;
    denied(
        &f.db.worker,
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         SELECT 'ev-' || repeat('d', 64), repository_id, binding_id, 'issue', '9', '1', 'https://tracker.example.invalid/9', \
         'sha256:' || repeat('b', 64), now(), now(), 'internal', 'v1', now(), 1, 'standard' FROM evidence",
    )
    .await;
    denied(&f.db.worker, "UPDATE evidence SET body = 'changed'").await;
    denied(&f.db.worker, "DELETE FROM evidence").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_can_update_the_outbox_but_only_its_progress_columns() {
    let f = fixture().await;
    let done = sqlx::query("UPDATE outbox SET state = 'done', updated_at = now()")
        .execute(&f.db.worker)
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 1);
    denied(&f.db.worker, "UPDATE outbox SET evidence_id = evidence_id").await;
    denied(&f.db.worker, "DELETE FROM outbox").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_can_write_the_search_index_and_relations() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv) \
         SELECT evidence_id, repository_id, to_tsvector('simple', 'x') FROM evidence",
    )
    .execute(&f.db.worker)
    .await
    .unwrap();
    sqlx::query("UPDATE evidence_search SET indexed_at = now()")
        .execute(&f.db.worker)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'a', 'b', 'b', 'calls', 'x', 1, 1, 'r', 'resolved', 1, evidence_id FROM evidence",
    )
    .execute(&f.db.worker)
    .await
    .unwrap();
    f.db.finish().await;
}
