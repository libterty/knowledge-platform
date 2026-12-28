#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The snapshot tables of migration 0005 as real logins see them: generations, the state machine,
//! the build job in the outbox, the identity of a relation and the operator client. The data is
//! synthetic.

mod common;
use common::{TestDb, sqlstate};
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{Connection, PgPool};
use std::str::FromStr;

const DENIED: &str = "42501";
const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    db: TestDb,
    repository: i64,
    binding: i64,
    other_repository: i64,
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
    let other_repository = db
        .repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
        .await;
    Fixture {
        db,
        repository,
        binding,
        other_repository,
    }
}

/// Creates a snapshot the way the rebuild endpoint does, as `kb_api`, and returns its generation.
async fn new_snapshot(pool: &PgPool, repository: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, $2) RETURNING generation",
    )
    .bind(repository)
    .bind(SHA)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn state_of(db: &TestDb, repository: i64, generation: i64) -> String {
    sqlx::query_scalar("SELECT state FROM snapshots WHERE repository_id = $1 AND generation = $2")
        .bind(repository)
        .bind(generation)
        .fetch_one(&db.owner)
        .await
        .unwrap()
}

async fn set_state(
    pool: &PgPool,
    repository: i64,
    generation: i64,
    state: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query("UPDATE snapshots SET state = $3 WHERE repository_id = $1 AND generation = $2")
        .bind(repository)
        .bind(generation)
        .bind(state)
        .execute(pool)
        .await
        .map(|done| done.rows_affected())
}

async fn expect_sqlstate<T: std::fmt::Debug>(
    result: Result<T, sqlx::Error>,
    code: &str,
    what: &str,
) {
    let error = result.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(code), "{what}: {error}");
}

// ---- snapshots ----

#[tokio::test]
async fn a_snapshot_starts_building_with_a_generation_and_a_cutoff_chosen_by_the_database() {
    let f = fixture().await;
    let generation = new_snapshot(&f.db.api, f.repository).await;
    assert_eq!(generation, 1);
    let (state, index_version, whole_second, published): (String, String, bool, Option<i64>) =
        sqlx::query_as(
            "SELECT state, index_version, cutoff_at = date_trunc('second', cutoff_at) AND cutoff_at <= now(), \
                    extract(epoch FROM published_at)::bigint FROM snapshots",
        )
        .fetch_one(&f.db.owner)
        .await
        .unwrap();
    assert_eq!(state, "building");
    assert_eq!(index_version, "pg-simple-v1");
    assert!(whole_second);
    assert_eq!(published, None);
    f.db.finish().await;
}

#[tokio::test]
async fn generations_are_consecutive_per_repository_and_never_chosen_by_the_caller() {
    let f = fixture().await;
    assert_eq!(new_snapshot(&f.db.api, f.repository).await, 1);
    assert_eq!(new_snapshot(&f.db.api, f.repository).await, 2);
    assert_eq!(new_snapshot(&f.db.api, f.other_repository).await, 1);
    let last: i64 =
        sqlx::query_scalar("SELECT last_generation FROM repositories WHERE repository_id = $1")
            .bind(f.repository)
            .fetch_one(&f.db.owner)
            .await
            .unwrap();
    assert_eq!(last, 2);

    // The owner may name a generation too, and the trigger overrides it.
    let chosen: i64 = sqlx::query_scalar(
        "INSERT INTO snapshots (repository_id, generation, git_sha) VALUES ($1, 99, $2) RETURNING generation",
    )
    .bind(f.repository)
    .bind(SHA)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(chosen, 3);
    // kb_api has no privilege on the column at all.
    expect_sqlstate(
        sqlx::query(
            "INSERT INTO snapshots (repository_id, generation, git_sha) VALUES ($1, 99, $2)",
        )
        .bind(f.repository)
        .bind(SHA)
        .execute(&f.db.api)
        .await,
        DENIED,
        "generation",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn a_rolled_back_snapshot_leaves_no_gap() {
    let f = fixture().await;
    let mut tx = f.db.api.begin().await.unwrap();
    let inside: i64 = sqlx::query_scalar(
        "INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, $2) RETURNING generation",
    )
    .bind(f.repository)
    .bind(SHA)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(inside, 1);
    tx.rollback().await.unwrap();
    assert_eq!(new_snapshot(&f.db.api, f.repository).await, 1);
    f.db.finish().await;
}

#[tokio::test]
async fn concurrent_snapshots_of_one_repository_get_distinct_consecutive_generations() {
    let f = fixture().await;
    let pool = f.db.api_pool(8);
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let pool = pool.clone();
            let repository = f.repository;
            tokio::spawn(async move { new_snapshot(&pool, repository).await })
        })
        .collect();
    let mut generations = Vec::new();
    for task in tasks {
        generations.push(task.await.unwrap());
    }
    generations.sort_unstable();
    assert_eq!(generations, (1..=8).collect::<Vec<i64>>());
    pool.close().await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_chooses_only_the_repository_the_revision_and_the_requested_binding() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO snapshots (repository_id, git_sha, requested_binding) VALUES ($1, $2, 'tracker-east')",
    )
    .bind(f.repository)
    .bind(SHA)
    .execute(&f.db.api)
    .await
    .unwrap();
    for column in [
        "state = 'ready'",
        "cutoff_at = now() - interval '1 day'",
        "created_at = now() - interval '1 day'",
        "published_at = now()",
        "index_version = 'other'",
    ] {
        let (name, value) = column.split_once(" = ").unwrap();
        let sql = format!(
            "INSERT INTO snapshots (repository_id, git_sha, {name}) VALUES ({}, '{SHA}', {value})",
            f.repository
        );
        expect_sqlstate(
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&f.db.api)
                .await,
            DENIED,
            name,
        )
        .await;
    }
    f.db.finish().await;
}

#[tokio::test]
async fn a_snapshot_names_a_commit_style_revision_and_a_real_binding_key() {
    let f = fixture().await;
    for bad in [
        "main",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        &SHA[..39],
        "",
    ] {
        expect_sqlstate(
            sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, $2)")
                .bind(f.repository)
                .bind(bad)
                .execute(&f.db.api)
                .await,
            CHECK_VIOLATION,
            bad,
        )
        .await;
    }
    let sha64 = "0123456789abcdef".repeat(4);
    sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, $2)")
        .bind(f.repository)
        .bind(sha64)
        .execute(&f.db.api)
        .await
        .unwrap();
    expect_sqlstate(
        sqlx::query(
            "INSERT INTO snapshots (repository_id, git_sha, requested_binding) VALUES ($1, $2, '')",
        )
        .bind(f.repository)
        .bind(SHA)
        .execute(&f.db.api)
        .await,
        CHECK_VIOLATION,
        "empty binding",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn only_the_worker_publishes_and_only_the_owner_fences_and_purges() {
    let f = fixture().await;
    let g = new_snapshot(&f.db.api, f.repository).await;

    // kb_api reads snapshots and changes none of them.
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM snapshots")
        .fetch_one(&f.db.api)
        .await
        .unwrap();
    expect_sqlstate(
        set_state(&f.db.api, f.repository, g, "ready").await,
        DENIED,
        "api update",
    )
    .await;
    expect_sqlstate(
        sqlx::query("DELETE FROM snapshots")
            .execute(&f.db.api)
            .await,
        DENIED,
        "api delete",
    )
    .await;

    // Building becomes ready only by the worker. The owner can fence it (see
    // `the_owner_can_fence_a_building_snapshot_that_never_finishes`) but not purge it.
    for to in ["fenced", "purged"] {
        expect_sqlstate(
            set_state(&f.db.worker, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    expect_sqlstate(
        set_state(&f.db.owner, f.repository, g, "ready").await,
        DENIED,
        "owner publish",
    )
    .await;
    expect_sqlstate(
        set_state(&f.db.owner, f.repository, g, "purged").await,
        DENIED,
        "owner purge of a building snapshot",
    )
    .await;
    assert_eq!(state_of(&f.db, f.repository, g).await, "building");

    assert_eq!(
        set_state(&f.db.worker, f.repository, g, "ready")
            .await
            .unwrap(),
        1
    );
    assert_eq!(state_of(&f.db, f.repository, g).await, "ready");
    let published_now: bool = sqlx::query_scalar(
        "SELECT published_at = date_trunc('second', published_at) AND published_at <= now() \
         FROM snapshots WHERE generation = $1",
    )
    .bind(g)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(published_now, "the database stamps the publication time");

    // Ready can only be fenced, by the owner.
    for to in ["fenced", "purged", "building"] {
        expect_sqlstate(
            set_state(&f.db.worker, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    for to in ["purged", "building"] {
        expect_sqlstate(
            set_state(&f.db.owner, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    assert_eq!(
        set_state(&f.db.owner, f.repository, g, "fenced")
            .await
            .unwrap(),
        1
    );

    // Fenced can only be purged, by the owner.
    for to in ["ready", "building"] {
        expect_sqlstate(
            set_state(&f.db.owner, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    expect_sqlstate(
        set_state(&f.db.worker, f.repository, g, "purged").await,
        DENIED,
        "worker purge",
    )
    .await;
    assert_eq!(
        set_state(&f.db.owner, f.repository, g, "purged")
            .await
            .unwrap(),
        1
    );

    // Purged is final.
    for to in ["ready", "building", "fenced"] {
        expect_sqlstate(
            set_state(&f.db.owner, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    f.db.finish().await;
}

#[tokio::test]
async fn the_owner_can_fence_a_building_snapshot_that_never_finishes() {
    let f = fixture().await;
    let g = new_snapshot(&f.db.api, f.repository).await;
    for (pool, who) in [(&f.db.api, "api"), (&f.db.worker, "worker")] {
        expect_sqlstate(
            set_state(pool, f.repository, g, "fenced").await,
            DENIED,
            who,
        )
        .await;
    }
    assert_eq!(
        set_state(&f.db.owner, f.repository, g, "fenced")
            .await
            .unwrap(),
        1
    );
    assert_eq!(state_of(&f.db, f.repository, g).await, "fenced");
    // It never was published, and the record says so.
    let published: Option<i64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM published_at)::bigint FROM snapshots WHERE generation = $1",
    )
    .bind(g)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(published, None);
    // Fenced is fenced: the worker can not publish it any more, and the owner can purge it.
    expect_sqlstate(
        set_state(&f.db.worker, f.repository, g, "ready").await,
        DENIED,
        "publish after fence",
    )
    .await;
    assert_eq!(
        set_state(&f.db.owner, f.repository, g, "purged")
            .await
            .unwrap(),
        1
    );
    f.db.finish().await;
}

/// A connection URL for the PostgreSQL superuser, as `db_migrate` does it. `None` when it cannot
/// connect (and `CI` is not set).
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
            eprintln!("SKIPPED: no superuser connection ({error}).");
            None
        }
    }
}

/// A connection acting as a new role that is a member of `parent`, so `current_user` is the member
/// and not the parent. Returns the role name too, for [`drop_member`].
async fn member_of(
    superuser: &PgConnectOptions,
    db: &TestDb,
    parent: &str,
) -> (PgConnection, String) {
    let suffix: String = sqlx::query_scalar("SELECT replace(gen_random_uuid()::text, '-', '')")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    let role = format!("kbt_{suffix}");
    let mut conn = PgConnection::connect_with(&superuser.clone())
        .await
        .unwrap();
    // The role name is generated above from hex digits and `parent` is a literal of the test, so
    // both are safe to place in DDL.
    for ddl in [
        format!("CREATE ROLE {role} NOLOGIN IN ROLE {parent}"),
        format!("SET ROLE {role}"),
        format!("SET search_path = {}", db.schema),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    (conn, role)
}

async fn drop_member(mut conn: PgConnection, role: &str) {
    sqlx::query("RESET ROLE").execute(&mut conn).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE {role}")))
        .execute(&mut conn)
        .await
        .unwrap();
}

async fn set_state_on(
    conn: &mut PgConnection,
    repository: i64,
    generation: i64,
    state: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query("UPDATE snapshots SET state = $3 WHERE repository_id = $1 AND generation = $2")
        .bind(repository)
        .bind(generation)
        .bind(state)
        .execute(conn)
        .await
        .map(|done| done.rows_affected())
}

#[tokio::test]
async fn a_login_that_is_a_member_of_a_role_is_judged_by_that_role() {
    let f = fixture().await;
    let Some(superuser) = superuser_options().await else {
        f.db.finish().await;
        return;
    };
    let g = new_snapshot(&f.db.api, f.repository).await;

    // A member of kb_worker publishes, and still can not fence or purge.
    let (mut worker, worker_role) = member_of(&superuser, &f.db, "kb_worker").await;
    assert_eq!(
        set_state_on(&mut worker, f.repository, g, "ready")
            .await
            .unwrap(),
        1,
        "a member of kb_worker publishes"
    );
    for to in ["fenced", "purged"] {
        expect_sqlstate(
            set_state_on(&mut worker, f.repository, g, to).await,
            DENIED,
            to,
        )
        .await;
    }
    assert_eq!(state_of(&f.db, f.repository, g).await, "ready");

    // A member of kb_owner fences and purges, and does not publish.
    let (mut owner, owner_role) = member_of(&superuser, &f.db, "kb_owner").await;
    let other = new_snapshot(&f.db.api, f.repository).await;
    expect_sqlstate(
        set_state_on(&mut owner, f.repository, other, "ready").await,
        DENIED,
        "owner member publish",
    )
    .await;
    for to in ["fenced", "purged"] {
        assert_eq!(
            set_state_on(&mut owner, f.repository, g, to).await.unwrap(),
            1,
            "a member of kb_owner moves it to {to}"
        );
    }
    drop_member(worker, &worker_role).await;
    drop_member(owner, &owner_role).await;
    f.db.finish().await;
}

#[tokio::test]
async fn what_a_snapshot_is_built_from_never_changes_and_a_snapshot_is_never_deleted() {
    let f = fixture().await;
    let g = new_snapshot(&f.db.api, f.repository).await;
    for sql in [
        "UPDATE snapshots SET git_sha = repeat('b', 40)",
        "UPDATE snapshots SET cutoff_at = cutoff_at - interval '1 day'",
        "UPDATE snapshots SET generation = 7",
        "UPDATE snapshots SET repository_id = repository_id + 1000",
        "UPDATE snapshots SET index_version = 'other'",
        "UPDATE snapshots SET created_at = created_at - interval '1 day'",
        "UPDATE snapshots SET requested_binding = 'other'",
    ] {
        expect_sqlstate(sqlx::query(sql).execute(&f.db.owner).await, DENIED, sql).await;
    }
    // The worker has no privilege on those columns at all.
    expect_sqlstate(
        sqlx::query("UPDATE snapshots SET git_sha = repeat('b', 40)")
            .execute(&f.db.worker)
            .await,
        DENIED,
        "worker git_sha",
    )
    .await;
    expect_sqlstate(
        sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES (1, repeat('a', 40))")
            .execute(&f.db.worker)
            .await,
        DENIED,
        "worker insert",
    )
    .await;
    // Not even the owner removes one.
    expect_sqlstate(
        sqlx::query("DELETE FROM snapshots")
            .execute(&f.db.owner)
            .await,
        DENIED,
        "delete",
    )
    .await;
    expect_sqlstate(
        sqlx::query("TRUNCATE snapshots CASCADE")
            .execute(&f.db.owner)
            .await,
        DENIED,
        "truncate",
    )
    .await;
    assert_eq!(state_of(&f.db, f.repository, g).await, "building");
    f.db.finish().await;
}

#[tokio::test]
async fn the_generation_counter_of_a_repository_moves_only_with_a_new_snapshot() {
    let f = fixture().await;
    for sql in [
        "UPDATE repositories SET last_generation = 5",
        "UPDATE repositories SET last_generation = last_generation + 1",
    ] {
        expect_sqlstate(sqlx::query(sql).execute(&f.db.owner).await, DENIED, sql).await;
    }
    // Other columns of the repository stay editable, and the counter stays where it was.
    sqlx::query("UPDATE repositories SET display_name = 'renamed'")
        .execute(&f.db.owner)
        .await
        .unwrap();
    expect_sqlstate(
        sqlx::query("UPDATE repositories SET last_generation = 1")
            .execute(&f.db.api)
            .await,
        DENIED,
        "api",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn a_migrated_repository_continues_after_the_relations_it_already_has() {
    let db = TestDb::migrated_before(5).await;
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
    let evidence = db.put_evidence(binding, "42", "body").await;
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         VALUES ($1, 3, 'issue', '42', 'symbol', 's', 'mentions', 'a.rs', 1, 2, 'r', 'resolved', 1, $2)",
    )
    .bind(repository)
    .bind(&evidence)
    .execute(&db.owner)
    .await
    .unwrap();
    kb_service::db::migrate(&db.owner).await.unwrap();
    let (last, hashed): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT last_generation FROM repositories), (SELECT count(*) FROM relations WHERE length(identity_sha256) = 32)",
    )
    .fetch_one(&db.owner)
    .await
    .unwrap();
    assert_eq!(last, 3);
    assert_eq!(hashed, 1, "an existing relation gets its identity");
    assert_eq!(new_snapshot(&db.api, repository).await, 4);
    db.finish().await;
}

// ---- claim sets ----

#[tokio::test]
async fn a_claim_set_is_stamped_by_the_database_and_the_api_cannot_choose_the_time() {
    let f = fixture().await;
    let evidence = f.db.put_evidence(f.binding, "42", "body").await;
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(&evidence)
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap();
    let whole_second: bool = sqlx::query_scalar(
        "SELECT recorded_at = date_trunc('second', recorded_at) AND recorded_at <= now() FROM claim_sets",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(whole_second);
    expect_sqlstate(
        sqlx::query(
            "INSERT INTO claim_sets (evidence_id, repository_id, claim_set, recorded_at) \
             VALUES ($1, $2, 2, now() - interval '1 day')",
        )
        .bind(&evidence)
        .bind(f.repository)
        .execute(&f.db.api)
        .await,
        DENIED,
        "recorded_at",
    )
    .await;
    f.db.finish().await;
}

// ---- the build job in the outbox ----

#[tokio::test]
async fn a_build_job_names_a_generation_and_the_other_jobs_name_evidence() {
    let f = fixture().await;
    let evidence = f.db.put_evidence(f.binding, "42", "body").await;
    let g = new_snapshot(&f.db.api, f.repository).await;

    sqlx::query(
        "INSERT INTO outbox (repository_id, kind, generation) VALUES ($1, 'build_snapshot', $2)",
    )
    .bind(f.repository)
    .bind(g)
    .execute(&f.db.api)
    .await
    .unwrap();
    let both = sqlx::query(
        "INSERT INTO outbox (repository_id, kind, evidence_id, generation) VALUES ($1, 'build_snapshot', $2, $3)",
    )
    .bind(f.repository)
    .bind(&evidence)
    .bind(g)
    .execute(&f.db.api)
    .await;
    expect_sqlstate(both, CHECK_VIOLATION, "build job with evidence").await;
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind) VALUES ($1, 'build_snapshot')")
            .bind(f.repository)
            .execute(&f.db.api)
            .await,
        CHECK_VIOLATION,
        "build job with nothing",
    )
    .await;
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id, generation) VALUES ($1, 'index', $2, $3)")
            .bind(f.repository)
            .bind(&evidence)
            .bind(g)
            .execute(&f.db.api)
            .await,
        CHECK_VIOLATION,
        "index job with a generation",
    )
    .await;
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind) VALUES ($1, 'index')")
            .bind(f.repository)
            .execute(&f.db.api)
            .await,
        CHECK_VIOLATION,
        "index job with nothing",
    )
    .await;
    // One build job per generation.
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind, generation) VALUES ($1, 'build_snapshot', $2)")
            .bind(f.repository)
            .bind(g)
            .execute(&f.db.api)
            .await,
        UNIQUE_VIOLATION,
        "second build job",
    )
    .await;
    // The generation exists, in that repository.
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind, generation) VALUES ($1, 'build_snapshot', 99)")
            .bind(f.repository)
            .execute(&f.db.api)
            .await,
        FOREIGN_KEY_VIOLATION,
        "unknown generation",
    )
    .await;
    expect_sqlstate(
        sqlx::query("INSERT INTO outbox (repository_id, kind, generation) VALUES ($1, 'build_snapshot', $2)")
            .bind(f.other_repository)
            .bind(g)
            .execute(&f.db.api)
            .await,
        FOREIGN_KEY_VIOLATION,
        "generation of another repository",
    )
    .await;
    // The old rules stand: one index job per piece of evidence, and the worker cannot move a job.
    sqlx::query("INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, 'index', $2)")
        .bind(f.repository)
        .bind(&evidence)
        .execute(&f.db.api)
        .await
        .unwrap();
    expect_sqlstate(
        sqlx::query(
            "INSERT INTO outbox (repository_id, kind, evidence_id) VALUES ($1, 'index', $2)",
        )
        .bind(f.repository)
        .bind(&evidence)
        .execute(&f.db.api)
        .await,
        UNIQUE_VIOLATION,
        "second index job",
    )
    .await;
    expect_sqlstate(
        sqlx::query("UPDATE outbox SET generation = generation")
            .execute(&f.db.worker)
            .await,
        DENIED,
        "worker generation",
    )
    .await;
    f.db.finish().await;
}

// ---- relations ----

async fn relation(
    pool: &PgPool,
    repository: i64,
    generation: i64,
    parts: (&str, &str, &str, &str),
    location: Option<(&str, i32, i32, &str)>,
    evidence: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
             path, line_start, line_end, revision, resolution, confidence, evidence_id) \
         VALUES ($1, $2, $3, $4, $5, $6, 'mentions', $7, $8, $9, $10, 'resolved', 1, $11)",
    )
    .bind(repository)
    .bind(generation)
    .bind(parts.0)
    .bind(parts.1)
    .bind(parts.2)
    .bind(parts.3)
    .bind(location.map(|l| l.0))
    .bind(location.map(|l| l.1))
    .bind(location.map(|l| l.2))
    .bind(location.map(|l| l.3))
    .bind(evidence)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

#[tokio::test]
async fn a_relation_has_the_identity_of_its_columns_and_not_of_how_they_are_cut() {
    let f = fixture().await;
    let e = f.db.put_evidence(f.binding, "42", "body").await;
    let r = f.repository;
    let at = Some(("a.rs", 1, 2, "rev"));
    relation(&f.db.owner, r, 1, ("issue", "ab", "symbol", "c"), at, &e)
        .await
        .unwrap();
    // The same text cut at another place is another edge: the identity is length-prefixed.
    relation(&f.db.owner, r, 1, ("issue", "a", "symbol", "bc"), at, &e)
        .await
        .unwrap();
    relation(&f.db.owner, r, 1, ("issuea", "b", "symbol", "c"), at, &e)
        .await
        .unwrap();
    // The same edge twice is one.
    expect_sqlstate(
        relation(&f.db.owner, r, 1, ("issue", "ab", "symbol", "c"), at, &e).await,
        UNIQUE_VIOLATION,
        "duplicate",
    )
    .await;
    // In another generation, at another place or for other evidence it is another edge.
    relation(&f.db.owner, r, 2, ("issue", "ab", "symbol", "c"), at, &e)
        .await
        .unwrap();
    relation(
        &f.db.owner,
        r,
        1,
        ("issue", "ab", "symbol", "c"),
        Some(("a.rs", 1, 3, "rev")),
        &e,
    )
    .await
    .unwrap();
    let other = f.db.put_evidence(f.binding, "43", "body").await;
    relation(
        &f.db.owner,
        r,
        1,
        ("issue", "ab", "symbol", "c"),
        at,
        &other,
    )
    .await
    .unwrap();
    // A backslash and a multi-byte character are part of the identity like any other character.
    relation(&f.db.owner, r, 1, ("issue", "a\\", "symbol", "\\"), at, &e)
        .await
        .unwrap();
    relation(&f.db.owner, r, 1, ("issue", "a", "symbol", "\\\\"), at, &e)
        .await
        .unwrap();
    relation(&f.db.owner, r, 1, ("issue", "訂單", "symbol", "😀"), at, &e)
        .await
        .unwrap();
    expect_sqlstate(
        relation(&f.db.owner, r, 1, ("issue", "訂單", "symbol", "😀"), at, &e).await,
        UNIQUE_VIOLATION,
        "duplicate multi-byte",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn an_edge_without_a_location_is_one_row_and_differs_from_an_empty_location() {
    let f = fixture().await;
    let e = f.db.put_evidence(f.binding, "42", "body").await;
    let r = f.repository;
    relation(&f.db.owner, r, 1, ("issue", "42", "issue", "43"), None, &e)
        .await
        .unwrap();
    expect_sqlstate(
        relation(&f.db.owner, r, 1, ("issue", "42", "issue", "43"), None, &e).await,
        UNIQUE_VIOLATION,
        "two edges without a location",
    )
    .await;
    relation(
        &f.db.owner,
        r,
        1,
        ("issue", "42", "issue", "43"),
        Some(("", 1, 1, "x")),
        &e,
    )
    .await
    .unwrap();
    // A location is all or nothing.
    for sql in [
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'b', 'c', 'd', 'x', 'p', NULL, NULL, NULL, 'resolved', 1, evidence_id FROM evidence",
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'b', 'c', 'd', 'x', NULL, 1, 1, 'r', 'resolved', 1, evidence_id FROM evidence",
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, path, \
         line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'a', 'b', 'c', 'd', 'x', 'p', 1, 1, NULL, 'resolved', 1, evidence_id FROM evidence",
    ] {
        expect_sqlstate(
            sqlx::query(sql).execute(&f.db.owner).await,
            CHECK_VIOLATION,
            sql,
        )
        .await;
    }
    f.db.finish().await;
}

#[tokio::test]
async fn the_worker_writes_relations_and_the_identity_is_computed_by_the_database() {
    let f = fixture().await;
    let e = f.db.put_evidence(f.binding, "42", "body").await;
    relation(
        &f.db.worker,
        f.repository,
        1,
        ("issue", "42", "symbol", "s"),
        None,
        &e,
    )
    .await
    .unwrap();
    expect_sqlstate(
        sqlx::query("UPDATE relations SET identity_sha256 = '\\x00'")
            .execute(&f.db.owner)
            .await,
        "428C9",
        "generated column",
    )
    .await;
    f.db.finish().await;
}

#[tokio::test]
async fn a_relation_end_of_one_hundred_kilobytes_of_incompressible_text_is_stored() {
    let f = fixture().await;
    let e = f.db.put_evidence(f.binding, "42", "body").await;
    // sha256 chains: no repetition for the database to compress away.
    let long: String = sqlx::query_scalar(
        "SELECT string_agg(encode(sha256(g::text::bytea), 'hex'), '') FROM generate_series(1, 1600) g",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(long.len() >= 100_000);
    relation(
        &f.db.worker,
        f.repository,
        1,
        ("issue", "42", "symbol", &long),
        None,
        &e,
    )
    .await
    .unwrap();
    relation(
        &f.db.worker,
        f.repository,
        1,
        ("symbol", &long, "issue", "42"),
        None,
        &e,
    )
    .await
    .unwrap();
    f.db.finish().await;
}

// ---- the operator client ----

#[tokio::test]
async fn an_operator_client_is_bound_to_a_repository_and_the_old_kinds_still_work() {
    let f = fixture().await;
    let (_, hash) = common::random_token_hash(&f.db.owner).await;
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) VALUES ('tenant-a', 'operator', $1, $2)")
        .bind(f.repository)
        .bind(hash)
        .execute(&f.db.owner)
        .await
        .unwrap();
    let (_, hash) = common::random_token_hash(&f.db.owner).await;
    expect_sqlstate(
        sqlx::query("INSERT INTO api_clients (tenant_key, kind, binding_id, token_sha256) VALUES ('tenant-a', 'operator', $1, $2)")
            .bind(f.binding)
            .bind(hash)
            .execute(&f.db.owner)
            .await,
        CHECK_VIOLATION,
        "operator without a repository",
    )
    .await;
    f.db.reader("tenant-a", f.repository, &["review"], &["self"])
        .await;
    f.db.policy("tenant-a", f.repository).await;
    f.db.connector("tenant-a", f.binding).await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_functions_of_this_migration_pin_their_search_path_and_are_not_callable_by_public() {
    let f = fixture().await;
    /// name, definer, immutable, config, public, kb_api, kb_worker
    type FunctionRow = (String, bool, bool, Vec<String>, bool, bool, bool);
    let rows: Vec<FunctionRow> = sqlx::query_as(
        "SELECT p.proname::text, p.prosecdef, p.provolatile = 'i', coalesce(p.proconfig, '{}'), \
                EXISTS (SELECT 1 FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a \
                        WHERE a.grantee = 0), \
                has_function_privilege('kb_api', p.oid, 'EXECUTE'), \
                has_function_privilege('kb_worker', p.oid, 'EXECUTE') \
         FROM pg_proc p WHERE p.pronamespace = current_schema()::regnamespace \
           AND p.proname IN ('snapshots_take_generation', 'repositories_keep_generation', \
                             'snapshots_keep_lifecycle', 'relation_identity_part') ORDER BY 1",
    )
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "relation_identity_part",
            "repositories_keep_generation",
            "snapshots_keep_lifecycle",
            "snapshots_take_generation"
        ]
    );
    for (name, definer, immutable, config, public, api, worker) in &rows {
        assert!(!public && !api, "{name} is callable by PUBLIC or kb_api");
        assert!(
            config.iter().any(|c| c.starts_with("search_path=")),
            "{name} has no pinned search_path: {config:?}"
        );
        // Only the generation counter runs with its owner's rights; only the identity function is
        // pure, and the worker evaluates it when it inserts a relation.
        assert_eq!(*definer, name == "snapshots_take_generation", "{name}");
        assert_eq!(*immutable, name == "relation_identity_part", "{name}");
        assert_eq!(*worker, name == "relation_identity_part", "{name}");
    }
    f.db.finish().await;
}
