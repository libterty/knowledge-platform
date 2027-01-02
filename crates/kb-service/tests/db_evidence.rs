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
use kb_contract::IngestItem;
use kb_service::TenantScope;
use kb_service::db::evidence::{
    BatchOutcome, WriteError, WriteOutcome, write_batch, write_evidence,
};
use serde_json::json;

const DIGEST_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn item(binding: &str, instance: &str, digest: &str) -> IngestItem {
    serde_json::from_value(json!({
        "binding": binding,
        "source": {"provider": "tracker", "instance": instance},
        "object": {"type": "issue", "native_id": "42", "revision": "3"},
        "locator": "https://tracker.example.invalid/issues/42?rev=3",
        "content_digest": digest,
        "retrieved_at": "2026-01-04T08:00:00Z",
        "event_time": "2026-01-03T00:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": "internal",
        "acl_version": "acl-1",
        "acl_checked_at": "2026-01-04T08:00:00Z",
        "retention": {"policy": "standard"},
        "content": "acceptance criteria for the export"
    }))
    .unwrap()
}

struct Fixture {
    db: TestDb,
    scope: TenantScope,
    east: i64,
    west: i64,
}

async fn fixture() -> Fixture {
    let db = TestDb::migrated().await;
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
    let west = db
        .binding(
            repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    Fixture {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        east,
        west,
    }
}

async fn count(db: &TestDb, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_commit_object_that_is_not_its_own_revision_is_not_written() {
    let f = fixture().await;
    let mut bad = item("tracker-east", "tracker-east.example.invalid", DIGEST_A);
    bad.object = serde_json::from_value(json!({
        "type": "commit",
        "native_id": "a".repeat(40),
        "revision": "b".repeat(40)
    }))
    .unwrap();
    let error = write_evidence(&f.scope, &f.db.api, f.east, &bad)
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::Invalid(_)), "{error}");
    assert_eq!(count(&f.db, "evidence").await, 0);
    f.db.finish().await;
}

#[tokio::test]
async fn the_same_object_in_two_bindings_makes_two_rows() {
    let f = fixture().await;
    let a = write_evidence(
        &f.scope,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
    )
    .await
    .unwrap();
    let b = write_evidence(
        &f.scope,
        &f.db.api,
        f.west,
        &item("tracker-west", "tracker-west.example.invalid", DIGEST_A),
    )
    .await
    .unwrap();
    assert_eq!(
        (a.outcome, b.outcome),
        (WriteOutcome::Created, WriteOutcome::Created)
    );
    assert_ne!(a.evidence_id, b.evidence_id);
    assert_eq!(count(&f.db, "evidence").await, 2);
    assert_eq!(count(&f.db, "outbox").await, 2);
    assert_eq!(count(&f.db, "acl_checks").await, 2);
    // The tracker-east ID is the one in contracts/v1/evidence-id.vectors.json.
    assert_eq!(
        a.evidence_id,
        "ev-53eed437a4a179cc3a99a4f38974b1f49eb67ced3e42e8e85ea3716a4a797398"
    );
    f.db.finish().await;
}

#[tokio::test]
async fn the_same_identity_and_digest_is_unchanged_and_queues_nothing_more() {
    let f = fixture().await;
    let it = item("tracker-east", "tracker-east.example.invalid", DIGEST_A);
    let first = write_evidence(&f.scope, &f.db.api, f.east, &it)
        .await
        .unwrap();
    let second = write_evidence(&f.scope, &f.db.api, f.east, &it)
        .await
        .unwrap();
    assert_eq!(first.outcome, WriteOutcome::Created);
    assert_eq!(second.outcome, WriteOutcome::Unchanged);
    assert_eq!(first.evidence_id, second.evidence_id);
    assert_eq!(count(&f.db, "evidence").await, 1);
    assert_eq!(count(&f.db, "outbox").await, 1);
    // Every send is a permission check, so the second one is recorded too (see db_acl.rs).
    assert_eq!(count(&f.db, "acl_checks").await, 2);
    f.db.finish().await;
}

#[tokio::test]
async fn the_same_identity_with_another_digest_is_a_conflict_and_changes_nothing() {
    let f = fixture().await;
    write_evidence(
        &f.scope,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
    )
    .await
    .unwrap();
    let again = write_evidence(
        &f.scope,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_B),
    )
    .await
    .unwrap();
    assert_eq!(again.outcome, WriteOutcome::Conflict);
    let (digest, epoch): (String, i64) =
        sqlx::query_as("SELECT content_digest, policy_epoch FROM evidence")
            .fetch_one(&f.db.owner)
            .await
            .unwrap();
    assert_eq!((digest.as_str(), epoch), (DIGEST_A, 0));
    assert_eq!(count(&f.db, "outbox").await, 1);
    f.db.finish().await;
}

#[tokio::test]
async fn a_failed_outbox_write_leaves_no_evidence() {
    let f = fixture().await;
    sqlx::query("REVOKE INSERT ON outbox FROM kb_api")
        .execute(&f.db.owner)
        .await
        .unwrap();
    let result = write_evidence(
        &f.scope,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
    )
    .await;
    assert!(matches!(result, Err(WriteError::Db(_))), "{result:?}");
    assert_eq!(count(&f.db, "evidence").await, 0);
    assert_eq!(count(&f.db, "outbox").await, 0);
    f.db.finish().await;
}

#[tokio::test]
async fn a_binding_of_another_tenant_is_unknown_and_writes_nothing() {
    let f = fixture().await;
    let other = TenantScope::for_tests("tenant-b");
    let result = write_evidence(
        &other,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
    )
    .await;
    assert!(
        matches!(result, Err(WriteError::UnknownBinding)),
        "{result:?}"
    );
    assert_eq!(count(&f.db, "evidence").await, 0);
    f.db.finish().await;
}

#[tokio::test]
async fn an_item_that_names_another_binding_or_source_is_refused() {
    let f = fixture().await;
    for it in [
        item("tracker-west", "tracker-east.example.invalid", DIGEST_A),
        item("tracker-east", "tracker-west.example.invalid", DIGEST_A),
    ] {
        let result = write_evidence(&f.scope, &f.db.api, f.east, &it).await;
        assert!(
            matches!(result, Err(WriteError::BindingMismatch)),
            "{result:?}"
        );
    }
    assert_eq!(count(&f.db, "evidence").await, 0);
    f.db.finish().await;
}

#[tokio::test]
async fn a_binding_that_moves_to_another_source_writes_the_same_object_as_a_new_row() {
    let f = fixture().await;
    let before = write_evidence(
        &f.scope,
        &f.db.api,
        f.east,
        &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE source_bindings SET source_instance = 'tracker-east-2.example.invalid' WHERE binding_id = $1")
        .bind(f.east)
        .execute(&f.db.owner)
        .await
        .unwrap();
    let moved = item("tracker-east", "tracker-east-2.example.invalid", DIGEST_A);
    let after = write_evidence(&f.scope, &f.db.api, f.east, &moved)
        .await
        .unwrap();
    assert_eq!(after.outcome, WriteOutcome::Created);
    assert_ne!(before.evidence_id, after.evidence_id);
    assert_eq!(count(&f.db, "evidence").await, 2);
    assert_eq!(count(&f.db, "outbox").await, 2);

    // The old row is as it was: same source, same ID.
    let (instance, digest): (String, String) = sqlx::query_as(
        "SELECT source_instance, content_digest FROM evidence WHERE evidence_id = $1",
    )
    .bind(&before.evidence_id)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(
        (instance.as_str(), digest.as_str()),
        ("tracker-east.example.invalid", DIGEST_A)
    );
    let (provider, instance): (String, String) = sqlx::query_as(
        "SELECT source_provider, source_instance FROM evidence WHERE evidence_id = $1",
    )
    .bind(&after.evidence_id)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert_eq!(
        (provider.as_str(), instance.as_str()),
        ("tracker", "tracker-east-2.example.invalid")
    );

    // Sending it again is unchanged, and a changed digest is a conflict, on the new source too.
    let again = write_evidence(&f.scope, &f.db.api, f.east, &moved)
        .await
        .unwrap();
    assert_eq!(again.outcome, WriteOutcome::Unchanged);
    assert_eq!(again.evidence_id, after.evidence_id);
    let changed = item("tracker-east", "tracker-east-2.example.invalid", DIGEST_B);
    let conflict = write_evidence(&f.scope, &f.db.api, f.east, &changed)
        .await
        .unwrap();
    assert_eq!(conflict.outcome, WriteOutcome::Conflict);
    f.db.finish().await;
}

#[tokio::test]
async fn a_resend_records_its_check_under_the_stored_evidence_id() {
    let f = fixture().await;
    let it = item("tracker-east", "tracker-east.example.invalid", DIGEST_A);
    let first = write_evidence(&f.scope, &f.db.api, f.east, &it)
        .await
        .unwrap();
    let second = write_evidence(&f.scope, &f.db.api, f.east, &it)
        .await
        .unwrap();
    assert_eq!(second.outcome, WriteOutcome::Unchanged);
    let ids: Vec<String> = sqlx::query_scalar("SELECT DISTINCT evidence_id FROM acl_checks")
        .fetch_all(&f.db.owner)
        .await
        .unwrap();
    assert_eq!(ids, [first.evidence_id]);
    f.db.finish().await;
}

/// The key of the binding changed after the evidence was written, so the ID derived now is not
/// the stored one. Both a resend and a changed digest must fail and write nothing.
#[tokio::test]
async fn a_changed_binding_key_makes_a_resend_fail_and_write_nothing() {
    for digest in [DIGEST_A, DIGEST_B] {
        let f = fixture().await;
        write_evidence(
            &f.scope,
            &f.db.api,
            f.east,
            &item("tracker-east", "tracker-east.example.invalid", DIGEST_A),
        )
        .await
        .unwrap();
        // A trigger now forbids renaming a binding. The write path still checks, for rows renamed
        // before it existed, so the trigger is switched off to build that case.
        sqlx::query("ALTER TABLE source_bindings DISABLE TRIGGER source_bindings_keep_identity")
            .execute(&f.db.owner)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE source_bindings SET binding_key = 'tracker-renamed' WHERE binding_id = $1",
        )
        .bind(f.east)
        .execute(&f.db.owner)
        .await
        .unwrap();
        let error = write_evidence(
            &f.scope,
            &f.db.api,
            f.east,
            &item("tracker-renamed", "tracker-east.example.invalid", digest),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, WriteError::Invalid(_)), "{error}");
        assert!(error.to_string().contains("key"), "{error}");
        assert_eq!(count(&f.db, "evidence").await, 1);
        assert_eq!(count(&f.db, "acl_checks").await, 1);
        assert_eq!(count(&f.db, "outbox").await, 1);
        f.db.finish().await;
    }
}

fn numbered(native_id: &str, digest: &str) -> IngestItem {
    let mut value =
        serde_json::to_value(item("tracker-east", "tracker-east.example.invalid", digest)).unwrap();
    value["object"]["native_id"] = json!(native_id);
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn a_batch_writes_every_item_and_queues_each_for_indexing() {
    let f = fixture().await;
    let items = [
        numbered("1", DIGEST_A),
        numbered("2", DIGEST_A),
        numbered("3", DIGEST_A),
    ];
    let BatchOutcome::Written { results, .. } =
        write_batch(&f.scope, &f.db.api, f.east, &items, None)
            .await
            .unwrap()
    else {
        panic!("expected the batch to be written");
    };
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|r| r.outcome == WriteOutcome::Created));
    assert_eq!(count(&f.db, "evidence").await, 3);
    assert_eq!(count(&f.db, "outbox").await, 3);
    f.db.finish().await;
}

#[tokio::test]
async fn a_conflict_in_the_third_item_writes_nothing_of_the_first_two() {
    let f = fixture().await;
    write_evidence(&f.scope, &f.db.api, f.east, &numbered("3", DIGEST_A))
        .await
        .unwrap();
    let items = [
        numbered("1", DIGEST_A),
        numbered("2", DIGEST_A),
        numbered("3", DIGEST_B),
    ];
    let outcome = write_batch(&f.scope, &f.db.api, f.east, &items, None)
        .await
        .unwrap();
    assert!(matches!(outcome, BatchOutcome::Conflict { index: 2, .. }));
    assert_eq!(count(&f.db, "evidence").await, 1);
    assert_eq!(count(&f.db, "acl_checks").await, 1);
    assert_eq!(count(&f.db, "outbox").await, 1);
    f.db.finish().await;
}

#[tokio::test]
async fn an_error_in_a_later_item_writes_nothing_of_the_earlier_ones() {
    let f = fixture().await;
    let stranger = item("tracker-west", "tracker-west.example.invalid", DIGEST_A);
    let items = [numbered("1", DIGEST_A), stranger];
    let error = write_batch(&f.scope, &f.db.api, f.east, &items, None)
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::BindingMismatch));
    assert_eq!(count(&f.db, "evidence").await, 0);
    assert_eq!(count(&f.db, "outbox").await, 0);
    f.db.finish().await;
}
