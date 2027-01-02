#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Delete tombstones (#148) through `POST /v1/ingest`, the real router and a real database. A
//! delete goes through the purge path of a revocation and is recorded as `deleted`; unlike a
//! revocation, an object that the source recreates is readable again, and a late older write does
//! not bring back what was deleted. The data is synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};

struct World {
    db: TestDb,
    connector: String,
    west_connector: String,
    reader: String,
    policy: String,
    router: Router,
}

async fn world() -> World {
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
    World {
        connector: db.connector("tenant-a", east).await,
        west_connector: db.connector("tenant-a", west).await,
        reader: db
            .reader("tenant-a", repository, &["review"], &["self"])
            .await,
        policy: db.policy("tenant-a", repository).await,
        router: app(&db, 5000),
        db,
    }
}

/// `seconds_ago` before one fixed moment of the test run, so two calls with one number give one
/// timestamp (`ago` moves on with the clock, and the ordering rule compares to the second).
fn at(seconds_ago: i64) -> String {
    static BASE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(|| time::OffsetDateTime::now_utc().unix_timestamp());
    kb_contract::Timestamp::from_unix(base - seconds_ago).to_string()
}

/// An item of `tracker-east`, retrieved `retrieved` seconds ago, at `revision`.
fn item(native_id: &str, revision: &str, retrieved: i64) -> Value {
    let mut item = ingest_item(native_id, &format!("content of {native_id} at {revision}"));
    item["object"]["revision"] = json!(revision);
    item["retrieved_at"] = json!(at(retrieved));
    item["content_digest"] = json!(format!("sha256:{}", revision.repeat(64)[..64].to_owned()));
    item
}

fn delete(native_id: &str, observed: i64) -> Value {
    json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id},
        "observed_at": at(observed)
    })
}

fn with_deletes(items: &[Value], deletes: &[Value]) -> Value {
    let mut request = ingest_request(items);
    request["deletes"] = json!(deletes);
    request
}

async fn send(w: &World, request: &Value) -> (StatusCode, Value) {
    post_json(&w.router, "/v1/ingest", Some(&w.connector), request).await
}

async fn send_ok(w: &World, request: &Value) -> Value {
    let (status, body) = send(w, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn drain(w: &World) {
    loop {
        match run_once(&w.db.worker).await.unwrap() {
            Outcome::Idle => return,
            Outcome::Done => {}
            other => panic!("a job did not finish: {other:?}"),
        }
    }
}

/// The (native ID, revision) of what a reader is given, sorted. `text` also goes through search.
async fn visible(w: &World, extra: &Value) -> Vec<(String, String)> {
    let mut request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    let mut seen: Vec<(String, String)> = response
        .items
        .iter()
        .map(|i| {
            (
                i.evidence.object.native_id.as_str().to_owned(),
                i.evidence.object.revision.as_str().to_owned(),
            )
        })
        .collect();
    seen.sort();
    seen
}

fn pair(native_id: &str, revision: &str) -> (String, String) {
    (native_id.to_owned(), revision.to_owned())
}

async fn count(w: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn left_of(w: &World, native_id: &str) -> [i64; 5] {
    let mut left = [0; 5];
    for (slot, (table, filter)) in left.iter_mut().zip([
        ("evidence", "body IS NOT NULL"),
        ("evidence_search", "true"),
        ("claim_sets", "true"),
        ("relation_candidates", "true"),
        ("relations", "true"),
    ]) {
        *slot = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE evidence_id IN \
             (SELECT evidence_id FROM evidence WHERE native_id = $1) AND {filter}"
        )))
        .bind(native_id)
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    }
    left
}

#[tokio::test]
async fn a_delete_hides_the_item_at_once_and_the_purge_removes_what_is_left() {
    let w = world().await;
    let mut gone = item("42", "3", 300);
    gone["relations"] = json!([{
        "from": {"kind": "issue", "id": "42"}, "to": {"kind": "issue", "id": "7"},
        "type": "refers_to", "resolution": "resolved", "confidence": 1.0
    }]);
    send_ok(&w, &ingest_request(&[gone, item("43", "3", 300)])).await;
    drain(&w).await;
    assert_eq!(
        visible(&w, &json!({"text": "content"})).await,
        [pair("42", "3"), pair("43", "3")]
    );
    assert_eq!(left_of(&w, "42").await, [1, 1, 1, 1, 0]);
    let epoch_before = count(&w, "SELECT policy_epoch FROM repositories").await;

    let body = send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    // Reads never return it, before the worker has run.
    assert_eq!(visible(&w, &json!({})).await, [pair("43", "3")]);
    assert_eq!(
        visible(&w, &json!({"text": "content"})).await,
        [pair("43", "3")]
    );
    drain(&w).await;
    assert_eq!(left_of(&w, "42").await, [0, 0, 0, 0, 0]);
    // 43 sent no claims, so it has no claim sets to keep.
    assert_eq!(left_of(&w, "43").await, [1, 1, 0, 0, 0]);
    // The other item is not touched.
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM evidence WHERE native_id = '43' AND body IS NOT NULL"
        )
        .await,
        1
    );

    // Recorded as deleted, in the ledger that revocations use, and the epoch moved.
    let (target, reason, object_type, native_id, revision): (
        String,
        String,
        String,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT target, reason, object_type, native_id, revision FROM revocations \
         WHERE target = 'delete'",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        (&*target, &*reason, &*object_type, &*native_id, revision),
        ("delete", "deleted", "issue", "42", None)
    );
    assert_eq!(
        count(&w, "SELECT policy_epoch FROM repositories").await,
        epoch_before + 1
    );
    assert_eq!(count(&w, "SELECT count(*) FROM revoked_evidence").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_of_an_item_is_not_a_revocation_of_its_binding_or_its_neighbours() {
    let w = world().await;
    send_ok(
        &w,
        &ingest_request(&[item("42", "3", 300), item("420", "3", 300)]),
    )
    .await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    // The binding still accepts writes and reads, and a native ID that only starts alike is kept.
    send_ok(&w, &ingest_request(&[item("44", "3", 100)])).await;
    assert_eq!(
        visible(&w, &json!({})).await,
        [pair("420", "3"), pair("44", "3")]
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target IN ('binding', 'object')"
        )
        .await,
        0
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_recreate_after_the_delete_is_a_new_revision_and_reads_again() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert!(visible(&w, &json!({})).await.is_empty());

    // The source has the object again: retrieved after the delete was seen, at a new revision.
    let body = send_ok(&w, &ingest_request(&[item("42", "4", 100)])).await;
    assert_eq!(body["items"][0]["status"], "created");
    drain(&w).await;
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "4")]);
    assert_eq!(
        visible(&w, &json!({"text": "content"})).await,
        [pair("42", "4")]
    );
    // The old revision stays deleted and stays purged.
    let old_body: i64 = count(
        &w,
        "SELECT count(*) FROM evidence WHERE native_id = '42' AND revision = '3' AND body IS NOT NULL",
    )
    .await;
    assert_eq!(old_body, 0);
    assert_eq!(count(&w, "SELECT count(*) FROM revoked_evidence").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn an_older_write_after_the_delete_is_stored_deleted_and_never_read() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    // A replay of the original and a revision the connector read before the delete was seen, both
    // arriving late.
    let replay = send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    assert_eq!(replay["items"][0]["status"], "unchanged");
    let mut older = item("42", "2", 400);
    older["relations"] = json!([{
        "from": {"kind": "issue", "id": "42"}, "to": {"kind": "issue", "id": "7"},
        "type": "refers_to", "resolution": "resolved", "confidence": 1.0
    }]);
    let late = send_ok(&w, &ingest_request(&[older])).await;
    assert_eq!(late["items"][0]["status"], "created");
    // One read exactly at the time the delete was seen counts as before it.
    let same_second = send_ok(&w, &ingest_request(&[item("42", "5", 200)])).await;
    assert_eq!(same_second["items"][0]["status"], "created");
    drain(&w).await;
    assert!(visible(&w, &json!({})).await.is_empty());
    assert!(visible(&w, &json!({"text": "content"})).await.is_empty());
    assert_eq!(count(&w, "SELECT count(*) FROM revoked_evidence").await, 3);
    assert_eq!(left_of(&w, "42").await, [0, 0, 0, 0, 0]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_that_arrives_first_still_covers_the_older_write_and_not_the_newer() {
    let w = world().await;
    let body = send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    send_ok(
        &w,
        &ingest_request(&[item("42", "3", 300), item("42", "4", 100)]),
    )
    .await;
    drain(&w).await;
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "4")]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_write_newer_than_the_delete_that_arrived_before_it_is_deleted_by_the_delete() {
    // Write first, delete second: the same outcome as delete first.
    let w = world().await;
    send_ok(
        &w,
        &ingest_request(&[item("42", "3", 300), item("42", "4", 100)]),
    )
    .await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "4")]);
    // A later delete, seen after the recreate, takes the recreate away too.
    send_ok(&w, &with_deletes(&[], &[delete("42", 50)])).await;
    assert!(visible(&w, &json!({})).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_delete_again_or_an_older_one_writes_nothing() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    let ledger = count(&w, "SELECT count(*) FROM revocations").await;
    let epoch = count(&w, "SELECT policy_epoch FROM repositories").await;
    for observed in [200, 250, 900] {
        let body = send_ok(&w, &with_deletes(&[], &[delete("42", observed)])).await;
        assert_eq!(
            body["deletes"],
            json!([{"status": "unchanged"}]),
            "{observed}"
        );
    }
    assert_eq!(count(&w, "SELECT count(*) FROM revocations").await, ledger);
    assert_eq!(
        count(&w, "SELECT policy_epoch FROM repositories").await,
        epoch
    );
    // A newer one is a new delete.
    let body = send_ok(&w, &with_deletes(&[], &[delete("42", 100)])).await;
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    w.db.finish().await;
}

#[tokio::test]
async fn deleting_an_object_reaches_what_was_derived_from_it_and_not_a_recreate() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let basis: String =
        sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE native_id = '42'")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    let mut summary = item("summary-42", "3", 250);
    summary["derivation"] = json!({
        "basis": [basis],
        "generator": {"name": "summarizer", "version": "1"},
        "generation": 1
    });
    send_ok(&w, &ingest_request(&[summary])).await;
    drain(&w).await;
    assert_eq!(
        visible(&w, &json!({})).await,
        [pair("42", "3"), pair("summary-42", "3")]
    );

    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert!(visible(&w, &json!({})).await.is_empty());
    drain(&w).await;
    assert_eq!(left_of(&w, "summary-42").await, [0, 0, 0, 0, 0]);
    // Something derived later from the deleted evidence is written deleted.
    let mut late = item("summary-42", "4", 100);
    late["derivation"] = json!({
        "basis": [basis],
        "generator": {"name": "summarizer", "version": "1"},
        "generation": 2
    });
    send_ok(&w, &ingest_request(&[late])).await;
    assert!(visible(&w, &json!({})).await.is_empty());
    // The recreate of the object is not derived from the deleted revision and reads.
    send_ok(&w, &ingest_request(&[item("42", "4", 100)])).await;
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "4")]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_fragment_delete_covers_that_fragment_and_a_delete_without_one_covers_all() {
    let w = world().await;
    let fragment = |id: &str, name: &str| {
        let mut it = item(id, "3", 300);
        it["object"]["fragment"] = json!(name);
        it
    };
    send_ok(
        &w,
        &ingest_request(&[
            item("42", "3", 300),
            fragment("42", "comment-1"),
            fragment("42", "comment-2"),
        ]),
    )
    .await;
    let mut one = delete("42", 200);
    one["object"]["fragment"] = json!("comment-1");
    send_ok(&w, &with_deletes(&[], &[one])).await;
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT e.fragment FROM evidence e WHERE e.native_id = '42' \
         AND NOT EXISTS (SELECT 1 FROM revoked_evidence r WHERE r.evidence_id = e.evidence_id) ORDER BY 1",
    )
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(left, ["", "comment-2"]);
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(count(&w, "SELECT count(*) FROM revoked_evidence").await, 3);
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_does_not_undo_a_revocation_and_a_revocation_still_covers_a_recreate() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let (status, body) = post_json(
        &w.router,
        "/v1/revoke",
        Some(&w.policy),
        &json!({
            "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
            "object": {"type": "issue", "native_id": "42", "revision": "3"},
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    // The object was revoked before the delete: a recreate is still revoked, never undone.
    send_ok(&w, &ingest_request(&[item("42", "4", 100)])).await;
    assert!(visible(&w, &json!({})).await.is_empty());
    // And the ledger keeps the revocation next to the delete.
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target = 'object'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target = 'delete'"
        )
        .await,
        1
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_of_a_revoked_binding_is_refused_like_every_write() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let (status, body) = post_json(
        &w.router,
        "/v1/revoke",
        Some(&w.policy),
        &json!({
            "schema": "revoke-request/v1", "target": "binding", "binding": "tracker-east",
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = send(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target = 'delete'"
        )
        .await,
        0
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_names_the_connectors_own_binding_and_source_only() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let mut other_binding = delete("42", 200);
    other_binding["binding"] = json!("tracker-west");
    let mut other_source = delete("42", 200);
    other_source["source"]["instance"] = json!("tracker-west.example.invalid");
    for bad in [other_binding, other_source] {
        let (status, _) = send(&w, &with_deletes(&[], &[bad])).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // The west connector sends a delete that names east: refused, and east keeps its item.
    let (status, _) = post_json(
        &w.router,
        "/v1/ingest",
        Some(&w.west_connector),
        &with_deletes(&[], &[delete("42", 200)]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "3")]);
    // The same native ID in the other binding is another object, and a delete there leaves east alone.
    let mut west_item = item("42", "3", 300);
    west_item["binding"] = json!("tracker-west");
    west_item["source"]["instance"] = json!("tracker-west.example.invalid");
    let (status, body) = post_json(
        &w.router,
        "/v1/ingest",
        Some(&w.west_connector),
        &ingest_request(&[west_item]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut west_delete = delete("42", 200);
    west_delete["binding"] = json!("tracker-west");
    west_delete["source"]["instance"] = json!("tracker-west.example.invalid");
    let (status, body) = post_json(
        &w.router,
        "/v1/ingest",
        Some(&w.west_connector),
        &with_deletes(&[], &[west_delete]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "3")]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_delete_seen_in_the_future_or_with_a_nul_is_refused_and_writes_nothing() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let future = delete("42", -3600);
    let mut nul = delete("42", 200);
    nul["object"]["native_id"] = json!("4\u{0}2");
    for bad in [future, nul] {
        let (status, _) = send(&w, &with_deletes(&[], &[bad])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // A delete dated a few seconds ahead is clock drift and is accepted.
    let (status, _) = send(&w, &with_deletes(&[], &[delete("42", -10)])).await;
    assert_eq!(status, StatusCode::OK);
    w.db.finish().await;
}

#[tokio::test]
async fn an_empty_request_and_an_empty_delete_list_are_refused() {
    let w = world().await;
    for request in [
        json!({"schema": "ingest-request/v1", "items": []}),
        with_deletes(&[], &[]),
        with_deletes(&[item("42", "3", 300)], &[]),
    ] {
        let (status, _) = send(&w, &request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{request}");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn items_deletes_and_the_cursor_commit_together_or_not_at_all() {
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    let mut request = with_deletes(&[item("43", "3", 100)], &[delete("42", 200)]);
    request["checkpoint"] = json!({"after": 0, "advance_to": "page-1"});
    let body = send_ok(&w, &request).await;
    assert_eq!(body["checkpoint"], json!({"seq": 1, "position": "page-1"}));
    assert_eq!(body["items"][0]["status"], "created");
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    assert_eq!(visible(&w, &json!({})).await, [pair("43", "3")]);

    // A stale fence: nothing is written, the delete included.
    let mut stale = with_deletes(&[], &[delete("43", 50)]);
    stale["checkpoint"] = json!({"after": 0, "advance_to": "page-1"});
    let (status, _) = send(&w, &stale).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(visible(&w, &json!({})).await, [pair("43", "3")]);

    // An item that conflicts (same revision, another digest) rolls the delete and the cursor back.
    let mut clash = item("43", "3", 100);
    clash["content_digest"] = json!(format!("sha256:{}", "f".repeat(64)));
    let mut request = with_deletes(&[clash], &[delete("43", 50)]);
    request["checkpoint"] = json!({"after": 1, "advance_to": "page-2"});
    let (status, _) = send(&w, &request).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(visible(&w, &json!({})).await, [pair("43", "3")]);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target = 'delete'"
        )
        .await,
        1
    );
    assert_eq!(count(&w, "SELECT seq FROM sync_cursors").await, 1);

    // A delete-only page with a fence check and no advance answers the cursor and the statuses.
    let mut only = with_deletes(&[], &[delete("43", 50)]);
    only["checkpoint"] = json!({"after": 1});
    let body = send_ok(&w, &only).await;
    assert_eq!(body["checkpoint"]["seq"], 1);
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    assert!(visible(&w, &json!({})).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn an_item_and_a_delete_of_one_object_in_one_request_follow_the_same_rule() {
    let w = world().await;
    // Older than the delete: deleted. Newer: kept. The order inside the request does not matter.
    let body = send_ok(
        &w,
        &with_deletes(
            &[item("42", "4", 100), item("42", "3", 300)],
            &[delete("42", 200)],
        ),
    )
    .await;
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "4")]);
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_revision_sent_again_after_a_delete_stays_deleted() {
    // An evidence row is never rewritten: the same identity is `unchanged` and stays deleted, so a
    // recreate needs a revision the service has not stored (see contracts/README.md).
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    let body = send_ok(&w, &ingest_request(&[item("42", "3", 100)])).await;
    assert_eq!(body["items"][0]["status"], "unchanged");
    assert!(visible(&w, &json!({})).await.is_empty());
    w.db.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_racing_with_a_delete_never_leave_an_older_revision_readable() {
    // The delete walks what exists; a write in flight that it can not see is stored live unless the
    // two exclude each other (the delete takes the repository's exclusive lock). Older revisions
    // race with the delete, in many rounds, and none may be readable after the last one lands.
    let w = world().await;
    for round in 0..8 {
        let native_id = format!("r{round}");
        let older: Vec<Value> = (0..6)
            .map(|n| item(&native_id, &format!("{}", n + 1), 300 + n))
            .collect();
        let mut tasks = Vec::new();
        for one in older {
            let (router, token) = (w.router.clone(), w.connector.clone());
            tasks.push(tokio::spawn(async move {
                post_json(&router, "/v1/ingest", Some(&token), &ingest_request(&[one])).await
            }));
        }
        let (router, token) = (w.router.clone(), w.connector.clone());
        let request = with_deletes(&[], &[delete(&native_id, 200)]);
        tasks.push(tokio::spawn(async move {
            post_json(&router, "/v1/ingest", Some(&token), &request).await
        }));
        for task in tasks {
            let (status, body) = task.await.unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM evidence e WHERE e.native_id = $1 AND NOT EXISTS \
             (SELECT 1 FROM revoked_evidence r WHERE r.evidence_id = e.evidence_id)",
        )
        .bind(&native_id)
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        assert_eq!(live, 0, "round {round}");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn a_retrieved_at_more_than_a_minute_ahead_is_refused_and_a_few_seconds_is_not() {
    // A revision dated after a later delete would survive it, so `retrieved_at` has the cap of
    // `observed_at` and `acl_checked_at`.
    let w = world().await;
    // The real clock, not `at`: the cap is measured against the database clock now.
    let mut ahead = item("42", "3", 0);
    ahead["retrieved_at"] = json!(ago(-61));
    let (status, _) = send(&w, &ingest_request(&[ahead])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(count(&w, "SELECT count(*) FROM evidence").await, 0);
    let mut near = item("42", "3", 0);
    near["retrieved_at"] = json!(ago(-30));
    let (status, body) = send(&w, &ingest_request(&[near])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    w.db.finish().await;
}

#[tokio::test]
async fn resending_a_delete_purges_covered_evidence_an_older_binary_stored_live() {
    // A kb-api older than 0012 ignores delete rows and stores a late older write live. The resend
    // adds no row for the repeat but still walks what the existing row covers.
    let w = world().await;
    send_ok(&w, &ingest_request(&[item("42", "3", 300)])).await;
    send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    let east: i64 = sqlx::query_scalar(
        "SELECT binding_id FROM source_bindings WHERE binding_key = 'tracker-east'",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    // The old binary's write: retrieved two hours ago, so the delete covers it, yet not revoked.
    let stray = w.db.put_evidence(east, "42", "stale body").await;
    assert_eq!(visible(&w, &json!({})).await, [pair("42", "1")]);
    let ledger = count(
        &w,
        "SELECT count(*) FROM revocations WHERE target = 'delete'",
    )
    .await;
    let epoch = count(&w, "SELECT policy_epoch FROM repositories").await;

    let body = send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(body["deletes"], json!([{"status": "deleted"}]));
    assert!(visible(&w, &json!({})).await.is_empty());
    let revoked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM revoked_evidence WHERE evidence_id = $1")
            .bind(&stray)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(revoked, 1);
    drain(&w).await;
    assert_eq!(left_of(&w, "42").await, [0, 0, 0, 0, 0]);
    // The repeat took an epoch, with a ledger row of the same time; the next resend changes nothing.
    assert_eq!(
        count(&w, "SELECT policy_epoch FROM repositories").await,
        epoch + 1
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM revocations WHERE target = 'delete'"
        )
        .await,
        ledger + 1
    );
    let again = send_ok(&w, &with_deletes(&[], &[delete("42", 200)])).await;
    assert_eq!(again["deletes"], json!([{"status": "unchanged"}]));
    assert_eq!(
        count(&w, "SELECT policy_epoch FROM repositories").await,
        epoch + 1
    );
    w.db.finish().await;
}
