#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `write_batch` with a checkpoint, called directly: what the HTTP layer refuses before it gets
//! here (a position the database would not hold) must still leave nothing behind.

mod common;
use common::{TestDb, sqlstate};
use kb_contract::IngestItem;
use kb_service::TenantScope;
use kb_service::db::evidence::{BatchOutcome, WriteError, write_batch};
use kb_service::db::sync::{Checkpoint, Cursor, read_cursor};
use serde_json::json;

fn item(native_id: &str) -> IngestItem {
    serde_json::from_value(json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "locator": format!("https://tracker-east.example.invalid/issues/{native_id}"),
        "content_digest": format!("sha256:{}", "a".repeat(64)),
        "retrieved_at": "2026-01-04T08:00:00Z",
        "event_time": "2026-01-03T00:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": "internal",
        "acl_version": "acl-7",
        "acl_checked_at": "2026-01-04T08:00:00Z",
        "retention": {"policy": "default"},
        "content": "text",
        "relations": [{
            "from": {"kind": "issue", "id": native_id},
            "to": {"kind": "issue", "id": "other"},
            "type": "refers_to", "resolution": "resolved", "confidence": 1.0
        }]
    }))
    .unwrap()
}

async fn world() -> (TestDb, i64, TenantScope) {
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
    (db, binding, TenantScope::for_tests("tenant-a"))
}

async fn rows(db: &TestDb) -> Vec<i64> {
    let mut all = Vec::new();
    for table in [
        "evidence",
        "acl_checks",
        "acl_state",
        "outbox",
        "claim_sets",
        "relation_candidates",
        "sync_cursors",
    ] {
        all.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&db.owner)
                .await
                .unwrap(),
        );
    }
    all
}

#[tokio::test]
async fn a_failing_cursor_write_rolls_the_items_back() {
    let (db, binding, scope) = world().await;
    // The position is the last thing written, so by then the items, their checks, their outbox
    // rows and their claims are all in the transaction. The database refuses the 1025 bytes.
    let checkpoint = Checkpoint {
        after: 0,
        advance_to: Some("p".repeat(1025)),
    };
    let error = write_batch(
        &scope,
        &db.api,
        binding,
        &[item("1"), item("2")],
        Some(&checkpoint),
    )
    .await
    .unwrap_err();
    let WriteError::Db(error) = error else {
        panic!("not a database error: {error}");
    };
    assert_eq!(sqlstate(&error).as_deref(), Some("23514"));
    assert_eq!(rows(&db).await, vec![0; 7]);
    db.finish().await;
}

#[tokio::test]
async fn a_batch_and_its_cursor_are_one_write() {
    let (db, binding, scope) = world().await;
    let checkpoint = Checkpoint {
        after: 0,
        advance_to: Some("page-1".into()),
    };
    let outcome = write_batch(
        &scope,
        &db.api,
        binding,
        &[item("1"), item("2")],
        Some(&checkpoint),
    )
    .await
    .unwrap();
    let BatchOutcome::Written {
        results,
        cursor: Some(cursor),
        ..
    } = outcome
    else {
        panic!("not written with a cursor: {outcome:?}");
    };
    assert_eq!(results.len(), 2);
    assert_eq!(
        cursor,
        Cursor {
            seq: 1,
            position: Some("page-1".into())
        }
    );
    assert_eq!(rows(&db).await, vec![2, 2, 2, 2, 2, 2, 1]);
    let mut conn = db.api.acquire().await.unwrap();
    assert_eq!(
        read_cursor(&scope, &mut conn, binding).await.unwrap(),
        Some(cursor)
    );
    // Another tenant reads nothing, whatever binding it names.
    assert_eq!(
        read_cursor(&TenantScope::for_tests("tenant-b"), &mut conn, binding)
            .await
            .unwrap(),
        None
    );
    drop(conn);
    db.finish().await;
}

#[tokio::test]
async fn without_a_checkpoint_there_is_no_fence_and_no_cursor() {
    let (db, binding, scope) = world().await;
    let outcome = write_batch(&scope, &db.api, binding, &[item("1")], None)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        BatchOutcome::Written { cursor: None, .. }
    ));
    assert_eq!(rows(&db).await[6], 0);
    db.finish().await;
}

#[tokio::test]
async fn a_moved_checkpoint_is_an_outcome_not_an_error_and_writes_nothing() {
    let (db, binding, scope) = world().await;
    let first = Checkpoint {
        after: 0,
        advance_to: Some("page-1".into()),
    };
    write_batch(&scope, &db.api, binding, &[item("1")], Some(&first))
        .await
        .unwrap();
    let before = rows(&db).await;
    for checkpoint in [
        Checkpoint {
            after: 0,
            advance_to: Some("page-1".into()),
        },
        Checkpoint {
            after: 2,
            advance_to: None,
        },
    ] {
        let outcome = write_batch(&scope, &db.api, binding, &[item("2")], Some(&checkpoint))
            .await
            .unwrap();
        assert!(
            matches!(outcome, BatchOutcome::CheckpointMoved),
            "{outcome:?}"
        );
        assert_eq!(rows(&db).await, before);
    }
    db.finish().await;
}
