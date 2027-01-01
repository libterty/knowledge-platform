#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Revoked evidence stays gone after a snapshot rebuild (#3, criterion 2). Everything goes through
//! the real router (ingest, revoke, rebuild, query), the real worker and a real database. Each test
//! revokes in one order relative to the rebuild and then looks for the revoked evidence in the
//! relations of the new generation and in every kind of query: pinned and not pinned, with and
//! without objects. The data is synthetic.
//!
//! What the queries must not show is looked for in the whole response body, not only in the items:
//! a title, a locator, a count or a gap that names the revoked object would be found there. That
//! means its native ID and also its evidence ID (which a live item could carry, for example in a
//! derivation basis).

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post_json, query_request};
use kb_contract::schema_tag::decode;
use kb_contract::{IngestResponse, IngestStatus, QueryResponse, RebuildResponse};
use kb_service::TenantScope;
use kb_service::db::snapshots::{materialize, publish};
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};
use std::time::Duration;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The native ID of what is revoked. Every place it could show up contains this text.
const SECRET: &str = "secret-7";

struct World {
    db: TestDb,
    router: Router,
    east: String,
    west: String,
    reader: String,
    policy: String,
    operator: String,
}

/// tenant-a, repo-17 with two bindings, a connector of each, a reader, a policy client and an operator.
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
    let east = db.connector("tenant-a", east).await;
    let west = db.connector("tenant-a", west).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;
    let policy = db.policy("tenant-a", repository).await;
    let operator = db.operator("tenant-a", repository).await;
    let router = app(&db, 5000);
    World {
        db,
        router,
        east,
        west,
        reader,
        policy,
        operator,
    }
}

/// An item of `binding` (`tracker-east` or `tracker-west`), with the edges it claims as
/// `(from issue, to issue)` pairs.
fn item(binding: &str, native_id: &str, edges: &[(&str, &str)]) -> Value {
    let mut item = ingest_item(native_id, &format!("content of {native_id}"));
    if binding == "tracker-west" {
        item["binding"] = json!("tracker-west");
        item["source"]["instance"] = json!("tracker-west.example.invalid");
        item["locator"] = json!(format!(
            "https://tracker-west.example.invalid/issues/{native_id}"
        ));
    }
    item["relations"] = edges
        .iter()
        .map(|(from, to)| {
            json!({
                "from": {"kind": "issue", "id": from},
                "to": {"kind": "issue", "id": to},
                "type": "refers_to",
                "resolution": "resolved",
                "confidence": 1.0
            })
        })
        .collect();
    item
}

fn derived_from(mut item: Value, basis: &[&str]) -> Value {
    item["derivation"] = json!({
        "basis": basis,
        "generator": {"name": "summarizer", "version": "1"},
        "generation": 1
    });
    item
}

fn token<'a>(w: &'a World, binding: &str) -> &'a str {
    if binding == "tracker-west" {
        &w.west
    } else {
        &w.east
    }
}

async fn ingest(w: &World, binding: &str, items: &[Value]) -> (StatusCode, Value) {
    post_json(
        &w.router,
        "/v1/ingest",
        Some(token(w, binding)),
        &ingest_request(items),
    )
    .await
}

async fn ingest_ok(w: &World, binding: &str, items: &[Value]) -> Vec<IngestStatus> {
    let (status, body) = ingest(w, binding, items).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    decode::<IngestResponse>(&body)
        .unwrap()
        .items
        .iter()
        .map(|i| i.status)
        .collect()
}

fn revoke_object_body(binding: &str, native_id: &str) -> Value {
    json!({
        "schema": "revoke-request/v1", "target": "object", "binding": binding,
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "reason": "owner request (synthetic)", "effective_at": ago(5)
    })
}

fn revoke_binding_body(binding: &str) -> Value {
    json!({
        "schema": "revoke-request/v1", "target": "binding", "binding": binding,
        "reason": "owner request (synthetic)", "effective_at": ago(5)
    })
}

async fn revoke(w: &World, body: &Value) {
    let (status, response) = post_json(&w.router, "/v1/revoke", Some(&w.policy), body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

/// Asks for a rebuild of the default branch. The build job is queued, not run.
async fn request_rebuild(w: &World) -> i64 {
    let (status, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &json!({
            "schema": "rebuild-request/v1",
            "repo": {"org": "example-org", "provider_instance": "scm.example.invalid", "repository": "repo-17"},
            "revision": SHA, "default": true,
            "reason": "after a revocation (synthetic)"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    i64::try_from(decode::<RebuildResponse>(&body).unwrap().generation).unwrap()
}

/// Runs the queue dry: the index, purge and build jobs. A job that failed would be a retry.
async fn drain_worker(w: &World) {
    loop {
        match run_once(&w.db.worker).await.unwrap() {
            Outcome::Idle => return,
            Outcome::Done => {}
            other => panic!("a job did not finish: {other:?}"),
        }
    }
}

async fn rebuild(w: &World) -> i64 {
    let generation = request_rebuild(w).await;
    drain_worker(w).await;
    generation
}

/// A query as a reader that lets a person see the answer, with `extra` added. Returns the decoded
/// answer and its text, for a search of the whole body.
async fn ask(w: &World, extra: &Value) -> (QueryResponse, String) {
    let mut request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (status, body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (decode(&body).unwrap(), body.to_string())
}

fn object(native_id: &str) -> Value {
    json!({"type": "issue", "native_id": native_id, "revision": "3"})
}

fn native_ids(response: &QueryResponse) -> Vec<String> {
    let mut ids: Vec<String> = response
        .items
        .iter()
        .map(|i| i.evidence.object.native_id.as_str().to_owned())
        .collect();
    ids.sort();
    ids
}

/// The shapes of query a reader can send. Each of them must be free of the revoked object: the
/// ones that expand the graph (objects) reach it only through the relations of the generation.
fn queries(generation: i64) -> Vec<(&'static str, Value)> {
    let pin = json!({"snapshot": {"generation": generation}});
    let with = |extra: Value| {
        let mut merged = pin.clone();
        merged.as_object_mut().unwrap().extend(
            extra
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect::<Vec<_>>(),
        );
        merged
    };
    vec![
        ("pinned, no objects", pin.clone()),
        (
            "pinned, the target of the edge",
            with(json!({"objects": [object("target")]})),
        ),
        (
            "pinned, the live neighbor",
            with(json!({"objects": [object("live")]})),
        ),
        (
            "pinned, the revoked object itself",
            with(json!({"objects": [object(SECRET)]})),
        ),
        ("pinned, text", with(json!({"text": "content"}))),
        ("not pinned, no objects", json!({})),
        (
            "not pinned, the target of the edge",
            json!({"objects": [object("target")]}),
        ),
        (
            "not pinned, the revoked object itself",
            json!({"objects": [object(SECRET)]}),
        ),
        ("not pinned, text", json!({"text": "content"})),
    ]
}

/// No shape of query shows anything of the revoked object: no item, no excerpt, no locator, no gap.
/// A `complete` answer with no gap means nothing was left out because of it either.
/// `hidden` are the evidence IDs of what was revoked: they must not appear either.
async fn assert_nothing_of_it(w: &World, generation: i64, context: &str, hidden: &[&str]) {
    for (name, extra) in queries(generation) {
        let (response, text) = ask(w, &extra).await;
        assert!(
            !text.contains(SECRET),
            "{context}, {name}: the answer names the revoked object: {text}"
        );
        for id in hidden {
            assert!(
                !text.contains(id),
                "{context}, {name}: the answer holds the evidence ID {id}: {text}"
            );
        }
        assert!(
            response.complete && response.gaps.is_empty(),
            "{context}, {name}: the answer has a gap: {:?}",
            response.gaps
        );
        assert!(
            !native_ids(&response).contains(&SECRET.to_owned()),
            "{context}, {name}"
        );
    }
}

async fn evidence_id(w: &World, native_id: &str, revision: &str) -> String {
    sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE native_id = $1 AND revision = $2")
        .bind(native_id)
        .bind(revision)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

/// How many relations a generation holds that cite the evidence.
async fn relations_of(w: &World, evidence: &str, generation: i64) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relations WHERE evidence_id = $1 AND generation = $2")
        .bind(evidence)
        .bind(generation)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

async fn relations_in(w: &World, generation: i64) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relations WHERE generation = $1")
        .bind(generation)
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

/// The data every test starts from: the evidence `secret-7` of `binding` claims `secret-7 -> target`,
/// `live` (the other binding) claims `live -> target`, and `target` itself has evidence.
async fn seed(w: &World, binding: &str) -> String {
    let other = if binding == "tracker-west" {
        "tracker-east"
    } else {
        "tracker-west"
    };
    ingest_ok(
        w,
        other,
        &[
            item(other, "target", &[]),
            item(other, "live", &[("live", "target")]),
        ],
    )
    .await;
    ingest_ok(w, binding, &[item(binding, SECRET, &[(SECRET, "target")])]).await;
    evidence_id(w, SECRET, "3").await
}

/// A reader of the target before any revocation sees the revoked object's evidence through the graph:
/// this is what the tests show going away, and it keeps them from passing on an empty graph.
async fn assert_visible_before(w: &World, generation: i64) {
    let (response, _) = ask(
        w,
        &json!({"snapshot": {"generation": generation}, "objects": [object("target")]}),
    )
    .await;
    assert_eq!(native_ids(&response), ["live", SECRET, "target"]);
    let (response, _) = ask(w, &json!({"objects": [object("target")]})).await;
    assert_eq!(native_ids(&response), ["live", SECRET, "target"]);
    assert_text_finds_secret(w).await;
}

/// Positive control for the text shapes: the search index holds the secret before the revocation
/// (the index jobs must have run), so an empty answer afterwards means something.
async fn assert_text_finds_secret(w: &World) {
    let (response, _) = ask(w, &json!({"text": "content"})).await;
    assert!(native_ids(&response).contains(&SECRET.to_owned()));
}

/// Revoke, rebuild, look; then the connector sends the object again, rebuild, look again. `binding`
/// holds the revoked object; `revoke_body` revokes it (the object, or the whole binding).
async fn revoke_then_rebuild(binding: &str, revoke_body: Value, binding_is_revoked: bool) {
    let w = world().await;
    let secret = seed(&w, binding).await;
    let before = rebuild(&w).await;
    assert_visible_before(&w, before).await;
    assert_eq!(relations_of(&w, &secret, before).await, 1);

    revoke(&w, &revoke_body).await;
    // The generation built before the revocation no longer shows it, even before its purge ran.
    assert_nothing_of_it(&w, before, "old generation, before the purge", &[&secret]).await;

    let after = rebuild(&w).await;
    assert!(after > before);
    assert_eq!(relations_of(&w, &secret, after).await, 0);
    assert_eq!(relations_of(&w, &secret, before).await, 0, "purged");
    // Only the live edge is left in the new generation.
    assert_eq!(relations_in(&w, after).await, 1);
    assert_nothing_of_it(&w, after, "new generation", &[&secret]).await;
    assert_nothing_of_it(&w, before, "old generation", &[&secret]).await;
    // What is not revoked is still answered, so the test does not pass on an empty answer.
    let (response, _) = ask(&w, &json!({"objects": [object("target")]})).await;
    assert_eq!(native_ids(&response), ["live", "target"]);

    // The connector sends it again, with its claims.
    let again = item(binding, SECRET, &[(SECRET, "target")]);
    let (status, body) = ingest(&w, binding, &[again]).await;
    if binding_is_revoked {
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    } else {
        assert_eq!(status, StatusCode::OK, "{body}");
        let statuses: Vec<IngestStatus> = decode::<IngestResponse>(&body)
            .unwrap()
            .items
            .iter()
            .map(|i| i.status)
            .collect();
        assert_eq!(statuses, [IngestStatus::Unchanged]);
    }
    // A later revision of the same object is written revoked at once, when the object was revoked.
    if !binding_is_revoked {
        let mut later = item(binding, SECRET, &[(SECRET, "target")]);
        later["object"]["revision"] = json!("4");
        later["content_digest"] = json!(format!("sha256:{}", "c".repeat(64)));
        assert_eq!(
            ingest_ok(&w, binding, &[later]).await,
            [IngestStatus::Created]
        );
    }
    let third = rebuild(&w).await;
    assert_eq!(relations_in(&w, third).await, 1);
    let revoked_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM relations rel JOIN revoked_evidence rv ON rv.evidence_id = rel.evidence_id",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        revoked_rows, 0,
        "no generation holds a relation of revoked evidence"
    );
    assert_nothing_of_it(&w, third, "rebuilt after the resend", &[&secret]).await;
    assert_nothing_of_it(
        &w,
        after,
        "the earlier generation after the resend",
        &[&secret],
    )
    .await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_revoked_object_stays_gone_after_a_rebuild_and_after_the_connector_sends_it_again() {
    revoke_then_rebuild(
        "tracker-east",
        revoke_object_body("tracker-east", SECRET),
        false,
    )
    .await;
}

#[tokio::test]
async fn a_revoked_binding_stays_gone_after_a_rebuild_and_the_connector_is_refused_again() {
    revoke_then_rebuild("tracker-west", revoke_binding_body("tracker-west"), true).await;
}

#[tokio::test]
async fn evidence_derived_from_a_revoked_object_is_not_in_the_rebuilt_generation_either() {
    let w = world().await;
    seed(&w, "tracker-east").await;
    let secret = evidence_id(&w, SECRET, "3").await;
    // A live item of the same binding, so a summary can have a revoked and a live basis.
    ingest_ok(&w, "tracker-east", &[item("tracker-east", "anchor", &[])]).await;
    // A summary of the secret and of a live object, with an edge of its own; and another one that
    // is derived from the first (two levels of lineage).
    ingest_ok(
        &w,
        "tracker-east",
        &[derived_from(
            item("tracker-east", "rollup", &[("rollup", "target")]),
            &[&secret, &evidence_id(&w, "anchor", "3").await],
        )],
    )
    .await;
    let summary = evidence_id(&w, "rollup", "3").await;
    ingest_ok(
        &w,
        "tracker-east",
        &[derived_from(
            item("tracker-east", "brief", &[("brief", "target")]),
            &[&summary],
        )],
    )
    .await;
    let before = rebuild(&w).await;
    assert_text_finds_secret(&w).await;
    assert_eq!(relations_in(&w, before).await, 4);
    let (response, _) = ask(
        &w,
        &json!({"snapshot": {"generation": before}, "objects": [object("target")]}),
    )
    .await;
    assert_eq!(
        native_ids(&response),
        ["brief", "live", "rollup", SECRET, "target"]
    );

    revoke(&w, &revoke_object_body("tracker-east", SECRET)).await;
    let after = rebuild(&w).await;
    let brief = evidence_id(&w, "brief", "3").await;
    for derived in [&summary, &brief] {
        assert_eq!(relations_of(&w, derived, after).await, 0);
    }
    let hidden = [secret.as_str(), summary.as_str(), brief.as_str()];
    assert_eq!(
        relations_in(&w, after).await,
        1,
        "only the live edge is left"
    );
    for generation in [before, after] {
        for extra in [
            json!({"snapshot": {"generation": generation}, "objects": [object("target")]}),
            json!({"snapshot": {"generation": generation}}),
        ] {
            let (response, text) = ask(&w, &extra).await;
            assert!(
                !text.contains("rollup") && !text.contains("brief"),
                "{text}"
            );
            for id in hidden {
                assert!(
                    !text.contains(id),
                    "the answer holds the evidence ID {id}: {text}"
                );
            }
            assert!(
                response.complete && response.gaps.is_empty(),
                "{:?}",
                response.gaps
            );
        }
    }
    let (response, _) = ask(&w, &json!({"objects": [object("target")]})).await;
    assert_eq!(native_ids(&response), ["live", "target"]);

    // A summary written after the revocation from a revoked basis is revoked as it is written,
    // and a rebuild does not bring it back.
    ingest_ok(
        &w,
        "tracker-east",
        &[derived_from(
            item("tracker-east", "rollup-late", &[("rollup-late", "target")]),
            &[&secret],
        )],
    )
    .await;
    let late = rebuild(&w).await;
    assert_eq!(relations_in(&w, late).await, 1);
    let (response, text) = ask(
        &w,
        &json!({"snapshot": {"generation": late}, "objects": [object("target")]}),
    )
    .await;
    assert!(!text.contains("rollup-late"), "{text}");
    assert_eq!(native_ids(&response), ["live", "target"]);
    w.db.finish().await;
}

/// Phase 1 of a build that a revocation overtakes: the worker read the claims (`materialize`),
/// then the revocation commits, then the worker publishes.
#[tokio::test]
async fn a_revocation_that_lands_between_the_read_and_the_publish_never_reaches_a_reader() {
    let w = world().await;
    let secret = seed(&w, "tracker-east").await;
    drain_worker(&w).await; // the index jobs, so the text shapes mean something
    assert_text_finds_secret(&w).await;
    let generation = request_rebuild(&w).await;
    let scope = TenantScope::for_tests("tenant-a");
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();

    let mut tx = w.db.worker.begin().await.unwrap();
    assert_eq!(
        materialize(&scope, &mut tx, repository, generation)
            .await
            .unwrap(),
        2,
        "both edges were read, the secret's too"
    );
    // A lock change that made this wait for the open build would hang here: fail instead.
    tokio::time::timeout(
        Duration::from_secs(10),
        revoke(&w, &revoke_object_body("tracker-east", SECRET)),
    )
    .await
    .expect("the revocation does not wait for a build that is only reading");
    assert!(
        publish(&scope, &mut tx, repository, generation)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    assert_eq!(
        relations_of(&w, &secret, generation).await,
        0,
        "the publish purged what the revocation made stale"
    );
    assert_nothing_of_it(&w, generation, "published after the revocation", &[&secret]).await;
    drain_worker(&w).await;
    assert_nothing_of_it(&w, generation, "after the queue ran dry", &[&secret]).await;
    let (response, _) = ask(&w, &json!({"objects": [object("target")]})).await;
    assert_eq!(native_ids(&response), ["live", "target"]);
    w.db.finish().await;
}

/// Phase 2: the revocation starts while the build is publishing. It waits for the publish (the
/// repository lock), so the generation is ready with the relation in it, and the purge that the
/// revocation queued deletes it. In between the relation is already hidden from readers.
#[tokio::test]
async fn a_revocation_that_starts_during_the_publish_waits_and_its_purge_cleans_the_new_generation()
{
    let w = world().await;
    let secret = seed(&w, "tracker-east").await;
    drain_worker(&w).await; // the index jobs, so the text shapes mean something
    assert_text_finds_secret(&w).await;
    let generation = request_rebuild(&w).await;
    let scope = TenantScope::for_tests("tenant-a");
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();

    let mut tx = w.db.worker.begin().await.unwrap();
    materialize(&scope, &mut tx, repository, generation)
        .await
        .unwrap();
    assert!(
        publish(&scope, &mut tx, repository, generation)
            .await
            .unwrap()
    );
    let router = w.router.clone();
    let policy = w.policy.clone();
    let body = revoke_object_body("tracker-east", SECRET);
    let revoking =
        tokio::spawn(async move { post_json(&router, "/v1/revoke", Some(&policy), &body).await });
    // Not merely slow: the revocation's backend is waiting for the exclusive repository lock. An
    // ungranted advisory lock is the wait itself; pg_stat_activity's wait_event_type is not read,
    // because it can still be empty when the lock entry is already there (seen on CI). (Locks are
    // per database, so another test's revocation could also match; that only makes this check
    // weaker, never a failure.)
    let mut waiting = false;
    for _ in 0..1500 {
        waiting = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks l \
             WHERE l.locktype = 'advisory' AND NOT l.granted AND l.mode = 'ExclusiveLock' \
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
        )
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        if waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if !waiting {
        let seen: Vec<(String, bool, Option<String>)> = sqlx::query_as(
            "SELECT l.mode, l.granted, a.wait_event_type FROM pg_locks l \
             JOIN pg_stat_activity a ON a.pid = l.pid WHERE l.locktype = 'advisory'",
        )
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
        panic!("the revocation does not wait for the publish; advisory locks: {seen:?}");
    }
    assert!(!revoking.is_finished(), "and it has not finished");
    tx.commit().await.unwrap();
    let (status, body) = revoking.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");

    // The generation committed with the relation in it; readers do not see it at once.
    assert_eq!(relations_of(&w, &secret, generation).await, 1);
    assert_nothing_of_it(&w, generation, "before the purge", &[&secret]).await;
    drain_worker(&w).await;
    assert_eq!(relations_of(&w, &secret, generation).await, 0);
    assert_nothing_of_it(&w, generation, "after the purge", &[&secret]).await;
    w.db.finish().await;
}
