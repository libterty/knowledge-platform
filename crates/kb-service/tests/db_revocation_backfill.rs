#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Evidence written before migration 0003 has its lineage only in `derivation`. The migration
//! copies it into `evidence_basis`, or refuses to run. The data is synthetic.

mod common;
use common::TestDb;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::revoke::revoke;
use serde_json::json;

const BEFORE_REVOCATION: i64 = 3;

struct Old {
    db: TestDb,
    repository: i64,
    east: i64,
}

async fn old_world() -> Old {
    let db = TestDb::migrated_before(BEFORE_REVOCATION).await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let east = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    Old {
        db,
        repository,
        east,
    }
}

async fn set_basis(db: &TestDb, id: &str, basis: &[&str]) {
    sqlx::query("UPDATE evidence SET derivation = $2 WHERE evidence_id = $1")
        .bind(id)
        .bind(json!({"basis": basis, "generator": {"name": "g", "version": "1"}, "generation": 1}))
        .execute(&db.owner)
        .await
        .unwrap();
}

#[tokio::test]
async fn derived_evidence_that_exists_before_the_migration_is_revoked_with_its_basis() {
    let o = old_world().await;
    let a = o.db.put_evidence(o.east, "a", "a").await;
    let b = o.db.put_evidence(o.east, "b", "b").await;
    let c = o.db.put_evidence(o.east, "c", "c").await;
    let unrelated = o.db.put_evidence(o.east, "z", "z").await;
    set_basis(&o.db, &b, &[&a, &a]).await;
    set_basis(&o.db, &c, &[&b]).await;
    kb_service::db::migrate(&o.db.owner).await.unwrap();

    let edges: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence_basis")
        .fetch_one(&o.db.owner)
        .await
        .unwrap();
    assert_eq!(edges, 2);
    let request = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "a", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(1)
    }))
    .unwrap();
    revoke(
        &TenantScope::for_tests("tenant-a"),
        &o.db.api,
        o.repository,
        &request,
    )
    .await
    .unwrap();
    let mut revoked: Vec<String> = sqlx::query_scalar("SELECT evidence_id FROM revoked_evidence")
        .fetch_all(&o.db.owner)
        .await
        .unwrap();
    revoked.sort();
    let mut want = vec![a, b, c];
    want.sort();
    assert_eq!(revoked, want);
    assert!(!revoked.contains(&unrelated));
    o.db.finish().await;
}

#[tokio::test]
async fn a_basis_the_migration_cannot_follow_stops_it_and_the_message_holds_only_a_count() {
    let o = old_world().await;
    let other =
        o.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
            .await;
    let theirs =
        o.db.binding(
            other,
            "tracker-east",
            ("tracker", "t.example.invalid"),
            3600,
        )
        .await;
    let foreign = o.db.put_evidence(theirs, "1", "tenant-b secret").await;
    let a = o.db.put_evidence(o.east, "a", "a").await;
    let b = o.db.put_evidence(o.east, "b", "b").await;
    let c = o.db.put_evidence(o.east, "c", "c").await;
    let unknown = format!("ev-{}", "cd".repeat(32));
    set_basis(&o.db, &a, &[&foreign]).await; // another repository
    set_basis(&o.db, &b, &[&unknown]).await; // unknown
    set_basis(&o.db, &c, &[&c]).await; // itself

    let error = kb_service::db::migrate(&o.db.owner)
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("3 "), "{error}");
    for secret in [&foreign, &unknown, &a, &b, &c] {
        assert!(!error.contains(secret.as_str()), "{error}");
    }
    assert!(!error.contains("tenant-b secret"));
    // Nothing of 0003 is left behind.
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&o.db.owner)
        .await
        .unwrap();
    assert_eq!(applied, 2);
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = 'revocations'",
    )
    .fetch_one(&o.db.owner)
    .await
    .unwrap();
    assert_eq!(tables, 0);
    // Once the data is fixed the migration runs.
    set_basis(&o.db, &a, &[]).await;
    set_basis(&o.db, &b, &[&a]).await;
    set_basis(&o.db, &c, &[&a]).await;
    kb_service::db::migrate(&o.db.owner).await.unwrap();
    o.db.finish().await;
}
