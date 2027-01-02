#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The revocation tables, their grants and `purge_evidence`, as real logins see them. The data is
//! synthetic.

mod common;
use common::{TestDb, random_token_hash, sqlstate};
use sqlx::PgPool;

const DENIED: &str = "42501";
const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY_VIOLATION: &str = "23503";

struct Fixture {
    db: TestDb,
    repository: i64,
    binding: i64,
    other_repository: i64,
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
        other_repository,
        other_binding,
    }
}

/// Appends a binding revocation as `kb_api` and returns `(revocation_id, policy_epoch)`.
async fn revoke_binding(pool: &PgPool, repository: i64, binding: i64) -> (i64, i64) {
    sqlx::query_as(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'owner request (synthetic)', now()) \
         RETURNING revocation_id, policy_epoch",
    )
    .bind(repository)
    .bind(binding)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn denied(pool: &PgPool, sql: &'static str) {
    let error = sqlx::query(sql).execute(pool).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
}

async fn repository_epoch(db: &TestDb, repository: i64) -> i64 {
    sqlx::query_scalar("SELECT policy_epoch FROM repositories WHERE repository_id = $1")
        .bind(repository)
        .fetch_one(&db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_policy_client_is_bound_to_a_repository_and_the_old_kinds_still_work() {
    let f = fixture().await;
    f.db.policy("tenant-a", f.repository).await;
    f.db.reader("tenant-a", f.repository, &["review"], &["self"])
        .await;
    f.db.connector("tenant-a", f.binding).await;
    let (_, hash) = random_token_hash(&f.db.owner).await;
    let error = sqlx::query(
        "INSERT INTO api_clients (tenant_key, kind, token_sha256) VALUES ('tenant-a', 'policy', $1)",
    )
    .bind(hash)
    .execute(&f.db.owner)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(CHECK_VIOLATION));
    let (_, hash) = random_token_hash(&f.db.owner).await;
    let error = sqlx::query(
        "INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) \
         VALUES ('tenant-a', 'admin', $1, $2)",
    )
    .bind(f.repository)
    .bind(hash)
    .execute(&f.db.owner)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(CHECK_VIOLATION));
    f.db.finish().await;
}

#[tokio::test]
async fn a_revocation_takes_the_next_epoch_of_its_own_repository() {
    let f = fixture().await;
    assert_eq!(repository_epoch(&f.db, f.repository).await, 0);
    let (_, first) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    let (_, second) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    let (_, other) = revoke_binding(&f.db.api, f.other_repository, f.other_binding).await;
    assert_eq!((first, second, other), (1, 2, 1));
    assert_eq!(repository_epoch(&f.db, f.repository).await, 2);
    assert_eq!(repository_epoch(&f.db, f.other_repository).await, 1);
    f.db.finish().await;
}

#[tokio::test]
async fn a_caller_cannot_choose_the_epoch_the_time_or_the_id_of_a_revocation() {
    let f = fixture().await;
    for column in ["policy_epoch", "recorded_at", "revocation_id"] {
        let value = if column == "recorded_at" {
            "now()"
        } else {
            "99"
        };
        let sql = format!(
            "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at, {column}) \
             OVERRIDING SYSTEM VALUE VALUES ($1, $2, 'binding', 'r', now(), {value})"
        );
        let error = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(f.repository)
            .bind(f.binding)
            .execute(&f.db.api)
            .await
            .unwrap_err();
        assert_eq!(
            sqlstate(&error).as_deref(),
            Some(DENIED),
            "{column}: {error}"
        );
    }
    assert_eq!(repository_epoch(&f.db, f.repository).await, 0);
    denied(&f.db.api, "UPDATE repositories SET policy_epoch = 0").await;
    denied(&f.db.worker, "UPDATE repositories SET policy_epoch = 0").await;
    f.db.finish().await;
}

#[tokio::test]
async fn nobody_can_change_or_delete_the_ledger() {
    let f = fixture().await;
    revoke_binding(&f.db.api, f.repository, f.binding).await;
    for pool in [&f.db.api, &f.db.worker] {
        denied(pool, "UPDATE revocations SET reason = 'x'").await;
        denied(pool, "DELETE FROM revocations").await;
        denied(pool, "TRUNCATE revocations").await;
    }
    // The owner holds every privilege, so a trigger stops it: an accident, not an attack.
    for sql in [
        "UPDATE revocations SET reason = 'x'",
        "UPDATE revocations SET policy_epoch = 0",
        "DELETE FROM revocations",
        "TRUNCATE revocations CASCADE",
    ] {
        let error = sqlx::query(sql).execute(&f.db.owner).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
    }
    let reason: String = sqlx::query_scalar("SELECT reason FROM revocations")
        .fetch_one(&f.db.owner)
        .await
        .unwrap();
    assert_eq!(reason, "owner request (synthetic)");
    f.db.finish().await;
}

#[tokio::test]
async fn the_api_reads_the_ledger_except_the_reason_and_the_worker_not_at_all() {
    let f = fixture().await;
    revoke_binding(&f.db.api, f.repository, f.binding).await;
    sqlx::query(
        "SELECT revocation_id, repository_id, binding_id, target, object_type, native_id, revision, \
         fragment, effective_at, recorded_at, policy_epoch FROM revocations",
    )
    .fetch_all(&f.db.api)
    .await
    .unwrap();
    denied(&f.db.api, "SELECT reason FROM revocations").await;
    denied(&f.db.api, "SELECT * FROM revocations").await;
    denied(&f.db.worker, "SELECT revocation_id FROM revocations").await;
    f.db.finish().await;
}

#[tokio::test]
async fn a_revocation_names_a_binding_of_its_repository_and_the_object_only_for_an_object() {
    let f = fixture().await;
    let insert = |sql: &'static str| {
        let pool = f.db.api.clone();
        let (repository, binding) = (f.repository, f.binding);
        async move {
            sqlx::query(sql)
                .bind(repository)
                .bind(binding)
                .execute(&pool)
                .await
                .map_err(|e| sqlstate(&e).unwrap_or_default())
        }
    };
    // A binding of another repository.
    let error = sqlx::query(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'r', now())",
    )
    .bind(f.repository)
    .bind(f.other_binding)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(FOREIGN_KEY_VIOLATION));
    for bad in [
        // A binding revocation carries no object.
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'issue', 'r', now())",
        // An object revocation needs the type, the native ID and the revision; a fragment, when
        // there is one, is not empty.
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'object', 'r', now())",
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, reason, effective_at) \
         VALUES ($1, $2, 'object', 'issue', '42', 'r', now())",
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, \
         fragment, reason, effective_at) VALUES ($1, $2, 'object', 'issue', '42', '3', '', 'r', now())",
        // A binding revocation carries no fragment either.
        "INSERT INTO revocations (repository_id, binding_id, target, fragment, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'comment-7', 'r', now())",
        // An unknown target, an empty reason.
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'repository', 'r', now())",
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', '', now())",
    ] {
        assert_eq!(insert(bad).await.unwrap_err(), CHECK_VIOLATION, "{bad}");
    }
    // No fragment means every fragment of the object; a fragment names one.
    insert(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision) \
         VALUES ($1, $2, 'object', 'issue', '42', '3')",
    )
    .await
    .unwrap_err();
    insert(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, \
         reason, effective_at) VALUES ($1, $2, 'object', 'issue', '42', '3', 'r', now())",
    )
    .await
    .unwrap();
    insert(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, \
         fragment, reason, effective_at) \
         VALUES ($1, $2, 'object', 'issue', '42', '3', 'comment-7', 'r', now())",
    )
    .await
    .unwrap();
    // The failed inserts did not take an epoch.
    assert_eq!(repository_epoch(&f.db, f.repository).await, 2);
    f.db.finish().await;
}

#[tokio::test]
async fn revoked_evidence_names_a_revocation_of_the_same_repository() {
    let f = fixture().await;
    let own = f.db.put_evidence(f.binding, "1", "body").await;
    let (revocation, _) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    let (foreign, _) = revoke_binding(&f.db.api, f.other_repository, f.other_binding).await;
    let insert = |revocation: i64| {
        let pool = f.db.api.clone();
        let (own, repository) = (own.clone(), f.repository);
        async move {
            sqlx::query(
                "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) VALUES ($1, $2, $3)",
            )
            .bind(own)
            .bind(repository)
            .bind(revocation)
            .execute(&pool)
            .await
        }
    };
    let error = insert(foreign).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(FOREIGN_KEY_VIOLATION));
    insert(revocation).await.unwrap();
    // One row per piece of evidence.
    assert!(insert(revocation).await.is_err());
    denied(&f.db.api, "UPDATE revoked_evidence SET revocation_id = 1").await;
    denied(&f.db.api, "DELETE FROM revoked_evidence").await;
    denied(
        &f.db.worker,
        "UPDATE revoked_evidence SET revocation_id = 1",
    )
    .await;
    denied(&f.db.worker, "DELETE FROM revoked_evidence").await;
    denied(
        &f.db.worker,
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) SELECT evidence_id, repository_id, 1 FROM evidence",
    )
    .await;
    sqlx::query("SELECT count(*) FROM revoked_evidence")
        .fetch_one(&f.db.worker)
        .await
        .unwrap();
    f.db.finish().await;
}

#[tokio::test]
async fn the_basis_of_evidence_is_in_its_repository_and_never_itself() {
    let f = fixture().await;
    let a = f.db.put_evidence(f.binding, "a", "a").await;
    let b = f.db.put_evidence(f.binding, "b", "b").await;
    let foreign = f.db.put_evidence(f.other_binding, "a", "a").await;
    let insert = |derived: String, basis: String| {
        let pool = f.db.api.clone();
        let repository = f.repository;
        async move {
            sqlx::query(
                "INSERT INTO evidence_basis (evidence_id, basis_id, repository_id) VALUES ($1, $2, $3)",
            )
            .bind(derived)
            .bind(basis)
            .bind(repository)
            .execute(&pool)
            .await
            .map_err(|e| sqlstate(&e).unwrap_or_default())
        }
    };
    assert_eq!(
        insert(b.clone(), foreign).await.unwrap_err(),
        FOREIGN_KEY_VIOLATION
    );
    assert_eq!(
        insert(b.clone(), b.clone()).await.unwrap_err(),
        CHECK_VIOLATION
    );
    insert(b.clone(), a.clone()).await.unwrap();
    assert!(insert(b, a).await.is_err());
    denied(
        &f.db.api,
        "UPDATE evidence_basis SET basis_id = evidence_id",
    )
    .await;
    denied(&f.db.api, "DELETE FROM evidence_basis").await;
    sqlx::query("SELECT evidence_id, basis_id, repository_id FROM evidence_basis")
        .fetch_all(&f.db.api)
        .await
        .unwrap();
    denied(&f.db.worker, "SELECT count(*) FROM evidence_basis").await;
    denied(&f.db.worker, "DELETE FROM evidence_basis").await;
    f.db.finish().await;
}

async fn index_and_relate(db: &TestDb, id: &str) {
    sqlx::query(
        "INSERT INTO evidence_search (evidence_id, repository_id, tsv) \
         SELECT evidence_id, repository_id, to_tsvector('simple', body) FROM evidence WHERE evidence_id = $1",
    )
    .bind(id)
    .execute(&db.owner)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
         path, line_start, line_end, revision, resolution, confidence, evidence_id) \
         SELECT repository_id, 0, 'symbol', 'a', 'symbol', 'b', 'calls', 'x.rs', 1, 1, 'r', 'resolved', 1, evidence_id \
         FROM evidence WHERE evidence_id = $1",
    )
    .bind(id)
    .execute(&db.owner)
    .await
    .unwrap();
}

async fn derived_rows(db: &TestDb, id: &str) -> (Option<String>, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT body FROM evidence WHERE evidence_id = $1), \
                (SELECT count(*) FROM evidence_search WHERE evidence_id = $1), \
                (SELECT count(*) FROM relations WHERE evidence_id = $1)",
    )
    .bind(id)
    .fetch_one(&db.owner)
    .await
    .unwrap()
}

async fn purge(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT purge_evidence($1)")
        .bind(id)
        .fetch_one(pool)
        .await
}

#[tokio::test]
async fn purging_revoked_evidence_clears_its_body_index_and_relations_and_nothing_else() {
    let f = fixture().await;
    let gone = f.db.put_evidence(f.binding, "gone", "secret words").await;
    let kept = f.db.put_evidence(f.binding, "kept", "other words").await;
    index_and_relate(&f.db, &gone).await;
    index_and_relate(&f.db, &kept).await;
    let (revocation, _) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    sqlx::query(
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) VALUES ($1, $2, $3)",
    )
    .bind(&gone)
    .bind(f.repository)
    .bind(revocation)
    .execute(&f.db.api)
    .await
    .unwrap();

    assert!(purge(&f.db.worker, &gone).await.unwrap());
    assert_eq!(derived_rows(&f.db, &gone).await, (None, 0, 0));
    assert_eq!(
        derived_rows(&f.db, &kept).await,
        (Some("other words".to_owned()), 1, 1)
    );
    // The evidence row itself stays: the ledger and the lineage point at it.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence")
        .fetch_one(&f.db.owner)
        .await
        .unwrap();
    assert_eq!(rows, 2);
    // Doing it again is harmless.
    assert!(purge(&f.db.worker, &gone).await.unwrap());
    f.db.finish().await;
}

#[tokio::test]
async fn purging_evidence_that_is_not_revoked_changes_nothing() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "live", "live words").await;
    index_and_relate(&f.db, &id).await;
    // Another piece of evidence is revoked: that does not make this one purgeable.
    let other = f.db.put_evidence(f.binding, "other", "x").await;
    let (revocation, _) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    sqlx::query(
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) VALUES ($1, $2, $3)",
    )
    .bind(&other)
    .bind(f.repository)
    .bind(revocation)
    .execute(&f.db.api)
    .await
    .unwrap();
    assert!(!purge(&f.db.worker, &id).await.unwrap());
    assert!(!purge(&f.db.worker, "ev-unknown").await.unwrap());
    assert_eq!(
        derived_rows(&f.db, &id).await,
        (Some("live words".to_owned()), 1, 1)
    );
    f.db.finish().await;
}

#[tokio::test]
async fn only_the_worker_may_run_the_purge_and_the_worker_cannot_do_its_steps_itself() {
    let f = fixture().await;
    let id = f.db.put_evidence(f.binding, "x", "x").await;
    let error = purge(&f.db.api, &id).await.unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some(DENIED));
    let (api, worker, public): (bool, bool, bool) = sqlx::query_as(
        "SELECT has_function_privilege('kb_api', 'purge_evidence(text)', 'EXECUTE'), \
                has_function_privilege('kb_worker', 'purge_evidence(text)', 'EXECUTE'), \
                EXISTS (SELECT 1 FROM pg_proc p, aclexplode(p.proacl) a WHERE p.proname = 'purge_evidence' \
                        AND a.grantee = 0 AND p.pronamespace = current_schema()::regnamespace)",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!((api, worker, public), (false, true, false));
    // The worker still cannot change evidence or delete derived rows by itself.
    denied(&f.db.worker, "UPDATE evidence SET body = NULL").await;
    denied(&f.db.worker, "DELETE FROM evidence_search").await;
    denied(&f.db.worker, "DELETE FROM relations").await;
    f.db.finish().await;
}

#[tokio::test]
async fn the_definer_functions_pin_their_search_path_and_are_not_callable_by_public() {
    let f = fixture().await;
    let rows: Vec<(String, bool, Vec<String>, bool)> = sqlx::query_as(
        "SELECT p.proname::text, p.prosecdef, coalesce(p.proconfig, '{}'), \
                EXISTS (SELECT 1 FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a \
                        WHERE a.grantee = 0) \
         FROM pg_proc p WHERE p.pronamespace = current_schema()::regnamespace \
           AND p.proname IN ('purge_evidence', 'revocations_take_epoch', 'keep_append_only', \
                             'repositories_keep_epoch', 'acl_push_sensitivity_down', \
                             'evidence_basis_inherit_sensitivity', 'acl_checks_fold_into_state', \
                             'acl_stricter', 'acl_sensitivity_rank', 'sync_cursors_keep_order') \
         ORDER BY 1",
    )
    .fetch_all(&f.db.owner)
    .await
    .unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "acl_checks_fold_into_state",
            "acl_push_sensitivity_down",
            "acl_sensitivity_rank",
            "acl_stricter",
            "evidence_basis_inherit_sensitivity",
            "keep_append_only",
            "purge_evidence",
            "repositories_keep_epoch",
            "revocations_take_epoch",
            "sync_cursors_keep_order"
        ]
    );
    for (name, definer, config, public) in &rows {
        assert!(!public, "{name} is callable by PUBLIC");
        let pinned = config.iter().any(|c| c.starts_with("search_path="));
        assert!(pinned, "{name} has no pinned search_path: {config:?}");
        // The guards only raise and the two level functions are pure SQL over their arguments; the
        // others run with their owner's rights.
        let guard = [
            "keep_append_only",
            "repositories_keep_epoch",
            "acl_stricter",
            "acl_sensitivity_rank",
            "sync_cursors_keep_order",
        ]
        .contains(&name.as_str());
        assert_eq!(*definer, !guard, "{name}");
    }
    f.db.finish().await;
}

#[tokio::test]
async fn revoked_evidence_and_the_lineage_are_append_only_for_every_role_the_owner_included() {
    let f = fixture().await;
    let a = f.db.put_evidence(f.binding, "a", "a").await;
    let b = f.db.put_evidence(f.binding, "b", "b").await;
    f.db.derive(&b, &a).await;
    let (revocation, _) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    sqlx::query(
        "INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) VALUES ($1, $2, $3)",
    )
    .bind(&a)
    .bind(f.repository)
    .bind(revocation)
    .execute(&f.db.api)
    .await
    .unwrap();

    for table in ["revoked_evidence", "evidence_basis"] {
        let statements = [
            format!("UPDATE {table} SET evidence_id = evidence_id"),
            format!("DELETE FROM {table}"),
            format!("TRUNCATE {table}"),
        ];
        for sql in statements {
            // The owner holds every privilege, so only the trigger stops it.
            let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .execute(&f.db.owner)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
        }
    }
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM revoked_evidence), (SELECT count(*) FROM evidence_basis)",
    )
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(rows, (1, 1));
    // Evidence itself is not append-only in this sense: the purge still empties its body.
    assert!(purge(&f.db.worker, &a).await.unwrap());
    f.db.finish().await;
}

#[tokio::test]
async fn the_policy_epoch_only_ever_goes_up_and_only_through_a_revocation() {
    let f = fixture().await;
    revoke_binding(&f.db.api, f.repository, f.binding).await;
    revoke_binding(&f.db.api, f.repository, f.binding).await;
    assert_eq!(repository_epoch(&f.db, f.repository).await, 2);

    for value in [
        "policy_epoch - 1",
        "0",
        "policy_epoch + 1",
        "policy_epoch + 5",
    ] {
        let sql =
            format!("UPDATE repositories SET policy_epoch = {value} WHERE repository_id = $1");
        let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(f.repository)
            .execute(&f.db.owner)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}: {error}");
    }
    assert_eq!(repository_epoch(&f.db, f.repository).await, 2);
    // What the guard does not cover still works: other columns, and a write that changes nothing.
    sqlx::query("UPDATE repositories SET display_name = 'renamed', policy_epoch = policy_epoch")
        .execute(&f.db.owner)
        .await
        .unwrap();
    // The revocation path, which takes the next epoch itself, is not blocked.
    let (_, third) = revoke_binding(&f.db.api, f.repository, f.binding).await;
    assert_eq!(third, 3);
    f.db.finish().await;
}

/// A delete (#148) is a ledger row with the target `delete`: it names an object and no revision,
/// its reason is `deleted`, and it takes an epoch like any row. The ledger stays append-only.
#[tokio::test]
async fn a_delete_row_names_an_object_without_a_revision_and_is_never_changed() {
    let f = fixture().await;
    let insert = |sql: &'static str| {
        let pool = f.db.api.clone();
        let (repository, binding) = (f.repository, f.binding);
        async move {
            sqlx::query(sql)
                .bind(repository)
                .bind(binding)
                .execute(&pool)
                .await
                .map_err(|e| sqlstate(&e).unwrap_or_default())
        }
    };
    for bad in [
        // A revision: a delete covers every revision up to a time.
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, revision, \
         reason, effective_at) VALUES ($1, $2, 'delete', 'issue', '42', '3', 'deleted', now())",
        // Only the reason `deleted`.
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, reason, \
         effective_at) VALUES ($1, $2, 'delete', 'issue', '42', 'owner request', now())",
        // An object and its native ID.
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'delete', 'deleted', now())",
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, reason, effective_at) \
         VALUES ($1, $2, 'delete', 'issue', 'deleted', now())",
        // A fragment is not empty when there is one.
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, fragment, \
         reason, effective_at) VALUES ($1, $2, 'delete', 'issue', '42', '', 'deleted', now())",
    ] {
        assert_eq!(insert(bad).await.unwrap_err(), CHECK_VIOLATION, "{bad}");
    }
    insert(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, reason, \
         effective_at) VALUES ($1, $2, 'delete', 'issue', '42', 'deleted', now())",
    )
    .await
    .unwrap();
    insert(
        "INSERT INTO revocations (repository_id, binding_id, target, object_type, native_id, fragment, \
         reason, effective_at) VALUES ($1, $2, 'delete', 'issue', '42', 'comment-7', 'deleted', now())",
    )
    .await
    .unwrap();
    // It took an epoch each, and the failed ones did not.
    assert_eq!(repository_epoch(&f.db, f.repository).await, 2);
    // Append-only, for the owner as well.
    for sql in [
        "UPDATE revocations SET effective_at = now() + interval '1 day' WHERE target = 'delete'",
        "DELETE FROM revocations WHERE target = 'delete'",
    ] {
        let error = sqlx::query(sql).execute(&f.db.owner).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{sql}");
    }
    f.db.finish().await;
}
