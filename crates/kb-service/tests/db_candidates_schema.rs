#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `relation_candidates`: the edges a connector sent with its evidence. Their grants, their
//! checks, the append-only guard and `purge_evidence`, as real logins see them. The data is
//! synthetic.

mod common;
use common::{TestDb, sqlstate};
use sqlx::PgPool;

const DENIED: &str = "42501";
const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY_VIOLATION: &str = "23503";

struct Fixture {
    db: TestDb,
    repository: i64,
    binding: i64,
    other_binding: i64,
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
    let other_binding = db
        .binding(
            other_repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    Fixture {
        db,
        repository,
        binding,
        other_binding,
    }
}

async fn denied(pool: &PgPool, sql: &'static str) {
    let error = sqlx::query(sql).execute(pool).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
}

const INSERT_SQL: &str = "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, \
     to_id, rel_type, path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
     VALUES ($1, 'symbol', 'a', 'symbol', $5, 'calls', 'x.rs', $2, $3, 'r', 'resolved', $4, $6, 1)";

/// Gives the evidence its claim set 1, as ingest does before it writes the set's candidates.
async fn claim_set(
    pool: &PgPool,
    repository: i64,
    evidence: &str,
    number: i32,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(evidence)
    .bind(repository)
    .bind(number)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|e| sqlstate(&e).unwrap_or_else(|| e.to_string()))
}

/// A candidate as `kb_api` writes it: lines, confidence and the target are the parameters.
async fn candidate(
    pool: &PgPool,
    repository: i64,
    evidence: &str,
    lines: (i32, i32),
    confidence: f64,
    to: &str,
) -> Result<(), String> {
    claim_set(pool, repository, evidence, 1).await?;
    sqlx::query(INSERT_SQL)
        .bind(repository)
        .bind(lines.0)
        .bind(lines.1)
        .bind(confidence)
        .bind(to)
        .bind(evidence)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| sqlstate(&e).unwrap_or_else(|| e.to_string()))
}

async fn add(f: &Fixture, evidence: &str) {
    candidate(&f.db.api, f.repository, evidence, (1, 2), 0.5, "b")
        .await
        .unwrap();
}

async fn count_for(db: &TestDb, evidence: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relation_candidates WHERE evidence_id = $1")
        .bind(evidence)
        .fetch_one(&db.owner)
        .await
        .unwrap()
}

async fn revoke(f: &Fixture, evidence: &str) {
    let revocation: i64 = sqlx::query_scalar(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'owner request (synthetic)', now()) RETURNING revocation_id",
    )
    .bind(f.repository)
    .bind(f.binding)
    .fetch_one(&f.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) VALUES ($1, $2, $3)",
    )
    .bind(evidence)
    .bind(f.repository)
    .bind(revocation)
    .execute(&f.db.api)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_candidate_has_the_columns_of_a_relation_but_no_generation() {
    let f = fixture().await;
    let columns = |table: &'static str| {
        let pool = f.db.owner.clone();
        async move {
            sqlx::query_as::<_, (String, String, String)>(
                "SELECT column_name::text, data_type::text, is_nullable::text \
                 FROM information_schema.columns WHERE table_schema = current_schema() \
                   AND table_name = $1 ORDER BY column_name",
            )
            .bind(table)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let relations: Vec<_> = columns("relations")
        .await
        .into_iter()
        .filter(|c| c.0 != "generation" && c.0 != "relation_pk")
        .collect();
    // The location of a claim about a non-code object is optional: its four columns may be NULL,
    // all four or none (see the next test).
    let candidates: Vec<_> = columns("relation_candidates")
        .await
        .into_iter()
        .filter(|c| c.0 != "candidate_pk" && c.0 != "claim_set")
        .map(|mut c| {
            if ["path", "line_start", "line_end", "revision"].contains(&c.0.as_str()) {
                c.2 = "NO".into();
            }
            c
        })
        .collect();
    assert!(!relations.is_empty());
    assert_eq!(candidates, relations);
    f.db.finish().await;
}

#[tokio::test]
async fn kb_api_appends_candidates_and_kb_worker_only_reads_them() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    add(&f, &id).await;
    let privileges = [
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
    ];
    let mut granted = Vec::new();
    for role in ["kb_api", "kb_worker", "public"] {
        for privilege in privileges {
            let sql = format!(
                "SELECT has_table_privilege('{role}', 'relation_candidates', '{privilege}')"
            );
            let on: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&f.db.owner)
                .await
                .unwrap();
            if on {
                granted.push(format!("{role} {privilege}"));
            }
        }
    }
    // A table-wide INSERT would let kb_api choose candidate_pk (checked below), so it is by column.
    assert_eq!(granted, ["kb_api SELECT", "kb_worker SELECT"]);
    // UPDATE has no column grant either.
    let update_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.column_privileges \
         WHERE table_name = 'relation_candidates' AND table_schema = current_schema() \
           AND grantee IN ('kb_api', 'kb_worker', 'PUBLIC') AND privilege_type IN ('UPDATE', 'REFERENCES')",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(update_columns, 0);

    denied(&f.db.api, "UPDATE relation_candidates SET confidence = 0").await;
    denied(&f.db.api, "DELETE FROM relation_candidates").await;
    denied(&f.db.api, "TRUNCATE relation_candidates").await;
    denied(
        &f.db.worker,
        "UPDATE relation_candidates SET confidence = 0",
    )
    .await;
    denied(&f.db.worker, "DELETE FROM relation_candidates").await;
    denied(
        &f.db.worker,
        "INSERT INTO relation_candidates (repository_id) VALUES (1)",
    )
    .await;
    // kb_api cannot choose the key: the column is GENERATED ALWAYS (the database refuses the
    // value first) and it has no INSERT privilege on it either.
    let error = sqlx::query(
        "INSERT INTO relation_candidates (candidate_pk, repository_id, from_kind, from_id, to_kind, \
         to_id, rel_type, path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
         VALUES (99, 1, 'a', 'a', 'a', 'a', 'a', 'a', 1, 1, 'a', 'resolved', 1, 'ev-x', 1)",
    )
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some("428C9"), "{error}");
    let key_privilege: bool = sqlx::query_scalar(
        "SELECT has_column_privilege('kb_api', 'relation_candidates', 'candidate_pk', 'INSERT')",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(!key_privilege);
    sqlx::query("SELECT count(*) FROM relation_candidates")
        .fetch_one(&f.db.worker)
        .await
        .unwrap();
    f.db.finish().await;
}

#[tokio::test]
async fn a_candidate_must_be_a_well_formed_edge_of_evidence_in_its_own_repository() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    let foreign = f.db.put_evidence(f.other_binding, "a", "a").await;
    let write = |lines: (i32, i32), confidence: f64| {
        let (pool, repository, id) = (f.db.api.clone(), f.repository, id.clone());
        async move { candidate(&pool, repository, &id, lines, confidence, "b").await }
    };
    assert_eq!(write((0, 1), 0.5).await.unwrap_err(), CHECK_VIOLATION);
    assert_eq!(write((5, 4), 0.5).await.unwrap_err(), CHECK_VIOLATION);
    assert_eq!(write((1, 1), 1.5).await.unwrap_err(), CHECK_VIOLATION);
    assert_eq!(write((1, 1), -0.1).await.unwrap_err(), CHECK_VIOLATION);
    write((1, 1), 0.0).await.unwrap();
    write((1, 1), 1.0).await.unwrap();
    // Evidence of another repository, or none: the foreign key pairs evidence and repository.
    assert_eq!(
        candidate(&f.db.api, f.repository, &foreign, (1, 1), 0.5, "b")
            .await
            .unwrap_err(),
        FOREIGN_KEY_VIOLATION
    );
    assert_eq!(
        candidate(&f.db.api, f.repository, "ev-nothing", (1, 1), 0.5, "b")
            .await
            .unwrap_err(),
        FOREIGN_KEY_VIOLATION
    );
    let bad_resolution = sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
         path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'a', 'a', 'a', 'a', 'a', 'a', 1, 1, 'r', 'guess', 1, $2, 1)",
    )
    .bind(f.repository)
    .bind(&id)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&bad_resolution).as_deref(), Some(CHECK_VIOLATION));
    f.db.finish().await;
}

#[tokio::test]
async fn the_location_of_a_candidate_is_all_there_or_all_absent() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    let nullable: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'relation_candidates' \
           AND is_nullable = 'YES' ORDER BY 1",
    )
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(nullable, ["line_end", "line_start", "path", "revision"]);
    claim_set(&f.db.api, f.repository, &id, 1).await.unwrap();
    let write = |path: Option<&'static str>,
                 start: Option<i32>,
                 end: Option<i32>,
                 rev: Option<&'static str>| {
        let (pool, repository, id) = (f.db.api.clone(), f.repository, id.clone());
        async move {
            sqlx::query(
                "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, \
                 rel_type, path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
                 VALUES ($1, 'a', 'a', 'a', 'a', 'a', $2, $3, $4, $5, 'inferred', 0.5, $6, 1)",
            )
            .bind(repository)
            .bind(path)
            .bind(start)
            .bind(end)
            .bind(rev)
            .bind(id)
            .execute(&pool)
            .await
            .map_err(|e| sqlstate(&e).unwrap_or_default())
        }
    };
    write(None, None, None, None).await.unwrap();
    write(Some("x.rs"), Some(1), Some(2), Some("r"))
        .await
        .unwrap();
    for (what, result) in [
        ("only a path", write(Some("x.rs"), None, None, None).await),
        ("no path", write(None, Some(1), Some(2), Some("r")).await),
        (
            "no end",
            write(Some("x.rs"), Some(1), None, Some("r")).await,
        ),
        (
            "no revision",
            write(Some("x.rs"), Some(1), Some(2), None).await,
        ),
        (
            "backwards",
            write(Some("x.rs"), Some(3), Some(2), Some("r")).await,
        ),
        (
            "line 0",
            write(Some("x.rs"), Some(0), Some(2), Some("r")).await,
        ),
    ] {
        assert_eq!(result.unwrap_err(), CHECK_VIOLATION, "{what}");
    }
    f.db.finish().await;
}

#[tokio::test]
async fn claim_sets_are_numbered_per_evidence_and_append_only() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    let other = f.db.put_evidence(f.binding, "b", "b").await;
    let foreign = f.db.put_evidence(f.other_binding, "a", "a").await;
    // kb_api appends a set; the same number twice for one evidence is refused, and so are
    // number 0, a set of unknown evidence and a set that names the wrong repository.
    claim_set(&f.db.api, f.repository, &id, 1).await.unwrap();
    claim_set(&f.db.api, f.repository, &id, 2).await.unwrap();
    claim_set(&f.db.api, f.repository, &other, 1).await.unwrap();
    let duplicate = sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 2)",
    )
    .bind(&id)
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&duplicate).as_deref(), Some("23505"));
    assert_eq!(
        claim_set(&f.db.api, f.repository, &id, 0)
            .await
            .unwrap_err(),
        CHECK_VIOLATION
    );
    assert_eq!(
        claim_set(&f.db.api, f.repository, "ev-none", 1)
            .await
            .unwrap_err(),
        FOREIGN_KEY_VIOLATION
    );
    assert_eq!(
        claim_set(&f.db.api, f.repository, &foreign, 1)
            .await
            .unwrap_err(),
        FOREIGN_KEY_VIOLATION
    );

    // A candidate belongs to a set of its own evidence: set 2 of `other` does not exist.
    let wrong_set = sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
         path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'a', 'a', 'a', 'a', 'a', 'a', 1, 1, 'r', 'resolved', 1, $2, 2)",
    )
    .bind(f.repository)
    .bind(&other)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&wrong_set).as_deref(), Some(FOREIGN_KEY_VIOLATION));

    // Privileges, per role and per privilege.
    let mut granted = Vec::new();
    for role in ["kb_api", "kb_worker", "public"] {
        for privilege in [
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
        ] {
            let sql = format!("SELECT has_table_privilege('{role}', 'claim_sets', '{privilege}')");
            let on: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&f.db.owner)
                .await
                .unwrap();
            if on {
                granted.push(format!("{role} {privilege}"));
            }
        }
    }
    assert_eq!(granted, ["kb_api SELECT", "kb_worker SELECT"]);
    denied(
        &f.db.api,
        "UPDATE claim_sets SET claim_set = claim_set + 10",
    )
    .await;
    denied(&f.db.api, "DELETE FROM claim_sets").await;
    denied(&f.db.worker, "DELETE FROM claim_sets").await;
    denied(
        &f.db.worker,
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ('x', 1, 1)",
    )
    .await;
    // The owner holds every privilege, so only the triggers stop it: a set is never changed,
    // and never deleted while its evidence is live.
    for sql in [
        "UPDATE claim_sets SET claim_set = claim_set + 10",
        "DELETE FROM claim_sets",
    ] {
        let error = sqlx::query(sql).execute(&f.db.owner).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
    }
    // A table other tables point at can not be truncated at all (0A000), trigger or not.
    let error = sqlx::query("TRUNCATE claim_sets")
        .execute(&f.db.owner)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some("0A000"), "{error}");
    f.db.finish().await;
}

#[tokio::test]
async fn the_newest_set_of_an_evidence_is_the_one_with_the_highest_number() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    for (number, target) in [(1, "old"), (2, "newer"), (3, "newest")] {
        claim_set(&f.db.api, f.repository, &id, number)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
             VALUES ($1, 'a', 'a', 'a', $2, 'a', 'resolved', 1, $3, $4)",
        )
        .bind(f.repository)
        .bind(target)
        .bind(&id)
        .bind(number)
        .execute(&f.db.api)
        .await
        .unwrap();
    }
    // The query a later materializer uses: the rows of the highest set of each evidence.
    let newest: Vec<String> = sqlx::query_scalar(
        "SELECT c.to_id FROM relation_candidates c \
         WHERE c.claim_set = (SELECT max(s.claim_set) FROM claim_sets s WHERE s.evidence_id = c.evidence_id)",
    )
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(newest, ["newest"]);
    f.db.finish().await;
}

#[tokio::test]
async fn a_target_in_another_repository_is_only_text() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "a", "a").await;
    let foreign = f.db.put_evidence(f.other_binding, "secret-node", "x").await;
    // The target names the other repository's evidence ID, and a node nobody has: both are stored
    // as they are, with nothing checked against any table.
    for to in [
        foreign.as_str(),
        "no-such-node",
        "other-repo/Billing.charge",
    ] {
        candidate(&f.db.api, f.repository, &id, (1, 1), 0.5, to)
            .await
            .unwrap();
    }
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT to_id FROM relation_candidates WHERE repository_id = $1 ORDER BY candidate_pk",
    )
    .bind(f.repository)
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(
        stored,
        [
            foreign.as_str(),
            "no-such-node",
            "other-repo/Billing.charge"
        ]
    );
    let constraints: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.constraint_column_usage u \
         JOIN information_schema.table_constraints c USING (constraint_name, constraint_schema) \
         WHERE c.table_name = 'relation_candidates' AND c.constraint_type = 'FOREIGN KEY' \
           AND c.constraint_schema = current_schema() AND u.table_name NOT IN ('evidence', 'claim_sets')",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(
        constraints, 0,
        "a foreign key reaches a table other than evidence"
    );
    f.db.finish().await;
}

#[tokio::test]
async fn candidates_are_append_only_for_every_role_the_owner_included_until_the_evidence_is_revoked()
 {
    let f = fixture().await;
    let live = f.db.put_evidence(f.binding, "live", "x").await;
    add(&f, &live).await;
    for sql in [
        "UPDATE relation_candidates SET confidence = 0",
        "UPDATE relation_candidates SET evidence_id = evidence_id",
        "DELETE FROM relation_candidates",
        "TRUNCATE relation_candidates",
    ] {
        // The owner holds every privilege, so only the trigger stops it.
        let error = sqlx::query(sql).execute(&f.db.owner).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
    }
    assert_eq!(count_for(&f.db, &live).await, 1);

    // Revoked evidence: its candidates may be deleted (that is what the purge does), and still
    // not changed or truncated.
    revoke(&f, &live).await;
    for sql in [
        "UPDATE relation_candidates SET confidence = 0",
        "TRUNCATE relation_candidates",
    ] {
        let error = sqlx::query(sql).execute(&f.db.owner).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
    }
    assert_eq!(count_for(&f.db, &live).await, 1);
    f.db.finish().await;
}

async fn purge(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT purge_evidence($1)")
        .bind(id)
        .fetch_one(pool)
        .await
}

#[tokio::test]
async fn the_purge_deletes_the_candidates_of_revoked_evidence_and_only_those() {
    let f = fixture().await;
    let gone = f.db.put_evidence(f.binding, "gone", "secret").await;
    let kept = f.db.put_evidence(f.binding, "kept", "other").await;
    let not_revoked_but_asked = f.db.put_evidence(f.binding, "asked", "asked").await;
    for id in [&gone, &kept, &not_revoked_but_asked] {
        add(&f, id).await;
        add(&f, id).await;
    }
    revoke(&f, &gone).await;
    // Candidates of revoked evidence are not read by anyone before the purge either, but they exist.
    assert_eq!(count_for(&f.db, &gone).await, 2);

    // Not revoked: nothing happens.
    assert!(!purge(&f.db.worker, &kept).await.unwrap());
    assert!(!purge(&f.db.worker, &not_revoked_but_asked).await.unwrap());
    assert_eq!(count_for(&f.db, &kept).await, 2);

    // A second set of the same evidence is deleted with the first.
    claim_set(&f.db.api, f.repository, &gone, 2).await.unwrap();
    assert!(purge(&f.db.worker, &gone).await.unwrap());
    assert_eq!(count_for(&f.db, &gone).await, 0);
    let sets = |id: String| {
        let pool = f.db.owner.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM claim_sets WHERE evidence_id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(sets(gone.clone()).await, 0);
    assert_eq!(sets(kept.clone()).await, 1);
    assert_eq!(count_for(&f.db, &kept).await, 2);
    assert_eq!(count_for(&f.db, &not_revoked_but_asked).await, 2);
    // Again: harmless.
    assert!(purge(&f.db.worker, &gone).await.unwrap());
    // kb_api still may not run it.
    let error = purge(&f.db.api, &gone).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(DENIED));
    f.db.finish().await;
}

#[tokio::test]
async fn the_functions_of_this_migration_pin_their_search_path_and_are_not_callable_by_public() {
    let f = fixture().await;
    let rows: Vec<(String, bool, Vec<String>, bool, bool, bool)> = sqlx::query_as(
        "SELECT p.proname::text, p.prosecdef, coalesce(p.proconfig, '{}'), \
                EXISTS (SELECT 1 FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a \
                        WHERE a.grantee = 0), \
                has_function_privilege('kb_api', p.oid, 'EXECUTE'), \
                has_function_privilege('kb_worker', p.oid, 'EXECUTE') \
         FROM pg_proc p WHERE p.pronamespace = current_schema()::regnamespace \
           AND p.proname IN ('purge_evidence', 'candidates_keep_until_revoked') ORDER BY 1",
    )
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(names, ["candidates_keep_until_revoked", "purge_evidence"]);
    for (name, definer, config, public, api, worker) in &rows {
        assert!(!public && !api, "{name} is callable by PUBLIC or kb_api");
        assert!(
            config.iter().any(|c| c.starts_with("search_path=")),
            "{name} has no pinned search_path: {config:?}"
        );
        // The guard only raises; the purge runs with its owner's rights and only kb_worker calls it.
        assert_eq!(*definer, name == "purge_evidence", "{name}");
        assert_eq!(*worker, name == "purge_evidence", "{name}");
    }
    f.db.finish().await;
}
