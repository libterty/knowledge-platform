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
use common::{TestDb, sqlstate};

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
            "acl_checks",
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

#[tokio::test]
async fn the_migration_does_not_rely_on_the_postgresql_default_for_the_public_schema() {
    let db = TestDb::empty().await;
    // PostgreSQL 14 and older let every role create objects in `public`. Put that back, then migrate.
    sqlx::query("GRANT CREATE ON SCHEMA public TO PUBLIC")
        .execute(&db.owner)
        .await
        .unwrap();
    kb_service::db::migrate(&db.owner).await.unwrap();
    for role in ["kb_api", "kb_worker"] {
        let can_create: bool =
            sqlx::query_scalar("SELECT has_schema_privilege($1, 'public', 'CREATE')")
                .bind(role)
                .fetch_one(&db.owner)
                .await
                .unwrap();
        assert!(!can_create, "{role} can create objects in public");
    }
    db.finish().await;
}

#[tokio::test]
async fn nothing_on_the_database_is_granted_to_public() {
    let db = TestDb::empty().await;
    // An ACL entry with an empty grantee is PUBLIC (for example `=Tc/kb_owner`).
    let public: Vec<String> = sqlx::query_scalar(
        "SELECT item::text FROM pg_database, unnest(datacl) AS item \
         WHERE datname = current_database() AND item::text LIKE '=%'",
    )
    .fetch_all(&db.owner)
    .await
    .unwrap();
    assert!(public.is_empty(), "granted to PUBLIC: {public:?}");
    db.finish().await;
}

#[tokio::test]
async fn evidence_is_stamped_with_whole_seconds_so_a_query_at_that_second_finds_it() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(repository, "scm", ("scm", "scm.example.invalid"), 300)
        .await;
    let (evidence_rounded, check_rounded): (bool, bool) = {
        sqlx::query(
            "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
             object_type, native_id, revision, locator, content_digest, retrieved_at, valid_from, sensitivity, \
             acl_version, acl_checked_at, policy_epoch, retention_policy) \
             VALUES ('ev-' || repeat('a', 64), $1, $2, 'scm', 'scm.example.invalid', 'file', 'a', 'r', \
             'https://scm.example.invalid/a', 'sha256:' || repeat('b', 64), now(), now(), 'internal', 'v1', now(), 1, 'standard')",
        )
        .bind(repository)
        .bind(binding)
        .execute(&db.owner)
        .await
        .unwrap();
        db.first_acl_check(&format!("ev-{}", "a".repeat(64))).await;
        let e: bool = sqlx::query_scalar(
            "SELECT recorded_at = date_trunc('second', recorded_at) FROM evidence",
        )
        .fetch_one(&db.owner)
        .await
        .unwrap();
        let c: bool = sqlx::query_scalar(
            "SELECT recorded_at = date_trunc('second', recorded_at) FROM acl_checks",
        )
        .fetch_one(&db.owner)
        .await
        .unwrap();
        (e, c)
    };
    assert!(
        evidence_rounded,
        "evidence.recorded_at has a fraction of a second"
    );
    assert!(
        check_rounded,
        "acl_checks.recorded_at has a fraction of a second"
    );
    db.finish().await;
}

/// Two repositories, evidence in the first. Each derived table must refuse a row that names the
/// second repository for that evidence.
#[tokio::test]
async fn a_derived_row_must_name_the_repository_of_its_evidence() {
    let db = TestDb::migrated().await;
    let one = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-1")
        .await;
    let two = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-2")
        .await;
    let binding = db
        .binding(one, "scm", ("scm", "scm.example.invalid"), 300)
        .await;
    sqlx::query(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, locator, content_digest, retrieved_at, valid_from, sensitivity, \
         acl_version, acl_checked_at, policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat('a', 64), $1, $2, 'scm', 'scm.example.invalid', 'file', 'a', 'r', \
         'https://scm.example.invalid/a', 'sha256:' || repeat('b', 64), now(), now(), 'internal', 'v1', now(), 1, 'standard')",
    )
    .bind(one)
    .bind(binding)
    .execute(&db.owner)
    .await
    .unwrap();
    let id = format!("ev-{}", "a".repeat(64));
    let statements = [
        "INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, 'index', $2)",
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv) VALUES ($2, $1, to_tsvector('simple', 'x'))",
        "INSERT INTO acl_checks (repository_id, evidence_id, acl_version, acl_checked_at, sensitivity) \
         VALUES ($1, $2, 'v2', now(), 'internal')",
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         VALUES ($1, 1, 'a', 'a', 'b', 'b', 'calls', 'x', 1, 1, 'r', 'resolved', 1, $2)",
    ];
    for sql in statements {
        let error = sqlx::query(sql)
            .bind(two)
            .bind(&id)
            .execute(&db.owner)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some("23503"), "{sql}: {error}");
    }
    // The same rows with the right repository are accepted.
    for sql in statements {
        sqlx::query(sql)
            .bind(one)
            .bind(&id)
            .execute(&db.owner)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.finish().await;
}
