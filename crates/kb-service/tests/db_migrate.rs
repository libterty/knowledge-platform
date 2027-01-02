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
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Connection, PgConnection};
use std::str::FromStr;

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
            "acl_state",
            "api_clients",
            "claim_sets",
            "evidence",
            "evidence_basis",
            "evidence_search",
            "outbox",
            "relation_candidates",
            "relations",
            "repositories",
            "revocations",
            "revoked_evidence",
            "service_state",
            "snapshot_sources",
            "snapshots",
            "source_bindings",
            "sync_cursors"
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
    assert_eq!(before.len(), kb_service::db::MIGRATOR.iter().count());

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

/// A connection URL for the PostgreSQL superuser: `KB_SUPERUSER_DATABASE_URL`, or the owner's URL
/// with the user `postgres` (the local and CI databases trust it). `None` when it cannot connect.
async fn superuser_options() -> Option<PgConnectOptions> {
    let options = match std::env::var("KB_SUPERUSER_DATABASE_URL") {
        Ok(url) => PgConnectOptions::from_str(&url).unwrap(),
        Err(_) => PgConnectOptions::from_str(&std::env::var("KB_OWNER_DATABASE_URL").unwrap())
            .unwrap()
            .username("postgres"),
    };
    match PgConnection::connect_with(&options).await {
        Ok(_) => Some(options),
        Err(error) => {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must be able to run the superuser test: {error}"
            );
            eprintln!(
                "SKIPPED: no superuser connection ({error}). Set KB_SUPERUSER_DATABASE_URL to run this test."
            );
            None
        }
    }
}

/// A database of its own, owned by kb_owner. `public` schema privileges belong to the whole database,
/// so a test that changes them must not do it in the shared `kb` database: the migrations of the
/// other tests running at the same time would see it.
struct TempDatabase {
    _one_at_a_time: tokio::sync::MutexGuard<'static, ()>,
    name: String,
    admin: PgConnection,
    superuser: PgConnectOptions,
}

impl TempDatabase {
    async fn create(superuser: &PgConnectOptions) -> Self {
        // CREATE DATABASE copies template1 and wants nobody else using it, so creating two at once can fail.
        static CREATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let guard = CREATING.lock().await;
        let name = format!("kb_t_{}", uuid_hex());
        let mut admin = PgConnection::connect_with(&superuser.clone().database("postgres"))
            .await
            .unwrap();
        // The name is generated above from hex digits, so it is safe to place in DDL.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {name} OWNER kb_owner"
        )))
        .execute(&mut admin)
        .await
        .unwrap();
        Self {
            _one_at_a_time: guard,
            name,
            admin,
            superuser: superuser.clone(),
        }
    }

    async fn as_superuser(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.superuser.clone().database(&self.name)).await
    }

    async fn as_owner(&self) -> Result<PgPool, sqlx::Error> {
        let owner = PgConnectOptions::from_str(&std::env::var("KB_OWNER_DATABASE_URL").unwrap())
            .unwrap()
            .database(&self.name);
        PgPoolOptions::new()
            .max_connections(1)
            .connect_with(owner)
            .await
    }

    async fn drop_database(mut self) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE {} WITH (FORCE)",
            self.name
        )))
        .execute(&mut self.admin)
        .await
        .unwrap();
    }
}

/// PostgreSQL 14 and older let every role create objects in `public`. Put that back, then migrate:
/// the migration must close `public` itself.
#[tokio::test]
async fn the_migration_does_not_rely_on_the_postgresql_default_for_the_public_schema() {
    let Some(superuser) = superuser_options().await else {
        return;
    };
    let database = TempDatabase::create(&superuser).await;

    let outcome = async {
        let pool = database.as_owner().await?;
        sqlx::query("GRANT CREATE ON SCHEMA public TO PUBLIC")
            .execute(&pool)
            .await?;
        kb_service::db::migrate(&pool).await.unwrap();
        let mut closed = Vec::new();
        for role in ["kb_api", "kb_worker"] {
            let can_create: bool =
                sqlx::query_scalar("SELECT has_schema_privilege($1, 'public', 'CREATE')")
                    .bind(role)
                    .fetch_one(&pool)
                    .await?;
            closed.push((role, can_create));
        }
        pool.close().await;
        Ok::<_, sqlx::Error>(closed)
    }
    .await;

    database.drop_database().await;
    for (role, can_create) in outcome.unwrap() {
        assert!(!can_create, "{role} can create objects in public");
    }
}

/// A database where a superuser owns `public` and PUBLIC may create in it, as on PostgreSQL 14 and
/// older. `REVOKE` by kb_owner then only warns. The migration must fail, and must pass once a
/// superuser has revoked.
/// The statements scripts/db/init-roles.sql runs after `\\connect kb`, without comments.
fn init_roles_statements_in_kb() -> Vec<String> {
    let script = include_str!("../../../scripts/db/init-roles.sql");
    let (_, in_kb) = script
        .split_once("\\connect kb")
        .expect("init-roles.sql connects to kb");
    let sql: String = in_kb
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let statements: Vec<String> = sql
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    assert!(
        !statements.is_empty(),
        "init-roles.sql has statements after \\connect kb"
    );
    statements
}

#[tokio::test]
async fn the_migration_fails_when_it_cannot_close_the_public_schema() {
    let Some(superuser) = superuser_options().await else {
        return;
    };
    let database = TempDatabase::create(&superuser).await;

    let outcome = async {
        let mut su = database.as_superuser().await?;
        for sql in [
            "ALTER SCHEMA public OWNER TO postgres",
            "GRANT CREATE ON SCHEMA public TO PUBLIC",
        ] {
            sqlx::query(sql).execute(&mut su).await?;
        }
        let pool = database.as_owner().await?;

        let refused = kb_service::db::migrate(&pool).await;
        let tables_after_refusal: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.tables WHERE table_name = 'repositories'",
        )
        .fetch_one(&pool)
        .await?;

        // The superuser closes it with exactly what scripts/db/init-roles.sql runs in the kb database,
        // so the documented fix is the one that is tested.
        for sql in init_roles_statements_in_kb() {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut su)
                .await?;
        }
        let accepted = kb_service::db::migrate(&pool).await;
        pool.close().await;
        su.close().await?;
        Ok::<_, sqlx::Error>((refused, tables_after_refusal, accepted))
    }
    .await;

    database.drop_database().await;

    let (refused, tables_after_refusal, accepted) = outcome.unwrap();
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("superuser must run REVOKE"), "{message}");
    assert_eq!(tables_after_refusal, 0, "the refused migration left tables");
    accepted.unwrap();
}

fn uuid_hex() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos:x}_{:x}", std::process::id())
}
