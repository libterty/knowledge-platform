#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A restored database stays quarantined until the revocation ledger is replayed (decision C10).
//! "Live" is a database with revocations in its ledger; "restored" is a second database holding
//! only what the backup held, which is what a restore produces. The data is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_service::restore::{self, Blocker, LedgerExport};
use serde_json::{Value, json};

struct Side {
    db: TestDb,
    router: Router,
    connector: String,
    reader: String,
    policy: String,
}

/// tenant-a, repo-17 with the bindings `tracker-east` and `tracker-west`, and two ingested issues
/// under `tracker-east`. The same function builds the live and the restored database, so both
/// hold the state of the backup.
async fn side() -> Side {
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
    db.binding(
        repository,
        "tracker-west",
        ("tracker", "tracker-west.example.invalid"),
        3600,
    )
    .await;
    let connector = db.connector("tenant-a", east).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let policy = db.policy("tenant-a", repository).await;
    let router = app(&db, 5000);
    let side = Side {
        db,
        router,
        connector,
        reader,
        policy,
    };
    let (status, body) = post_json(
        &side.router,
        "/v1/ingest",
        Some(&side.connector),
        &ingest_request(&[
            ingest_item("issue-1", "content of issue-1"),
            ingest_item("issue-2", "content of issue-2"),
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    side
}

fn revoke_object(native_id: &str) -> Value {
    json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "reason": "owner request (synthetic)", "effective_at": ago(5)
    })
}

async fn revoke_on(side: &Side, native_id: &str) {
    let (status, body) = post_json(
        &side.router,
        "/v1/revoke",
        Some(&side.policy),
        &revoke_object(native_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn query(side: &Side) -> (StatusCode, Value) {
    let request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    post_json(&side.router, "/v1/query", Some(&side.reader), &request).await
}

async fn visible(side: &Side) -> Vec<String> {
    let (status, body) = query(side).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    let mut ids: Vec<String> = response
        .items
        .iter()
        .map(|i| i.evidence.object.native_id.as_str().to_owned())
        .collect();
    ids.sort();
    ids
}

async fn epoch(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT policy_epoch FROM repositories")
        .fetch_one(&side.db.owner)
        .await
        .unwrap()
}

/// The backup is the restored side; the live side then takes two revocations.
async fn live_and_restored() -> (Side, Side) {
    let live = side().await;
    let restored = side().await;
    revoke_on(&live, "issue-1").await;
    revoke_on(&live, "issue-2").await;
    (live, restored)
}

#[tokio::test]
async fn a_database_that_was_not_restored_serves() {
    let live = side().await;
    assert!(!restore::is_quarantined(&live.db.owner).await.unwrap());
    assert_eq!(visible(&live).await, ["issue-1", "issue-2"]);
    live.db.finish().await;
}

#[tokio::test]
async fn a_quarantined_database_refuses_every_client_request() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());

    // The backup still holds the revoked evidence: the refusal is what keeps it from being read.
    let (status, body) = query(&restored).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, json!({"error": "quarantined"}));
    for (path, token, request) in [
        (
            "/v1/ingest",
            Some(restored.connector.as_str()),
            ingest_request(&[ingest_item("issue-3", "new")]),
        ),
        (
            "/v1/revoke",
            Some(restored.policy.as_str()),
            revoke_object("issue-1"),
        ),
        (
            "/v1/checkpoint",
            Some(restored.connector.as_str()),
            json!({}),
        ),
        ("/v1/rebuild", Some(restored.policy.as_str()), json!({})),
        // An unknown caller is refused the same way: nothing is parsed or looked up first.
        ("/v1/query", None, json!({})),
    ] {
        let (status, body) = post_json(&restored.router, path, token, &request).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert_eq!(body, json!({"error": "quarantined"}), "{path}");
    }
    // Nothing was written by the refused requests.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence")
        .fetch_one(&restored.db.owner)
        .await
        .unwrap();
    assert_eq!(rows, 2);
    assert_eq!(epoch(&restored).await, 0);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn quarantine_is_idempotent_and_only_the_owner_can_change_it() {
    let restored = side().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    restore::quarantine(&restored.db.owner).await.unwrap();
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    let refused = sqlx::query("UPDATE service_state SET quarantined = false")
        .execute(&restored.db.api)
        .await
        .unwrap_err();
    assert_eq!(common::sqlstate(&refused).as_deref(), Some("42501"));
    let deleted = sqlx::query("DELETE FROM service_state")
        .execute(&restored.db.owner)
        .await
        .unwrap_err();
    assert_eq!(common::sqlstate(&deleted).as_deref(), Some("42501"));
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    restored.db.finish().await;
}

#[tokio::test]
async fn replaying_the_ledger_hides_revoked_content_and_reopens_the_service() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    assert_eq!(export.revocations.len(), 2);

    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    assert!(report.released);

    assert!(!restore::is_quarantined(&restored.db.owner).await.unwrap());
    assert_eq!(epoch(&restored).await, epoch(&live).await);
    assert_eq!(visible(&restored).await, Vec::<String>::new());
    // The purge of the bodies is queued for kb-worker, which may run while quarantined.
    let purges: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox WHERE kind = 'purge' AND state <> 'done'")
            .fetch_one(&restored.db.owner)
            .await
            .unwrap();
    assert_eq!(purges, 2);
    // The service takes writes again.
    let (status, body) = post_json(
        &restored.router,
        "/v1/ingest",
        Some(&restored.connector),
        &ingest_request(&[ingest_item("issue-3", "content of issue-3")]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(visible(&restored).await, ["issue-3"]);

    // A second replay has nothing left to do and changes nothing.
    let again = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert_eq!(again.replayed, 0);
    assert_eq!(epoch(&restored).await, 2);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_that_is_not_confirmed_current_replays_but_stays_quarantined() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, false)
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert_eq!(report.blockers, [Blocker::NotConfirmedCurrent]);
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    let (status, _) = query(&restored).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // Running it again with the confirmation lifts it: nothing is replayed twice.
    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert_eq!(report.replayed, 0);
    assert!(report.released);
    assert_eq!(visible(&restored).await, Vec::<String>::new());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_with_a_missing_epoch_replays_nothing_and_stays_quarantined() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let mut export = restore::export_ledger(&live.db.owner).await.unwrap();
    // The first revocation is missing from the copy.
    export.revocations.retain(|r| r.policy_epoch != 1);

    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert_eq!(report.replayed, 0);
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::LedgerGap { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    assert_eq!(epoch(&restored).await, 0);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_older_than_the_restored_database_stays_quarantined() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    // The export is from before the two revocations, the restored database is past them.
    let stale = restore::export_ledger(&restored.db.owner).await.unwrap();
    let full = restore::export_ledger(&live.db.owner).await.unwrap();
    restore::replay(&restored.db.owner, &full, false)
        .await
        .unwrap();

    let report = restore::replay(&restored.db.owner, &stale, true)
        .await
        .unwrap();
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::ExportOlderThanDatabase { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_binding_the_backup_does_not_have_keeps_the_database_quarantined() {
    let (live, restored) = live_and_restored().await;
    // A binding created and revoked after the backup: the restored database cannot hold its ledger row.
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&live.db.owner)
        .await
        .unwrap();
    live.db
        .binding(
            repository,
            "tracker-new",
            ("tracker", "tracker-new.example.invalid"),
            3600,
        )
        .await;
    let (status, body) = post_json(
        &live.router,
        "/v1/revoke",
        Some(&live.policy),
        &json!({
            "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-new",
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::BindingMissing { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_repository_missing_from_the_export_keeps_the_database_quarantined() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let mut export = restore::export_ledger(&live.db.owner).await.unwrap();
    export.repositories.clear();
    export.revocations.clear();

    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::RepositoryNotInExport { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_repository_created_after_the_backup_is_not_a_blocker() {
    let (live, restored) = live_and_restored().await;
    live.db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-new")
        .await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    assert_eq!(export.repositories.len(), 2);

    let report = restore::replay(&restored.db.owner, &export, true)
        .await
        .unwrap();
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    assert!(report.released);
    live.db.finish().await;
    restored.db.finish().await;
}

#[test]
fn an_export_file_round_trips_and_refuses_an_unknown_schema() {
    let text = r#"{"schema":"ledger-export/v1","repositories":[],"revocations":[]}"#;
    let export = LedgerExport::from_json(text).unwrap();
    assert_eq!(
        LedgerExport::from_json(&export.to_json().unwrap()).unwrap(),
        export
    );
    assert!(
        LedgerExport::from_json(
            r#"{"schema":"ledger-export/v2","repositories":[],"revocations":[]}"#
        )
        .is_err()
    );
    assert!(LedgerExport::from_json("not json").is_err());
}
