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
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat('a', 64), $1, $2, 'tracker', 'tracker-east.example.invalid', 'issue', '42', '3', 'https://tracker.example.invalid/42', \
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
    db.first_acl_check(&format!("ev-{}", "a".repeat(64))).await;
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
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat('c', 64), $1, $2, 'tracker', 'tracker-east.example.invalid', 'issue', '43', '1', 'https://tracker.example.invalid/43', \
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
    let hash = random_token_hash(&f.db.owner).await.1;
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
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, \
         locator, content_digest, retrieved_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         SELECT 'ev-' || repeat('d', 64), repository_id, binding_id, 'tracker', 'tracker-east.example.invalid', 'issue', '9', '1', 'https://tracker.example.invalid/9', \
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

#[tokio::test]
async fn the_api_cannot_set_a_column_the_database_owns() {
    let f = fixture().await;
    // recorded_at is the database's clock: a connector may not back-date a record.
    denied(
        &f.db.api,
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, locator, content_digest, retrieved_at, recorded_at, valid_from, \
         sensitivity, acl_version, acl_checked_at, policy_epoch, retention_policy) \
         SELECT 'ev-' || repeat('e', 64), repository_id, binding_id, source_provider, source_instance, \
         'issue', '77', '1', 'https://tracker.example.invalid/77', 'sha256:' || repeat('b', 64), now(), \
         '2000-01-01', now(), 'internal', 'v1', now(), 1, 'standard' FROM evidence",
    )
    .await;
    denied(
        &f.db.api,
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, recorded_at) \
         SELECT evidence_id, repository_id, 'v2', now(), 'internal', '2000-01-01' FROM evidence",
    )
    .await;
    denied(
        &f.db.api,
        "INSERT INTO acl_checks (acl_check_id, evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         OVERRIDING SYSTEM VALUE SELECT 1, evidence_id, repository_id, 'v2', now(), 'internal' FROM evidence",
    )
    .await;
    // The outbox state is the worker's. A queued row is always pending, with no attempts.
    denied(
        &f.db.api,
        "INSERT INTO outbox (repository_id, kind, evidence_id, state) \
         SELECT repository_id, 'other', evidence_id, 'done' FROM evidence",
    )
    .await;
    denied(
        &f.db.api,
        "INSERT INTO outbox (repository_id, kind, evidence_id, attempts) \
         SELECT repository_id, 'other', evidence_id, 4 FROM evidence",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_appends_acl_checks_and_cannot_change_them() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, valid_to, expires_at) \
         SELECT evidence_id, repository_id, 'v2', now(), 'internal', NULL, NULL FROM evidence",
    )
    .execute(&f.db.api)
    .await
    .unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM acl_checks")
        .fetch_one(&f.db.api)
        .await
        .unwrap();
    assert_eq!(seen, 2);
    denied(&f.db.api, "UPDATE acl_checks SET sensitivity = 'public'").await;
    denied(&f.db.api, "DELETE FROM acl_checks").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_has_nothing_to_do_with_acl_checks() {
    let f = fixture().await;
    denied(&f.db.worker, "SELECT count(*) FROM acl_checks").await;
    denied(
        &f.db.worker,
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'v2', now(), 'public' FROM evidence",
    )
    .await;
    denied(&f.db.worker, "UPDATE acl_checks SET sensitivity = 'public'").await;
    denied(&f.db.worker, "DELETE FROM acl_checks").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_reads_the_permission_state_and_cannot_write_it() {
    let f = fixture().await;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM acl_state")
        .fetch_one(&f.db.api)
        .await
        .unwrap();
    assert_eq!(seen, 1);
    denied(
        &f.db.api,
        "INSERT INTO acl_state (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'v2', now(), 'public' FROM evidence",
    )
    .await;
    denied(&f.db.api, "UPDATE acl_state SET sensitivity = 'public'").await;
    denied(
        &f.db.api,
        "UPDATE acl_state SET valid_to = NULL, expires_at = NULL",
    )
    .await;
    denied(&f.db.api, "DELETE FROM acl_state").await;
    denied(&f.db.api, "TRUNCATE acl_state").await;
    f.db.finish().await;
}

#[tokio::test]
async fn an_appended_check_reaches_the_state_through_the_database_alone() {
    let f = fixture().await;
    // kb_api appends a looser check; the state follows the rule and the api never writes it.
    sqlx::query(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'v2', now(), 'public' FROM evidence",
    )
    .execute(&f.db.api)
    .await
    .unwrap();
    let (version, sensitivity): (String, String) =
        sqlx::query_as("SELECT acl_version, sensitivity FROM acl_state")
            .fetch_one(&f.db.api)
            .await
            .unwrap();
    assert_eq!((version.as_str(), sensitivity.as_str()), ("v2", "internal"));
    f.db.finish().await;
}

#[tokio::test]
async fn nobody_but_the_owner_can_call_the_function_that_keeps_the_state() {
    let f = fixture().await;
    let name = "acl_checks_fold_into_state";
    for pool in [&f.db.api, &f.db.worker] {
        denied(pool, "SELECT acl_checks_fold_into_state()").await;
    }
    let public_may: bool = sqlx::query_scalar(
        "SELECT bool_or(has_function_privilege('kb_api', p.oid, 'EXECUTE') \
                        OR has_function_privilege('kb_worker', p.oid, 'EXECUTE')) \
         FROM pg_proc p WHERE p.proname = $1 AND p.pronamespace = current_schema()::regnamespace",
    )
    .bind(name)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(!public_may);
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_has_nothing_to_do_with_the_permission_state() {
    let f = fixture().await;
    denied(&f.db.worker, "SELECT count(*) FROM acl_state").await;
    denied(
        &f.db.worker,
        "INSERT INTO acl_state (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'v2', now(), 'public' FROM evidence",
    )
    .await;
    denied(&f.db.worker, "UPDATE acl_state SET sensitivity = 'public'").await;
    denied(&f.db.worker, "DELETE FROM acl_state").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_cannot_change_a_relation_or_move_an_index_entry() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'a', 'b', 'b', 'calls', 'x', 1, 1, 'r', 'resolved', 1, evidence_id FROM evidence",
    )
    .execute(&f.db.worker)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv) \
         SELECT evidence_id, repository_id, to_tsvector('simple', 'x') FROM evidence",
    )
    .execute(&f.db.worker)
    .await
    .unwrap();
    denied(&f.db.worker, "UPDATE relations SET confidence = 0").await;
    denied(&f.db.worker, "DELETE FROM relations").await;
    denied(
        &f.db.worker,
        "UPDATE evidence_search SET repository_id = repository_id",
    )
    .await;
    denied(
        &f.db.worker,
        "UPDATE evidence_search SET evidence_id = evidence_id",
    )
    .await;
    sqlx::query("UPDATE evidence_search SET tsv = to_tsvector('simple', 'y'), indexed_at = now()")
        .execute(&f.db.worker)
        .await
        .unwrap();
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_writes_a_cursor_by_its_number_and_position_only_and_the_worker_never_sees_it() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) VALUES ($1, $2, 1, 'p1')",
    )
    .bind(f.binding)
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap();
    sqlx::query("UPDATE sync_cursors SET seq = 2, position = 'p2'")
        .execute(&f.db.api)
        .await
        .unwrap();
    let (seq, position): (i64, String) = sqlx::query_as("SELECT seq, position FROM sync_cursors")
        .fetch_one(&f.db.api)
        .await
        .unwrap();
    assert_eq!((seq, position.as_str()), (2, "p2"));
    // Not the ids, not the time.
    denied(&f.db.api, "UPDATE sync_cursors SET binding_id = binding_id").await;
    denied(
        &f.db.api,
        "UPDATE sync_cursors SET repository_id = repository_id",
    )
    .await;
    denied(&f.db.api, "UPDATE sync_cursors SET updated_at = now()").await;
    denied(&f.db.api, "DELETE FROM sync_cursors").await;
    // The worker has no privilege on the table at all.
    denied(&f.db.worker, "SELECT count(*) FROM sync_cursors").await;
    denied(
        &f.db.worker,
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) SELECT binding_id, repository_id, 1, 'x' FROM source_bindings",
    )
    .await;
    denied(&f.db.worker, "UPDATE sync_cursors SET seq = seq + 1").await;
    f.db.finish().await;
}
