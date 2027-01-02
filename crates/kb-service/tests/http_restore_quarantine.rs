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
use kb_service::restore::{self, Blocker, LedgerExport, ReplayOptions};
use serde_json::{Value, json};

/// Both confirmations given, and two generation numbers reserved per repository.
fn opts(confirm_current: bool) -> ReplayOptions {
    ReplayOptions {
        confirm_current,
        sources_rechecked: true,
        reserve_generations: 2,
    }
}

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
    // Own repository IDs: the live and the restored database must not share numeric IDs, so that
    // a replay that mapped by ID would fail.
    let db = TestDb::migrated_with_own_repository_ids().await;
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

    let report = restore::replay(&restored.db.owner, &export, opts(true))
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

    // A database that is open again is no restored database: a second replay is refused and
    // changes nothing.
    let again = restore::replay(&restored.db.owner, &export, opts(true)).await;
    assert!(matches!(again, Err(restore::RestoreError::NotQuarantined)));
    assert_eq!(epoch(&restored).await, 2);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_that_is_not_confirmed_current_replays_but_stays_quarantined() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, opts(false))
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert_eq!(report.blockers, [Blocker::NotConfirmedCurrent]);
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    let (status, _) = query(&restored).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // Running it again with the confirmation lifts it: nothing is replayed twice.
    let report = restore::replay(&restored.db.owner, &export, opts(true))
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

    let report = restore::replay(&restored.db.owner, &export, opts(true))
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
    restore::replay(&restored.db.owner, &full, opts(false))
        .await
        .unwrap();

    let report = restore::replay(&restored.db.owner, &stale, opts(true))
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

    let report = restore::replay(&restored.db.owner, &export, opts(true))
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

    let report = restore::replay(&restored.db.owner, &export, opts(true))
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

    let report = restore::replay(&restored.db.owner, &export, opts(true))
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

async fn ledger_rows(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revocations")
        .fetch_one(&side.db.owner)
        .await
        .unwrap()
}

async fn repository_id(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&side.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_two_databases_use_different_numeric_ids_and_the_replay_maps_by_natural_key() {
    let (live, restored) = live_and_restored().await;
    assert_ne!(repository_id(&live).await, repository_id(&restored).await);
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert!(report.released, "{:?}", report.blockers);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_restored_ledger_that_differs_from_the_export_stays_quarantined() {
    let live = side().await;
    let restored = side().await;
    // Same epoch, another history: the backup's epoch 1 revoked issue-2, the live one issue-1.
    revoke_on(&live, "issue-1").await;
    revoke_on(&live, "issue-2").await;
    revoke_on(&restored, "issue-2").await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert_eq!(report.replayed, 0);
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::LedgerDiverged { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    assert_eq!(ledger_rows(&restored).await, 1);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn two_replays_at_once_apply_each_revocation_once() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let (a, b) = tokio::join!(
        restore::replay(&restored.db.owner, &export, opts(true)),
        restore::replay(&restored.db.owner, &export, opts(true)),
    );
    // One runs; the other is refused while it runs, or finds nothing left to do.
    let mut replayed = 0;
    for outcome in [a, b] {
        match outcome {
            Ok(report) => {
                assert!(report.blockers.is_empty(), "{:?}", report.blockers);
                replayed += report.replayed;
            }
            Err(error) => assert!(matches!(error, restore::RestoreError::Busy), "{error}"),
        }
    }
    assert_eq!(replayed, 2);
    assert_eq!(ledger_rows(&restored).await, 2);
    assert_eq!(epoch(&restored).await, 2);
    assert!(!restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_revocation_that_lost_the_epoch_writes_nothing() {
    let restored = side().await;
    let repository = repository_id(&restored).await;
    let scope = kb_service::TenantScope::for_tests("tenant-a");
    let request: kb_contract::RevokeRequest = decode(&revoke_object("issue-1")).unwrap();
    let pool = &restored.db.owner;
    let done = kb_service::db::revoke::revoke_expecting(&scope, pool, repository, &request, 1)
        .await
        .unwrap();
    assert_eq!(done.policy_epoch, 1);
    // A second run that computed the same plan: epoch 1 is taken, so it must not write.
    let again =
        kb_service::db::revoke::revoke_expecting(&scope, pool, repository, &request, 1).await;
    assert!(matches!(
        again,
        Err(kb_service::db::revoke::RevokeError::EpochMoved)
    ));
    assert_eq!(ledger_rows(&restored).await, 1);
    assert_eq!(epoch(&restored).await, 1);
    restored.db.finish().await;
}

#[tokio::test]
async fn a_revocation_that_lands_during_the_replay_stops_it_and_keeps_the_quarantine() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let repository = repository_id(&restored).await;
    let binding: i64 = sqlx::query_scalar(
        "SELECT binding_id FROM source_bindings WHERE binding_key = 'tracker-east'",
    )
    .fetch_one(&restored.db.owner)
    .await
    .unwrap();

    // Hold the repository lock, so the replay has planned its work and waits inside its first
    // revocation; then take epoch 1 ourselves and let go.
    let mut tx = restored.db.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.revocation:' || $1::text, 0))")
        .bind(repository)
        .execute(&mut *tx)
        .await
        .unwrap();
    let pool = restored.db.owner.clone();
    let task = tokio::spawn(async move { restore::replay(&pool, &export, opts(true)).await });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    sqlx::query(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'another writer (synthetic)', now())",
    )
    .bind(repository)
    .bind(binding)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let report = task.await.unwrap().unwrap();
    assert_eq!(report.replayed, 0);
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::EpochMismatch { .. }]
    ));
    assert!(!report.released);
    // Nothing of the replay was written: the only row is the other writer's.
    assert_eq!(ledger_rows(&restored).await, 1);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_state_that_cannot_be_read_refuses_with_500() {
    let restored = side().await;
    sqlx::query("REVOKE SELECT (quarantined) ON service_state FROM kb_api")
        .execute(&restored.db.owner)
        .await
        .unwrap();
    let (status, body) = query(&restored).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({"error": "internal_error"}));
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_file_is_private_complete_and_never_overwritten() {
    use std::os::unix::fs::PermissionsExt;
    let live = side().await;
    revoke_on(&live, "issue-1").await;
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.json");

    export.write_new(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(LedgerExport::from_json(&text).unwrap(), export);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // A second export to the same name is refused and leaves the first one as it was.
    let empty = LedgerExport::from_json(
        r#"{"schema":"ledger-export/v1","repositories":[],"revocations":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        empty.write_new(&path),
        Err(restore::RestoreError::FileExists)
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    // A different failure has its own error, and no temporary file is left behind.
    let missing = dir.path().join("no-such-dir").join("ledger.json");
    assert!(matches!(
        export.write_new(&missing),
        Err(restore::RestoreError::FileWrite)
    ));
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["ledger.json"]);
    live.db.finish().await;
}

/// The connector of `side` tells the service that `native_id` is gone from its source at
/// `observed_at`.
async fn delete_on(side: &Side, native_id: &str, observed_at: &str) {
    let mut request = ingest_request(&[]);
    request["deletes"] = json!([{
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id},
        "observed_at": observed_at
    }]);
    let (status, body) =
        post_json(&side.router, "/v1/ingest", Some(&side.connector), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
}

#[tokio::test]
async fn a_delete_after_the_backup_is_replayed_through_the_delete_path() {
    let live = side().await;
    let restored = side().await;
    let observed_at = ago(10);
    delete_on(&live, "issue-1", &observed_at).await;
    // A revocation after the delete: both kinds replay together, in epoch order.
    revoke_on(&live, "issue-2").await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let rows: Vec<_> = export
        .revocations
        .iter()
        .map(|r| (r.policy_epoch, r.target.as_str(), r.revision.clone()))
        .collect();
    assert_eq!(
        rows,
        [(1, "delete", None), (2, "object", Some("3".to_owned()))]
    );
    assert_eq!(export.revocations[0].reason, "deleted");
    assert_eq!(export.revocations[0].effective_at, observed_at);

    // Reads are refused while quarantined, and the deleted item is unreadable once it lifts.
    assert_eq!(query(&restored).await.0, StatusCode::SERVICE_UNAVAILABLE);
    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    assert!(report.released);
    assert_eq!(visible(&restored).await, Vec::<String>::new());
    // The restored ledger holds the same two rows, and both pieces of evidence have a purge job.
    let again = restore::export_ledger(&restored.db.owner).await.unwrap();
    assert_eq!(again.revocations.len(), 2);
    assert_eq!(again.revocations[0].target, "delete");
    assert_eq!(again.revocations[0].effective_at, observed_at);
    assert_eq!(epoch(&restored).await, 2);
    let purges: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox WHERE kind = 'purge' AND state <> 'done'")
            .fetch_one(&restored.db.owner)
            .await
            .unwrap();
    assert_eq!(purges, 2);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_delete_alone_hides_only_the_deleted_item() {
    let live = side().await;
    let restored = side().await;
    delete_on(&live, "issue-1", &ago(10)).await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert!(report.released, "{:?}", report.blockers);
    assert_eq!(visible(&restored).await, ["issue-2"]);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_restored_delete_row_that_differs_from_the_export_stays_quarantined() {
    let live = side().await;
    let restored = side().await;
    // The backup's epoch 1 is a delete of the same object seen at another time.
    delete_on(&live, "issue-1", &ago(10)).await;
    delete_on(&restored, "issue-1", &ago(20)).await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::LedgerDiverged { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

// ---- the second review round (#160) ----

type Held = sqlx::Transaction<'static, sqlx::Postgres>;

/// Holds the exclusive advisory lock of a repository, as a revocation does, until the returned
/// transaction ends.
async fn hold_repository_lock(side: &Side, repository: i64) -> Held {
    let mut tx = side.db.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.revocation:' || $1::text, 0))")
        .bind(repository)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// Polls `pg_locks` until some session waits for the advisory lock `prefix || arg` (bounded: 10 s).
async fn wait_for_waiter(side: &Side, prefix: &str, arg: &str) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND ((classid::bigint << 32) | objid::bigint) = hashtextextended($1 || $2, 0)",
        )
        .bind(prefix)
        .bind(arg)
        .fetch_one(&side.db.owner)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("nobody waits for {prefix}{arg}");
}

/// The same revocation request on both sides, with one `effective_at`, so the two ledgers agree.
async fn revoke_same_on(sides: [&Side; 2], native_id: &str) {
    let request = revoke_object(native_id);
    for side in sides {
        let (status, body) =
            post_json(&side.router, "/v1/revoke", Some(&side.policy), &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn a_replay_refuses_a_database_that_is_not_quarantined_and_writes_nothing() {
    let (live, restored) = live_and_restored().await;
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    // Never declared: the database is open.
    let refused = restore::replay(&restored.db.owner, &export, opts(true)).await;
    assert!(matches!(
        refused,
        Err(restore::RestoreError::NotQuarantined)
    ));
    assert_eq!(ledger_rows(&restored).await, 0);
    assert_eq!(epoch(&restored).await, 0);
    // A missing state row is refused as well, and still writes nothing.
    sqlx::query("ALTER TABLE service_state DISABLE TRIGGER keep_append_only")
        .execute(&restored.db.owner)
        .await
        .unwrap();
    sqlx::query("DELETE FROM service_state")
        .execute(&restored.db.owner)
        .await
        .unwrap();
    assert!(
        restore::replay(&restored.db.owner, &export, opts(true))
            .await
            .is_err()
    );
    assert_eq!(ledger_rows(&restored).await, 0);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn without_the_source_recheck_everything_else_passing_still_does_not_release() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let options = ReplayOptions {
        sources_rechecked: false,
        ..opts(true)
    };
    let report = restore::replay(&restored.db.owner, &export, options)
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert_eq!(report.blockers, [Blocker::SourcesNotRechecked]);
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    assert_eq!(query(&restored).await.0, StatusCode::SERVICE_UNAVAILABLE);

    // With the statement it opens.
    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert!(report.released, "{:?}", report.blockers);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn the_release_fences_every_snapshot_and_reserves_generation_numbers() {
    let (live, restored) = live_and_restored().await;
    let repository = repository_id(&restored).await;
    sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, repeat('a', 40))")
        .bind(repository)
        .execute(&restored.db.owner)
        .await
        .unwrap();
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    // Not released: nothing about snapshots changes.
    let held_back = ReplayOptions {
        sources_rechecked: false,
        ..opts(true)
    };
    restore::replay(&restored.db.owner, &export, held_back)
        .await
        .unwrap();
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM snapshots ORDER BY generation")
        .fetch_all(&restored.db.owner)
        .await
        .unwrap();
    assert_eq!(states, ["building"]);

    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert!(report.released, "{:?}", report.blockers);
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM snapshots ORDER BY generation")
        .fetch_all(&restored.db.owner)
        .await
        .unwrap();
    // The snapshot of the backup and the two reserved numbers, all fenced.
    assert_eq!(states, ["fenced", "fenced", "fenced"]);
    let last: i64 = sqlx::query_scalar("SELECT last_generation FROM repositories")
        .fetch_one(&restored.db.owner)
        .await
        .unwrap();
    assert_eq!(last, 3);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_replay_derives_revoked_evidence_again_from_the_restored_lineage() {
    let (live, restored) = live_and_restored().await;
    let ids = |side: &Side| {
        let pool = side.db.owner.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT evidence_id FROM revoked_evidence ORDER BY 1")
                .fetch_all(&pool)
                .await
                .unwrap()
        }
    };
    assert!(ids(&restored).await.is_empty());
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    // The export carries the ledger only: revoked_evidence is not in it.
    assert!(!export.to_json().unwrap().contains("revoked_evidence"));
    restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert_eq!(ids(&restored).await, ids(&live).await);
    assert_eq!(ids(&restored).await.len(), 2);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_repository_created_after_the_backup_with_revocations_blocks_the_release() {
    let (live, restored) = live_and_restored().await;
    // repo-new exists only in the live database, and a binding of it was revoked there.
    let new = live
        .db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-new")
        .await;
    live.db
        .binding(
            new,
            "tracker-new",
            ("tracker", "tracker-new.example.invalid"),
            3600,
        )
        .await;
    let policy = live.db.policy("tenant-a", new).await;
    let (status, body) = post_json(
        &live.router,
        "/v1/revoke",
        Some(&policy),
        &json!({
            "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-new",
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    let report = restore::replay(&restored.db.owner, &export, opts(true))
        .await
        .unwrap();
    assert_eq!(report.replayed, 2);
    assert_eq!(
        report.blockers,
        [Blocker::RepositoryNotRestored { policy_epoch: 1 }]
    );
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_row_that_takes_the_final_epoch_before_the_release_blocks_it() {
    let live = side().await;
    let restored = side().await;
    // Both ledgers hold the same epoch 1: nothing is left to replay, so the replay goes straight to
    // its final check.
    revoke_same_on([&live, &restored], "issue-1").await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let repository = repository_id(&restored).await;
    let binding: i64 = sqlx::query_scalar(
        "SELECT binding_id FROM source_bindings WHERE binding_key = 'tracker-east'",
    )
    .fetch_one(&restored.db.owner)
    .await
    .unwrap();

    // The final check waits for the repository lock. While it does, another writer takes epoch 2.
    let mut tx = hold_repository_lock(&restored, repository).await;
    let pool = restored.db.owner.clone();
    let task = tokio::spawn(async move { restore::replay(&pool, &export, opts(true)).await });
    wait_for_waiter(&restored, "kb.revocation:", &repository.to_string()).await;
    sqlx::query(
        "INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
         VALUES ($1, $2, 'binding', 'another writer (synthetic)', now())",
    )
    .bind(repository)
    .bind(binding)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let report = task.await.unwrap().unwrap();
    assert!(matches!(
        report.blockers.as_slice(),
        [Blocker::EpochMismatch { .. }]
    ));
    assert!(!report.released);
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_quarantine_declared_during_a_replay_waits_and_wins() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let repository = repository_id(&restored).await;

    // The replay stops at its first revocation, waiting for the repository lock.
    let tx = hold_repository_lock(&restored, repository).await;
    let pool = restored.db.owner.clone();
    let replay = tokio::spawn(async move { restore::replay(&pool, &export, opts(true)).await });
    wait_for_waiter(&restored, "kb.revocation:", &repository.to_string()).await;
    // A second declaration arrives now: it must wait for the replay, not slip in between.
    let pool = restored.db.owner.clone();
    let declare = tokio::spawn(async move { restore::quarantine(&pool).await });
    wait_for_waiter(&restored, "kb.restore.replay:", &restored.db.schema).await;
    assert!(!declare.is_finished());
    tx.commit().await.unwrap();

    let report = replay.await.unwrap().unwrap();
    assert!(report.released, "{:?}", report.blockers);
    declare.await.unwrap().unwrap();
    // The release had happened; the declaration came after it and the database is closed again.
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn a_cancelled_replay_does_not_block_the_next_one() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();
    let repository = repository_id(&restored).await;

    let tx = hold_repository_lock(&restored, repository).await;
    let pool = restored.db.owner.clone();
    let copy = export.clone();
    let replay = tokio::spawn(async move { restore::replay(&pool, &copy, opts(true)).await });
    wait_for_waiter(&restored, "kb.revocation:", &repository.to_string()).await;
    // The caller gives up while the replay holds its lock.
    replay.abort();
    assert!(replay.await.unwrap_err().is_cancelled());
    tx.commit().await.unwrap();

    // The same pool: the lock died with the cancelled run (the server notices the closed
    // connection a moment later, so a first attempt may still find it held).
    let mut report = None;
    for _ in 0..100 {
        match restore::replay(&restored.db.owner, &export, opts(true)).await {
            Err(restore::RestoreError::Busy) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            other => {
                report = Some(other.unwrap());
                break;
            }
        }
    }
    let report = report.expect("the lock was never released");
    assert!(report.released, "{:?}", report.blockers);
    assert_eq!(epoch(&restored).await, 2);
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn an_export_with_a_repeated_epoch_is_refused_before_any_write() {
    let (live, restored) = live_and_restored().await;
    restore::quarantine(&restored.db.owner).await.unwrap();
    let export = restore::export_ledger(&live.db.owner).await.unwrap();

    // A conflicting second row at epoch 1, beside the true one.
    let mut twice = export.clone();
    let mut other = twice.revocations[0].clone();
    other.reason = "another story (synthetic)".to_owned();
    twice.revocations.push(other);
    let refused = restore::replay(&restored.db.owner, &twice, opts(true)).await;
    assert!(matches!(refused, Err(restore::RestoreError::Export(_))));
    // The same for a repository listed twice.
    let mut listed_twice = export.clone();
    listed_twice
        .repositories
        .push(export.repositories[0].clone());
    assert!(matches!(
        restore::replay(&restored.db.owner, &listed_twice, opts(true)).await,
        Err(restore::RestoreError::Export(_))
    ));
    assert_eq!(ledger_rows(&restored).await, 0);
    assert_eq!(epoch(&restored).await, 0);

    // Also when the restored database holds that epoch already.
    restore::replay(&restored.db.owner, &export, opts(false))
        .await
        .unwrap();
    assert_eq!(ledger_rows(&restored).await, 2);
    let refused = restore::replay(&restored.db.owner, &twice, opts(true)).await;
    assert!(matches!(refused, Err(restore::RestoreError::Export(_))));
    assert!(restore::is_quarantined(&restored.db.owner).await.unwrap());
    live.db.finish().await;
    restored.db.finish().await;
}

#[tokio::test]
async fn the_quarantine_lookup_counts_against_a_querys_deadline() {
    let side = side().await;
    // Hold the state row hostage for half a second: the lookup waits, then succeeds.
    let mut tx = side.db.owner.begin().await.unwrap();
    sqlx::query("LOCK TABLE service_state IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let router = side.router.clone();
    let reader = side.reader.clone();
    let request = query_request(
        "repo-17",
        &json!({"recipients": [{"type": "person"}], "deadline_ms": 200}),
    );
    let started = std::time::Instant::now();
    let task =
        tokio::spawn(async move { post_json(&router, "/v1/query", Some(&reader), &request).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    tx.commit().await.unwrap();
    let (status, body) = task.await.unwrap();
    // The 200 ms were spent before the query began: the same 503 as any deadline that passes
    // before authorization, not a full answer with a fresh budget.
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body, json!({"error": "unavailable"}));
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    side.db.finish().await;
}
