#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Every read leaves revoked evidence out, and every write that derives from evidence refuses to
//! derive from revoked evidence. The data is synthetic.

mod common;
use common::TestDb;
use kb_contract::schema_tag::decode;
use kb_contract::{
    CodeRevision, EvidenceId, Location, NodeRef, NonEmpty, Object, RepoRef, Resolution, Timestamp,
};
use kb_service::TenantScope;
use kb_service::db::query::{
    Filter, Window, database_now, excerpt, find_gaps, find_rows, policy_epoch, recheck,
};
use kb_service::db::relations::{
    Direction, NewRelation, SQL_INCOMING, SQL_OUTGOING, insert_relation, neighbors,
};
use kb_service::db::revoke::{is_revoked, revoke};
use kb_service::db::search::index_evidence;
use serde_json::json;
use std::num::NonZeroU32;

fn ne(text: &str) -> NonEmpty {
    NonEmpty::parse(text).unwrap()
}

fn repo() -> RepoRef {
    RepoRef {
        org: ne("example-org"),
        provider_instance: ne("scm.example.invalid"),
        repository: ne("repo-17"),
    }
}

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    east: i64,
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
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        repository,
        east,
    }
}

async fn revoke_object(w: &World, binding: &str, native_id: &str) {
    let request = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": binding,
        "object": {"type": "issue", "native_id": native_id, "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(1)
    }))
    .unwrap();
    revoke(&w.scope, &w.db.api, w.repository, &request)
        .await
        .unwrap();
}

async fn index(w: &World, id: &str) -> bool {
    let mut tx = w.db.worker.begin().await.unwrap();
    let indexed = index_evidence(&w.scope, &mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    indexed
}

async fn now_window(w: &World, as_of: Option<Timestamp>) -> Window {
    let mut conn = w.db.api.acquire().await.unwrap();
    Window {
        as_of,
        now: database_now(&mut conn).await.unwrap(),
        max_ingest_seq: None,
    }
}

async fn ids(
    w: &World,
    window: &Window,
    objects: Option<&[Object]>,
    text: Option<&str>,
) -> Vec<String> {
    let repo = repo();
    let filter = Filter {
        repo: &repo,
        window,
        objects,
        text,
        purpose: "review",
        limit: 100,
        code_revision: None,
    };
    let mut conn = w.db.api.acquire().await.unwrap();
    let mut found: Vec<String> = find_rows(&w.scope, &mut conn, &filter)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.native_id)
        .collect();
    found.sort();
    found
}

fn object(native_id: &str) -> Object {
    serde_json::from_value(json!({"type": "issue", "native_id": native_id, "revision": "1"}))
        .unwrap()
}

#[tokio::test]
async fn revoked_evidence_is_not_found_by_listing_by_object_or_by_text() {
    let w = world().await;
    let mut all = Vec::new();
    for name in ["a", "b", "c"] {
        let id = w.db.put_evidence(w.east, name, "alpha beta").await;
        assert!(index(&w, &id).await);
        all.push(id);
    }
    let window = now_window(&w, None).await;
    let wanted = [object("a")];
    assert_eq!(ids(&w, &window, None, None).await, ["a", "b", "c"]);
    assert_eq!(ids(&w, &window, Some(&wanted), None).await, ["a"]);
    assert_eq!(ids(&w, &window, None, Some("alpha")).await, ["a", "b", "c"]);

    revoke_object(&w, "tracker-east", "a").await;

    assert_eq!(ids(&w, &window, None, None).await, ["b", "c"]);
    assert!(ids(&w, &window, Some(&wanted), None).await.is_empty());
    assert_eq!(ids(&w, &window, None, Some("alpha")).await, ["b", "c"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_replay_as_of_before_the_revocation_still_hides_the_revoked_evidence() {
    let w = world().await;
    w.db.put_evidence(w.east, "a", "alpha").await;
    w.db.put_evidence(w.east, "b", "beta").await;
    let before = now_window(&w, None).await.now;
    let replay = now_window(&w, Some(before)).await;
    assert_eq!(ids(&w, &replay, None, None).await, ["a", "b"]);

    revoke_object(&w, "tracker-east", "a").await;

    assert_eq!(ids(&w, &replay, None, None).await, ["b"]);
    w.db.finish().await;
}

async fn stale_gap(w: &World) -> Vec<&'static str> {
    stale_gap_at(w, None).await
}

async fn stale_gap_at(w: &World, code_revision: Option<&str>) -> Vec<&'static str> {
    let window = now_window(w, None).await;
    let repo = repo();
    let filter = Filter {
        repo: &repo,
        window: &window,
        objects: None,
        text: None,
        purpose: "review",
        limit: 10,
        code_revision,
    };
    let mut conn = w.db.api.acquire().await.unwrap();
    find_gaps(&w.scope, &mut conn, &filter).await.unwrap()
}

#[tokio::test]
async fn the_stale_gap_does_not_report_revoked_evidence() {
    let w = world().await;
    // A binding that allows a check to be one second old: the check made a minute ago is stale.
    let strict =
        w.db.binding(
            w.repository,
            "tracker-strict",
            ("tracker", "tracker-strict.example.invalid"),
            1,
        )
        .await;
    w.db.put_evidence(strict, "old", "x").await;
    assert_eq!(stale_gap(&w).await, ["permission_unverified"]);

    revoke_object(&w, "tracker-strict", "old").await;

    assert!(stale_gap(&w).await.is_empty());
    // Stale evidence that is not revoked still shows.
    w.db.put_evidence(strict, "old-2", "x").await;
    assert_eq!(stale_gap(&w).await, ["permission_unverified"]);
    w.db.finish().await;
}

const MAIN_SHA: &str = "1111111111111111111111111111111111111111";
const HEAD_SHA: &str = "2222222222222222222222222222222222222222";

/// Turns a piece of evidence into a `file` object at `revision`.
async fn as_code_at(w: &World, evidence_id: &str, revision: &str) {
    sqlx::query("UPDATE evidence SET object_type = 'file', revision = $2 WHERE evidence_id = $1")
        .bind(evidence_id)
        .bind(revision)
        .execute(&w.db.owner)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_stale_gap_of_a_pinned_query_ignores_code_evidence_at_another_revision() {
    let w = world().await;
    let strict =
        w.db.binding(
            w.repository,
            "tracker-strict",
            ("tracker", "tracker-strict.example.invalid"),
            1,
        )
        .await;
    let main_code = w.db.put_evidence(strict, "main-code", "x").await;
    as_code_at(&w, &main_code, MAIN_SHA).await;

    // Only the default branch's code is stale: a query pinned to the head can never return it.
    assert!(stale_gap_at(&w, Some(HEAD_SHA)).await.is_empty());
    // The default branch's own pinned query and an unpinned one still report it.
    assert_eq!(
        stale_gap_at(&w, Some(MAIN_SHA)).await,
        ["permission_unverified"]
    );
    assert_eq!(stale_gap(&w).await, ["permission_unverified"]);

    // Stale evidence that is not code is a gap whatever the pin.
    w.db.put_evidence(strict, "issue-1", "x").await;
    assert_eq!(
        stale_gap_at(&w, Some(HEAD_SHA)).await,
        ["permission_unverified"]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn the_second_check_drops_evidence_revoked_after_the_first_read() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "alpha").await;
    let b = w.db.put_evidence(w.east, "b", "beta").await;
    let window = now_window(&w, None).await;
    let first = ids(&w, &window, None, None).await;
    assert_eq!(first, ["a", "b"]);

    revoke_object(&w, "tracker-east", "a").await;

    let mut conn = w.db.api.acquire().await.unwrap();
    let kept = recheck(
        &w.scope,
        &mut conn,
        &repo(),
        &window,
        "review",
        &[a, b.clone()],
    )
    .await
    .unwrap();
    assert_eq!(
        kept.into_iter().map(|c| c.evidence_id).collect::<Vec<_>>(),
        [b]
    );
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn the_excerpt_of_revoked_evidence_is_never_read_even_before_the_purge() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "secret words").await;
    let b = w.db.put_evidence(w.east, "b", "other words").await;
    let mut conn = w.db.api.acquire().await.unwrap();
    assert_eq!(
        excerpt(&w.scope, &mut conn, &a, 100)
            .await
            .unwrap()
            .as_deref(),
        Some("secret words")
    );
    drop(conn);

    revoke_object(&w, "tracker-east", "a").await;

    let mut conn = w.db.api.acquire().await.unwrap();
    assert_eq!(excerpt(&w.scope, &mut conn, &a, 100).await.unwrap(), None);
    assert_eq!(
        excerpt(&w.scope, &mut conn, &b, 100)
            .await
            .unwrap()
            .as_deref(),
        Some("other words")
    );
    // The body is still stored: only the purge job deletes it.
    let stored: Option<String> =
        sqlx::query_scalar("SELECT body FROM evidence WHERE evidence_id = $1")
            .bind(&a)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(stored.as_deref(), Some("secret words"));
    drop(conn);
    w.db.finish().await;
}

fn relation(evidence_id: &str, from: &str) -> NewRelation {
    NewRelation {
        generation: 1,
        from: NodeRef {
            kind: ne("symbol"),
            id: ne(from),
        },
        to: NodeRef {
            kind: ne("symbol"),
            id: ne("pkg::callee"),
        },
        relation_type: ne("calls"),
        location: Location {
            path: ne("src/lib.rs"),
            line_start: NonZeroU32::new(10).unwrap(),
            line_end: NonZeroU32::new(12).unwrap(),
            revision: CodeRevision::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap(),
        },
        resolution: Resolution::Resolved,
        confidence: 0.9,
        method: None,
        evidence_id: EvidenceId::parse(evidence_id).unwrap(),
    }
}

async fn edges(w: &World, direction: Direction, node: &NodeRef) -> usize {
    let window = now_window(w, None).await;
    let mut conn = w.db.api.acquire().await.unwrap();
    neighbors(
        &w.scope,
        &mut conn,
        &repo(),
        &window,
        "review",
        1,
        direction,
        node,
    )
    .await
    .unwrap()
    .len()
}

#[tokio::test]
async fn relations_of_revoked_evidence_are_neither_found_nor_inserted() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "y").await;
    let mut conn = w.db.worker.begin().await.unwrap();
    for (id, from) in [(&a, "pkg::from_a"), (&b, "pkg::from_b")] {
        assert!(
            insert_relation(&w.scope, &mut conn, &repo(), &relation(id, from))
                .await
                .unwrap()
                .is_some()
        );
    }
    conn.commit().await.unwrap();
    let callee = NodeRef {
        kind: ne("symbol"),
        id: ne("pkg::callee"),
    };
    assert_eq!(edges(&w, Direction::To, &callee).await, 2);

    revoke_object(&w, "tracker-east", "a").await;

    assert_eq!(edges(&w, Direction::To, &callee).await, 1);
    let from_a = NodeRef {
        kind: ne("symbol"),
        id: ne("pkg::from_a"),
    };
    assert_eq!(edges(&w, Direction::From, &from_a).await, 0);
    // Neither the new edge of revoked evidence nor the one that is already there comes back from a write.
    let mut conn = w.db.worker.begin().await.unwrap();
    assert!(
        insert_relation(&w.scope, &mut conn, &repo(), &relation(&a, "pkg::from_a"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        insert_relation(&w.scope, &mut conn, &repo(), &relation(&a, "pkg::another"))
            .await
            .unwrap()
            .is_none()
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM relations WHERE evidence_id = $1")
        .bind(&a)
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(
        rows, 1,
        "the edge written before the revocation is deleted by the purge, not by the write"
    );
    assert!(SQL_INCOMING.contains("revoked_evidence") && SQL_OUTGOING.contains("revoked_evidence"));
    conn.commit().await.unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn revoked_evidence_is_not_indexed() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "alpha").await;
    let b = w.db.put_evidence(w.east, "b", "alpha").await;
    revoke_object(&w, "tracker-east", "a").await;

    assert!(!index(&w, &a).await);
    assert!(index(&w, &b).await);
    let indexed: Vec<String> = sqlx::query_scalar("SELECT evidence_id FROM evidence_search")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(indexed, [b]);
    w.db.finish().await;
}

#[tokio::test]
async fn is_revoked_answers_only_inside_the_tenant() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "x").await;
    revoke_object(&w, "tracker-east", "a").await;
    let mut conn = w.db.worker.begin().await.unwrap();
    assert!(is_revoked(&w.scope, &mut conn, &a).await.unwrap());
    assert!(!is_revoked(&w.scope, &mut conn, &b).await.unwrap());
    assert!(!is_revoked(&w.scope, &mut conn, "ev-unknown").await.unwrap());
    let other = TenantScope::for_tests("tenant-b");
    assert!(!is_revoked(&other, &mut conn, &a).await.unwrap());
    conn.commit().await.unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn the_policy_epoch_counts_revocations_and_is_scoped_to_the_tenant() {
    let w = world().await;
    w.db.put_evidence(w.east, "a", "x").await;
    let mut conn = w.db.api.acquire().await.unwrap();
    assert_eq!(
        policy_epoch(&w.scope, &mut conn, w.repository)
            .await
            .unwrap(),
        Some(0)
    );
    revoke_object(&w, "tracker-east", "a").await;
    revoke_object(&w, "tracker-east", "zzz").await;
    assert_eq!(
        policy_epoch(&w.scope, &mut conn, w.repository)
            .await
            .unwrap(),
        Some(2)
    );
    let other = TenantScope::for_tests("tenant-b");
    assert_eq!(
        policy_epoch(&other, &mut conn, w.repository).await.unwrap(),
        None
    );
    assert_eq!(
        policy_epoch(&w.scope, &mut conn, w.repository + 1000)
            .await
            .unwrap(),
        None
    );
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn a_revocation_waits_for_an_index_write_in_progress_so_the_purge_cannot_miss_it() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "alpha").await;
    let mut conn = w.db.worker.begin().await.unwrap();
    // The entry is written but not committed: a revocation that did not wait would commit, queue
    // its purge, and the purge would run before this entry exists and miss it.
    assert!(index_evidence(&w.scope, &mut conn, &a).await.unwrap());

    let request = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "a", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(1)
    }))
    .unwrap();
    let (pool, scope, repository) = (w.db.api.clone(), w.scope.clone(), w.repository);
    let task = tokio::spawn(async move { revoke(&scope, &pool, repository, &request).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !task.is_finished(),
        "the revocation did not wait for the index write"
    );

    conn.commit().await.unwrap();
    task.await.unwrap().unwrap();
    // The purge now finds the committed entry.
    let purged: bool = sqlx::query_scalar("SELECT purge_evidence($1)")
        .bind(&a)
        .fetch_one(&w.db.worker)
        .await
        .unwrap();
    assert!(purged);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence_search")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(left, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn index_and_relation_writes_wait_for_a_revocation_in_progress_and_nothing_survives_its_purge()
 {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "alpha").await;
    // A revocation in progress: it holds the exclusive lock and has not committed.
    let mut revoking = w.db.owner.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('kb.revocation:' || $1::text, 0))")
        .bind(w.repository)
        .execute(&mut *revoking)
        .await
        .unwrap();
    sqlx::query(
        "WITH r AS (INSERT INTO revocations (repository_id, binding_id, target, reason, effective_at) \
             VALUES ($1, $2, 'binding', 'r', now()) RETURNING revocation_id) \
         INSERT INTO revoked_evidence (evidence_id, repository_id, revocation_id) \
         SELECT $3, $1, revocation_id FROM r",
    )
    .bind(w.repository)
    .bind(w.east)
    .bind(&a)
    .execute(&mut *revoking)
    .await
    .unwrap();

    let indexing = {
        let (pool, scope, a) = (w.db.worker.clone(), w.scope.clone(), a.clone());
        tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            let done = index_evidence(&scope, &mut tx, &a).await.unwrap();
            tx.commit().await.unwrap();
            done
        })
    };
    let relating = {
        let (pool, scope, a) = (w.db.worker.clone(), w.scope.clone(), a.clone());
        tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            let done = insert_relation(&scope, &mut tx, &repo(), &relation(&a, "pkg::from_a"))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            done
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !indexing.is_finished(),
        "the index write did not wait for the revocation"
    );
    assert!(
        !relating.is_finished(),
        "the relation write did not wait for the revocation"
    );

    revoking.commit().await.unwrap();
    assert!(!indexing.await.unwrap());
    assert!(relating.await.unwrap().is_none());
    let purged: bool = sqlx::query_scalar("SELECT purge_evidence($1)")
        .bind(&a)
        .fetch_one(&w.db.worker)
        .await
        .unwrap();
    assert!(purged);
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM evidence_search), (SELECT count(*) FROM relations)",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(left, (0, 0));
    w.db.finish().await;
}
