#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! `POST /v1/query` with snapshots: pinning a generation, the gaps for one that can not answer,
//! and the one-hop neighbors taken from the relations of a generation. The data is synthetic.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, post_json, query_request};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use kb_contract::{NonEmpty, Object, Recipient, RepoRef};
use kb_service::TenantScope;
use kb_service::db::evidence::write_evidence;
use kb_service::db::query::{
    Filter, Generation, Neighborhood, Window, database_now, find_related_rows,
};
use kb_service::db::snapshots::create_building;
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    binding: i64,
    token: String,
}

async fn world() -> World {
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
    let token = db
        .reader("tenant-a", repository, &["review", "onboarding"], &["self"])
        .await;
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        repository,
        binding,
        token,
    }
}

async fn ingest(w: &World, native_id: &str) -> String {
    let item =
        serde_json::from_value(ingest_item(native_id, &format!("content of {native_id}"))).unwrap();
    write_evidence(&w.scope, &w.db.api, w.binding, &item)
        .await
        .unwrap()
        .evidence_id
}

/// The evidence of issue `from` claims that it refers to issue `to`.
async fn refers(w: &World, from_evidence: &str, from: &str, to: &str) {
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(from_evidence)
    .bind(w.repository)
    .execute(&w.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', $2, 'issue', $3, 'refers_to', 'resolved', 1, $4, 1)",
    )
    .bind(w.repository)
    .bind(from)
    .bind(to)
    .bind(from_evidence)
    .execute(&w.db.api)
    .await
    .unwrap();
}

async fn drain_worker(w: &World) {
    while run_once(&w.db.worker).await.unwrap() != Outcome::Idle {}
}

/// Requests a snapshot of the default branch at `sha` as the rebuild endpoint does.
async fn building(w: &World, sha: &str) -> i64 {
    building_of(w, sha, true).await
}

async fn building_of(w: &World, sha: &str, is_default: bool) -> i64 {
    let mut tx = w.db.api.begin().await.unwrap();
    let generation = create_building(&w.scope, &mut tx, w.repository, sha, is_default, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    generation
}

async fn ready(w: &World, sha: &str) -> i64 {
    let generation = building(w, sha).await;
    drain_worker(w).await;
    generation
}

async fn ask(w: &World, extra: &Value) -> QueryResponse {
    let mut request = query_request("repo-17", &json!({"recipients": [{"type": "person"}]}));
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (status, body) = post_json(&app(&w.db, 5000), "/v1/query", Some(&w.token), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    decode(&body).unwrap()
}

fn object(native_id: &str) -> Value {
    json!({"type": "issue", "native_id": native_id, "revision": "3"})
}

fn native_ids(response: &QueryResponse) -> Vec<String> {
    response
        .items
        .iter()
        .map(|i| i.evidence.object.native_id.as_str().to_owned())
        .collect()
}

fn gaps(response: &QueryResponse) -> Vec<&str> {
    response.gaps.iter().map(|g| g.as_str()).collect()
}

fn reasons(response: &QueryResponse) -> Vec<(String, String)> {
    response
        .items
        .iter()
        .map(|i| {
            (
                i.evidence.object.native_id.as_str().to_owned(),
                i.reason.as_str().to_owned(),
            )
        })
        .collect()
}

/// `b` refers to `a`; `a` is the object that is asked for.
async fn a_and_b(w: &World) -> (String, String) {
    let a = ingest(w, "a").await;
    let b = ingest(w, "b").await;
    refers(w, &b, "b", "a").await;
    (a, b)
}

#[tokio::test]
async fn a_pinned_generation_answers_with_its_snapshot_revision_and_one_hop_neighbors() {
    let w = world().await;
    a_and_b(&w).await;
    ingest(&w, "unrelated").await;
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("a")]}),
    )
    .await;
    assert!(response.complete, "{:?}", response.gaps);
    assert_eq!(
        response.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(g).unwrap())
    );
    assert_eq!(response.revision.as_ref().map(|r| r.as_str()), Some(SHA));
    assert_eq!(
        reasons(&response),
        [
            ("a".to_owned(), "requested_object".to_owned()),
            ("b".to_owned(), "relation".to_owned())
        ]
    );
    // The neighbor carries its excerpt like any item.
    assert_eq!(response.items[1].excerpt.as_deref(), Some("content of b"));
    w.db.finish().await;
}

#[tokio::test]
async fn neighbors_are_found_in_both_directions() {
    let w = world().await;
    let a = ingest(&w, "a").await;
    let b = ingest(&w, "b").await;
    refers(&w, &a, "a", "b").await; // a -> b, cited by a's evidence
    let c = ingest(&w, "c").await;
    refers(&w, &c, "c", "a").await; // c -> a, cited by c's evidence
    let _ = b;
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("b")]}),
    )
    .await;
    // Asking for b: b itself, then the evidence of the edge a -> b.
    assert_eq!(native_ids(&response), ["b", "a"]);
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("a")]}),
    )
    .await;
    // Asking for a: a itself, then the evidence of b (a points to it) and of the edge c -> a.
    let ids = native_ids(&response);
    assert_eq!(ids[0], "a");
    let mut neighbors = ids[1..].to_vec();
    neighbors.sort();
    assert_eq!(neighbors, ["b", "c"]);
    w.db.finish().await;
}

#[tokio::test]
async fn an_outgoing_edge_brings_the_evidence_of_the_object_it_points_to() {
    let w = world().await;
    a_and_b(&w).await; // b -> a
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("b")]}),
    )
    .await;
    assert_eq!(
        reasons(&response),
        [
            ("b".to_owned(), "requested_object".to_owned()),
            ("a".to_owned(), "relation".to_owned())
        ]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_neighbor_that_is_also_a_direct_hit_appears_once() {
    let w = world().await;
    a_and_b(&w).await;
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("a"), object("b")]}),
    )
    .await;
    let mut ids = native_ids(&response);
    ids.sort();
    assert_eq!(ids, ["a", "b"]);
    assert!(
        reasons(&response)
            .iter()
            .all(|(_, reason)| reason == "requested_object")
    );
    w.db.finish().await;
}

async fn neighbor(w: &World, name: &str) {
    let id = ingest(w, name).await;
    refers(w, &id, name, "a").await;
}

#[tokio::test]
async fn at_most_fifty_neighbors_come_after_the_direct_hits_and_a_cut_is_a_gap() {
    let w = world().await;
    ingest(&w, "a").await;
    for n in 0..50 {
        neighbor(&w, &format!("n{n:02}")).await;
    }
    let g = ready(&w, SHA).await;
    let pinned = |limit: u32| json!({"snapshot": {"generation": g}, "objects": [object("a")], "limit": limit});
    // Exactly fifty: nothing is cut, so nothing is reported.
    let response = ask(&w, &pinned(100)).await;
    assert_eq!(response.items.len(), 51);
    assert!(response.complete, "{:?}", response.gaps);

    // One more neighbor than the cap.
    neighbor(&w, "n50").await;
    let g = ready(&w, SHA).await;
    let pinned = |limit: u32| json!({"snapshot": {"generation": g}, "objects": [object("a")], "limit": limit});
    let response = ask(&w, &pinned(100)).await;
    assert_eq!(response.items.len(), 51);
    assert_eq!(response.items[0].evidence.object.native_id.as_str(), "a");
    let ids: Vec<&str> = response.items[1..]
        .iter()
        .map(|i| i.evidence.evidence_id.as_str())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["relations_truncated"]);

    // The request's own limit counts the neighbors too, and cutting at it is the caller's choice,
    // as it is for the direct hits: no gap.
    let response = ask(&w, &pinned(1)).await;
    assert_eq!(native_ids(&response), ["a"]);
    assert!(response.complete, "{:?}", response.gaps);
    let response = ask(&w, &pinned(3)).await;
    assert_eq!(response.items.len(), 3);
    assert!(response.complete, "{:?}", response.gaps);
    w.db.finish().await;
}

#[tokio::test]
async fn a_code_object_at_another_revision_than_the_snapshot_gets_no_neighbors() {
    let w = world().await;
    let issue = ingest(&w, "1").await;
    let _ = issue;
    let mut item = ingest_item("src/lib.rs", "code");
    item["object"] = json!({"type": "file", "native_id": "src/lib.rs", "revision": SHA});
    let file = write_evidence(
        &w.scope,
        &w.db.api,
        w.binding,
        &serde_json::from_value(item).unwrap(),
    )
    .await
    .unwrap()
    .evidence_id;
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(&file)
    .bind(w.repository)
    .execute(&w.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'file', 'src/lib.rs', 'issue', '1', 'implements', 'src/lib.rs', 1, 2, $3, \
             'resolved', 1, $2, 1)",
    )
    .bind(w.repository)
    .bind(&file)
    .bind(SHA)
    .execute(&w.db.api)
    .await
    .unwrap();
    let g = ready(&w, SHA).await;
    let at = |revision: &str| {
        json!({"snapshot": {"generation": g}, "objects": [
            {"type": "file", "native_id": "src/lib.rs", "revision": revision}]})
    };
    // At the snapshot's revision the file is found and its edge brings the issue.
    let response = ask(&w, &at(SHA)).await;
    assert_eq!(native_ids(&response), ["src/lib.rs", "1"]);
    assert!(response.complete, "{:?}", response.gaps);
    // At another revision the edges of the snapshot say nothing about it: no neighbors, and it says so.
    let response = ask(&w, &at(OTHER_SHA)).await;
    assert!(response.items.is_empty(), "{:?}", native_ids(&response));
    assert!(!response.complete);
    assert_eq!(gaps(&response), ["relations_unavailable"]);
    w.db.finish().await;
}

/// `cutoff_at` of the generation, `seconds` earlier, as a contract timestamp.
async fn cutoff_minus(w: &World, generation: i64, seconds: i64) -> String {
    sqlx::query_scalar(
        "SELECT to_char((cutoff_at AT TIME ZONE 'UTC') - make_interval(secs => $2), \
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') FROM snapshots WHERE generation = $1",
    )
    .bind(generation)
    .bind(seconds as f64)
    .fetch_one(&w.db.owner)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_time_before_the_cutoff_gets_no_neighbors_because_the_graph_is_from_the_cutoff() {
    let w = world().await;
    a_and_b(&w).await;
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let g = ready(&w, SHA).await;
    let before = cutoff_minus(&w, g, 1).await;
    let at = cutoff_minus(&w, g, 0).await;
    for pin in [json!({"snapshot": {"generation": g}}), json!({})] {
        let mut earlier = json!({"objects": [object("a")], "as_of": before});
        earlier
            .as_object_mut()
            .unwrap()
            .extend(pin.as_object().unwrap().clone());
        let response = ask(&w, &earlier).await;
        // The evidence itself existed then; the links of a later graph are not shown as old ones.
        assert_eq!(native_ids(&response), ["a"], "{pin}");
        assert!(!response.complete, "{pin}");
        assert_eq!(gaps(&response), ["relations_unavailable"], "{pin}");

        // At the cutoff itself the graph is the one that was built.
        let mut exact = json!({"objects": [object("a")], "as_of": at});
        exact
            .as_object_mut()
            .unwrap()
            .extend(pin.as_object().unwrap().clone());
        let response = ask(&w, &exact).await;
        assert_eq!(native_ids(&response), ["a", "b"], "{pin}");
        assert!(response.complete, "{pin}: {:?}", response.gaps);
    }
    // No object asked for, nothing to expand, so nothing is missing.
    let response = ask(&w, &json!({"snapshot": {"generation": g}, "as_of": before})).await;
    assert!(response.complete, "{:?}", response.gaps);
    w.db.finish().await;
}

#[tokio::test]
async fn a_text_query_takes_no_neighbors() {
    let w = world().await;
    a_and_b(&w).await;
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "text": "content"}),
    )
    .await;
    assert!(
        reasons(&response)
            .iter()
            .all(|(_, reason)| reason == "text_match")
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_revoked_stale_or_out_of_purpose_edge_is_not_a_neighbor() {
    let w = world().await;
    let a = ingest(&w, "a").await;
    let revoked = ingest(&w, "revoked").await;
    let stale = ingest(&w, "stale").await;
    let other_purpose = ingest(&w, "other_purpose").await;
    let kept = ingest(&w, "kept").await;
    for (id, name) in [
        (&revoked, "revoked"),
        (&stale, "stale"),
        (&other_purpose, "other_purpose"),
        (&kept, "kept"),
    ] {
        refers(&w, id, name, "a").await;
    }
    let _ = a;
    let g = ready(&w, SHA).await;
    let pinned = json!({"snapshot": {"generation": g}, "objects": [object("a")]});
    assert_eq!(native_ids(&ask(&w, &pinned).await).len(), 5);

    // Revoked after the build: the relation is hidden at once, before any purge ran.
    let revoke = json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": object("revoked"), "reason": "owner request (synthetic)", "effective_at": ago(5)
    });
    let policy = w.db.policy("tenant-a", w.repository).await;
    let (status, _) = post_json(&app(&w.db, 5000), "/v1/revoke", Some(&policy), &revoke).await;
    assert_eq!(status, StatusCode::OK);
    // The permission check of one is older than the binding allows.
    sqlx::query(
        "UPDATE acl_state SET acl_checked_at = now() - interval '2 hours' WHERE evidence_id = $1",
    )
    .bind(&stale)
    .execute(&w.db.owner)
    .await
    .unwrap();
    // The binding of one does not list the purpose of the query.
    let other =
        w.db.binding(
            w.repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    sqlx::query("UPDATE source_bindings SET purposes = ARRAY['onboarding'] WHERE binding_id = $1")
        .bind(other)
        .execute(&w.db.owner)
        .await
        .unwrap();
    sqlx::query("UPDATE evidence SET binding_id = $1 WHERE evidence_id = $2")
        .bind(other)
        .bind(&other_purpose)
        .execute(&w.db.owner)
        .await
        .unwrap();

    let response = ask(&w, &pinned).await;
    assert_eq!(
        native_ids(&response).len(),
        2,
        "{:?}",
        native_ids(&response)
    );
    let mut ids = native_ids(&response);
    ids.sort();
    assert_eq!(ids, ["a", "kept"]);
    w.db.finish().await;
}

/// The edge `from -> to` is claimed by the evidence `by`; every object has evidence of its own.
async fn claims(w: &World, by: &str, from: &str, to: &str) {
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1) \
         ON CONFLICT DO NOTHING",
    )
    .bind(by)
    .bind(w.repository)
    .execute(&w.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', $2, 'issue', $3, 'refers_to', 'resolved', 1, $4, 1)",
    )
    .bind(w.repository)
    .bind(from)
    .bind(to)
    .bind(by)
    .execute(&w.db.api)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_outgoing_edge_whose_own_evidence_is_revoked_stale_expired_or_out_of_purpose_is_not_followed()
 {
    let w = world().await;
    ingest(&w, "a").await;
    // The target of each edge is readable; only the evidence that claims the edge is not.
    let cases = ["revoked", "stale", "expired", "other_purpose", "kept"];
    let mut by = std::collections::HashMap::new();
    for case in cases {
        ingest(&w, &format!("target_{case}")).await;
        let claim = ingest(&w, &format!("claim_{case}")).await;
        claims(&w, &claim, "a", &format!("target_{case}")).await;
        by.insert(case, claim);
    }
    let g = ready(&w, SHA).await;
    let pinned = json!({"snapshot": {"generation": g}, "objects": [object("a")]});
    assert_eq!(native_ids(&ask(&w, &pinned).await).len(), 6);

    let revoke = json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": object("claim_revoked"), "reason": "owner request (synthetic)", "effective_at": ago(5)
    });
    let policy = w.db.policy("tenant-a", w.repository).await;
    let (status, _) = post_json(&app(&w.db, 5000), "/v1/revoke", Some(&policy), &revoke).await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query(
        "UPDATE acl_state SET acl_checked_at = now() - interval '2 hours' WHERE evidence_id = $1",
    )
    .bind(&by["stale"])
    .execute(&w.db.owner)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE acl_state SET valid_to = now() - interval '1 second' WHERE evidence_id = $1",
    )
    .bind(&by["expired"])
    .execute(&w.db.owner)
    .await
    .unwrap();
    let other =
        w.db.binding(
            w.repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    sqlx::query("UPDATE source_bindings SET purposes = ARRAY['onboarding'] WHERE binding_id = $1")
        .bind(other)
        .execute(&w.db.owner)
        .await
        .unwrap();
    sqlx::query("UPDATE evidence SET binding_id = $1 WHERE evidence_id = $2")
        .bind(other)
        .bind(&by["other_purpose"])
        .execute(&w.db.owner)
        .await
        .unwrap();

    // Not pinned: the window ends now, so the edge whose evidence ran out a moment ago is over.
    // (A pinned query is replayed at the cutoff of its snapshot, when that evidence still held.)
    let response = ask(&w, &json!({"objects": [object("a")]})).await;
    let mut ids = native_ids(&response);
    ids.sort();
    assert_eq!(ids, ["a", "target_kept"], "{ids:?}");
    w.db.finish().await;
}

#[tokio::test]
async fn an_edge_to_a_code_object_brings_only_its_evidence_at_the_snapshot_revision() {
    let w = world().await;
    let issue = ingest(&w, "1").await;
    // Connectors send code again at every revision: three revisions of the same file.
    for revision in [SHA, OTHER_SHA, "cccccccccccccccccccccccccccccccccccccccc"] {
        let mut item = ingest_item("src/lib.rs", &format!("code at {revision}"));
        item["object"] = json!({"type": "file", "native_id": "src/lib.rs", "revision": revision});
        write_evidence(
            &w.scope,
            &w.db.api,
            w.binding,
            &serde_json::from_value(item).unwrap(),
        )
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 1)",
    )
    .bind(&issue)
    .bind(w.repository)
    .execute(&w.db.api)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', '1', 'file', 'src/lib.rs', 'touches', 'resolved', 1, $2, 1)",
    )
    .bind(w.repository)
    .bind(&issue)
    .execute(&w.db.api)
    .await
    .unwrap();
    let g = ready(&w, SHA).await;
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [object("1")]}),
    )
    .await;
    let revisions: Vec<(String, String)> = response
        .items
        .iter()
        .map(|i| {
            (
                i.evidence.object.native_id.as_str().to_owned(),
                i.evidence.object.revision.as_str().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        revisions,
        [
            ("1".to_owned(), "3".to_owned()),
            ("src/lib.rs".to_owned(), SHA.to_owned())
        ]
    );
    assert!(response.complete, "{:?}", response.gaps);
    w.db.finish().await;
}

#[tokio::test]
async fn a_pinned_query_does_not_see_what_was_ingested_after_its_cutoff() {
    let w = world().await;
    ingest(&w, "early").await;
    let g = ready(&w, SHA).await;
    // No pause: the cutoff is a position in the order of writes, not a time, so a batch that
    // commits in the same second as the rebuild's creation is still after it.
    ingest(&w, "late").await;
    let pinned = ask(&w, &json!({"snapshot": {"generation": g}})).await;
    assert_eq!(native_ids(&pinned), ["early"]);
    // As of an earlier time it is narrower still; a later as_of does not widen it past the cutoff.
    let later = ask(&w, &json!({"snapshot": {"generation": g}, "as_of": ago(0)})).await;
    assert_eq!(native_ids(&later), ["early"]);
    let earlier = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "as_of": ago(3600)}),
    )
    .await;
    assert!(earlier.items.is_empty());
    // Without a pin it is current.
    let mut current = native_ids(&ask(&w, &json!({})).await);
    current.sort();
    assert_eq!(current, ["early", "late"]);
    w.db.finish().await;
}

#[tokio::test]
async fn revoked_evidence_disappears_from_a_pinned_query() {
    let w = world().await;
    ingest(&w, "a").await;
    ingest(&w, "b").await;
    let g = ready(&w, SHA).await;
    let pinned = json!({"snapshot": {"generation": g}});
    assert_eq!(native_ids(&ask(&w, &pinned).await).len(), 2);
    let policy = w.db.policy("tenant-a", w.repository).await;
    let revoke = json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": object("a"), "reason": "owner request (synthetic)", "effective_at": ago(5)
    });
    post_json(&app(&w.db, 5000), "/v1/revoke", Some(&policy), &revoke).await;
    assert_eq!(native_ids(&ask(&w, &pinned).await), ["b"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_generation_that_can_not_answer_gives_a_gap_and_no_items() {
    let w = world().await;
    ingest(&w, "a").await;
    let building_generation = building(&w, SHA).await;
    // Nothing built it yet, so it is only building.
    let r = ask(
        &w,
        &json!({"snapshot": {"generation": building_generation}}),
    )
    .await;
    assert!(r.items.is_empty() && r.snapshot.is_none() && !r.complete);
    assert_eq!(gaps(&r), ["snapshot_unavailable"]);

    drain_worker(&w).await;
    let g = building_generation;
    let ok = ask(&w, &json!({"snapshot": {"generation": g}})).await;
    assert_eq!(native_ids(&ok), ["a"]);

    // Missing; and a revision that is not the snapshot's.
    for extra in [
        json!({"snapshot": {"generation": g + 100}}),
        json!({"snapshot": {"generation": g}, "revision": OTHER_SHA}),
        json!({"revision": OTHER_SHA}),
        json!({"snapshot": {"generation": 9_007_199_254_740_991_u64}}),
    ] {
        let r = ask(&w, &extra).await;
        assert!(
            r.items.is_empty() && r.snapshot.is_none() && r.revision.is_none(),
            "{extra}"
        );
        assert_eq!(gaps(&r), ["snapshot_unavailable"], "{extra}");
    }

    // Fenced and purged say so, and return no item, locator or excerpt.
    for state in ["fenced", "purged"] {
        sqlx::query("UPDATE snapshots SET state = $2 WHERE generation = $1")
            .bind(g)
            .bind(state)
            .execute(&w.db.owner)
            .await
            .unwrap();
        for extra in [
            json!({"snapshot": {"generation": g}}),
            json!({"snapshot": {"generation": g}, "revision": SHA}),
        ] {
            let r = ask(&w, &extra).await;
            assert!(
                r.items.is_empty() && r.snapshot.is_none() && !r.complete,
                "{state}"
            );
            assert_eq!(gaps(&r), ["snapshot_fenced"], "{state}");
        }
        // The revision alone finds no ready generation any more.
        let r = ask(&w, &json!({"revision": SHA})).await;
        assert_eq!(gaps(&r), ["snapshot_unavailable"]);
    }
    w.db.finish().await;
}

/// #7, criterion 3: a pull request head the index has not caught up with is a gap. The snapshot
/// of the default branch is ready, holds evidence at its own revision, and is never passed off as
/// the head: not by revision, not with a stale generation pin, not while the head is building.
#[tokio::test]
async fn a_head_the_index_is_behind_is_a_gap_and_never_the_default_branch() {
    let w = world().await;
    ingest(&w, "a").await;
    let mut code = ingest_item("src/lib.rs", "code on the default branch");
    code["object"] = json!({"type": "file", "native_id": "src/lib.rs", "revision": SHA});
    let code = serde_json::from_value(code).unwrap();
    write_evidence(&w.scope, &w.db.api, w.binding, &code)
        .await
        .unwrap();
    let main = ready(&w, SHA).await;
    let head = OTHER_SHA;

    // The control: the default branch answers for itself, by revision and by generation.
    for extra in [
        json!({"revision": SHA}),
        json!({"snapshot": {"generation": main}}),
    ] {
        let r = ask(&w, &extra).await;
        assert!(r.snapshot.is_some(), "{extra}");
        assert!(native_ids(&r).contains(&"src/lib.rs".to_owned()), "{extra}");
    }

    // The head has no snapshot: no item, no snapshot, no revision, and the gap says why.
    for extra in [
        json!({"revision": head}),
        json!({"revision": head, "snapshot": {"generation": main}}),
    ] {
        let r = ask(&w, &extra).await;
        assert!(
            r.items.is_empty() && r.snapshot.is_none() && r.revision.is_none() && !r.complete,
            "{extra}"
        );
        assert_eq!(gaps(&r), ["snapshot_unavailable"], "{extra}");
    }

    // A snapshot still being built for the head does not answer either.
    building(&w, head).await;
    let r = ask(&w, &json!({"revision": head})).await;
    assert!(r.items.is_empty() && r.snapshot.is_none() && !r.complete);
    assert_eq!(gaps(&r), ["snapshot_unavailable"]);

    // Two heads at once: one caught up, one behind. Each gets only its own.
    let behind = "cccccccccccccccccccccccccccccccccccccccc";
    drain_worker(&w).await;
    let r = ask(&w, &json!({"revision": head})).await;
    assert_eq!(r.revision.as_ref().map(|x| x.as_str()), Some(head));
    assert!(r.snapshot.is_some() && r.complete);
    assert!(
        !native_ids(&r).contains(&"src/lib.rs".to_owned()),
        "the default branch's code evidence must not answer for the head: {:?}",
        native_ids(&r)
    );
    let r = ask(&w, &json!({"revision": behind})).await;
    assert!(r.items.is_empty() && r.snapshot.is_none() && !r.complete);
    assert_eq!(gaps(&r), ["snapshot_unavailable"]);
    w.db.finish().await;
}

/// Code evidence is answered at exactly the revision of the snapshot; issues have no revision of
/// that kind and come back for every snapshot.
#[tokio::test]
async fn a_pinned_query_returns_code_evidence_at_its_own_revision_only() {
    let w = world().await;
    ingest(&w, "issue-1").await;
    for (revision, text) in [(SHA, "main code"), (OTHER_SHA, "head code")] {
        let mut item = ingest_item("src/lib.rs", text);
        item["object"] = json!({"type": "file", "native_id": "src/lib.rs", "revision": revision});
        let item = serde_json::from_value(item).unwrap();
        write_evidence(&w.scope, &w.db.api, w.binding, &item)
            .await
            .unwrap();
    }
    let main = ready(&w, SHA).await;
    let head = ready(&w, OTHER_SHA).await;
    let code_at = |r: &QueryResponse| -> Vec<String> {
        r.items
            .iter()
            .filter(|i| i.evidence.object.object_type.as_str() == "file")
            .map(|i| i.evidence.object.revision.as_str().to_owned())
            .collect()
    };
    for (extra, revision) in [
        (json!({"revision": SHA}), SHA),
        (json!({"snapshot": {"generation": main}}), SHA),
        (json!({"revision": OTHER_SHA}), OTHER_SHA),
        (json!({"snapshot": {"generation": head}}), OTHER_SHA),
    ] {
        let r = ask(&w, &extra).await;
        assert_eq!(code_at(&r), [revision], "{extra}");
        assert!(native_ids(&r).contains(&"issue-1".to_owned()), "{extra}");
        assert!(r.complete && r.gaps.is_empty(), "{extra}");
    }
    // Asking for the other revision's code object under this snapshot finds nothing.
    let other = json!({"type": "file", "native_id": "src/lib.rs", "revision": SHA});
    let r = ask(&w, &json!({"revision": OTHER_SHA, "objects": [other]})).await;
    // The one gap is the documented one for a code object outside the snapshot's revision: it
    // follows from the request alone and says nothing about the evidence that was left out.
    assert!(r.items.is_empty(), "{r:?}");
    assert_eq!(gaps(&r), ["relations_unavailable"]);
    // Without a pin nothing is restricted.
    let r = ask(&w, &json!({})).await;
    assert_eq!(code_at(&r).len(), 2);
    w.db.finish().await;
}

#[tokio::test]
async fn the_generation_number_of_another_repository_is_a_missing_snapshot() {
    let w = world().await;
    ingest(&w, "a").await;
    let other =
        w.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    let mut tx = w.db.api.begin().await.unwrap();
    let g = create_building(&w.scope, &mut tx, other, SHA, true, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    drain_worker(&w).await;
    let r = ask(&w, &json!({"snapshot": {"generation": g}})).await;
    assert!(r.items.is_empty() && r.snapshot.is_none());
    assert_eq!(gaps(&r), ["snapshot_unavailable"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_revision_alone_finds_the_newest_ready_generation_built_for_it() {
    let w = world().await;
    ingest(&w, "a").await;
    let first = ready(&w, SHA).await;
    let second = ready(&w, OTHER_SHA).await;
    let third = ready(&w, SHA).await;
    let r = ask(&w, &json!({"revision": SHA})).await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(third).unwrap())
    );
    assert_eq!(r.revision.as_ref().map(|x| x.as_str()), Some(SHA));
    let r = ask(&w, &json!({"revision": OTHER_SHA})).await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(second).unwrap())
    );
    // Both together must agree.
    let r = ask(
        &w,
        &json!({"revision": SHA, "snapshot": {"generation": first}}),
    )
    .await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(first).unwrap())
    );
    w.db.finish().await;
}

#[tokio::test]
async fn without_a_pin_the_latest_ready_generation_gives_the_relations_and_the_time_stays_now() {
    let w = world().await;
    // No ready snapshot: a plain answer, as before.
    a_and_b(&w).await;
    let r = ask(&w, &json!({"objects": [object("a")]})).await;
    assert!(r.snapshot.is_none() && r.revision.is_none() && r.complete);
    assert_eq!(native_ids(&r), ["a"]);

    let g = ready(&w, SHA).await;
    let r = ask(&w, &json!({"objects": [object("a")]})).await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(g).unwrap())
    );
    assert!(r.revision.is_none());
    assert_eq!(native_ids(&r), ["a", "b"]);
    // Evidence ingested since is current, as it is for any unpinned query.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    ingest(&w, "late").await;
    let mut ids = native_ids(&ask(&w, &json!({})).await);
    ids.sort();
    assert_eq!(ids, ["a", "b", "late"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_pull_request_snapshot_newer_than_the_default_one_is_not_borrowed_by_an_unpinned_query() {
    let w = world().await;
    a_and_b(&w).await;
    let default = ready(&w, SHA).await;
    // A rebuild for a pull request head, later and with no `default`: it has no edge at its own
    // revision, so borrowing its generation would lose the neighbor `b`.
    let pull_request = building_of(&w, OTHER_SHA, false).await;
    drain_worker(&w).await;

    let r = ask(&w, &json!({"objects": [object("a")]})).await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(default).unwrap())
    );
    assert_eq!(native_ids(&r), ["a", "b"]);

    // Pinned to the pull request head, the query still reads that generation.
    let r = ask(
        &w,
        &json!({"snapshot": {"generation": pull_request}, "objects": [object("a")]}),
    )
    .await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(pull_request).unwrap())
    );
    let r = ask(
        &w,
        &json!({"revision": OTHER_SHA, "objects": [object("a")]}),
    )
    .await;
    assert_eq!(
        r.snapshot.as_ref().map(|s| s.generation),
        Some(u64::try_from(pull_request).unwrap())
    );
    w.db.finish().await;
}

/// `a` and `b` are readable and open to a model of `example-region`; only the evidence `k` claims
/// the edge `a -> b`. Returns `k`.
async fn model_open_edge_by_k(w: &World) -> String {
    ingest(w, "a").await;
    ingest(w, "b").await;
    let k = ingest(w, "k").await;
    claims(w, &k, "a", "b").await;
    sqlx::query(
        "UPDATE source_bindings SET external_model = true, model_regions = '{example-region}'",
    )
    .execute(&w.db.owner)
    .await
    .unwrap();
    k
}

async fn ids_for(w: &World, g: i64, recipient: &Value) -> Vec<String> {
    let mut ids = native_ids(
        &ask(
            w,
            &json!({"snapshot": {"generation": g}, "objects": [object("a")], "recipients": [recipient]}),
        )
        .await,
    );
    ids.sort();
    ids
}

#[tokio::test]
async fn a_neighbor_is_not_followed_when_the_evidence_of_its_edge_is_closed_to_the_recipient() {
    let w = world().await;
    let k = model_open_edge_by_k(&w).await;
    // The evidence of the edge lives in a binding that is closed to models.
    let closed =
        w.db.binding(
            w.repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    sqlx::query("UPDATE evidence SET binding_id = $1 WHERE evidence_id = $2")
        .bind(closed)
        .bind(&k)
        .execute(&w.db.owner)
        .await
        .unwrap();
    let g = ready(&w, SHA).await;
    let model = json!({"type": "model", "region": "example-region"});
    let person = json!({"type": "person"});
    // The model could read b, but it would learn the link a -> b from what only k says.
    assert_eq!(ids_for(&w, g, &model).await, ["a"]);
    assert_eq!(ids_for(&w, g, &person).await, ["a", "b"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_neighbor_is_not_followed_when_the_evidence_of_its_edge_is_restricted() {
    let w = world().await;
    let k = model_open_edge_by_k(&w).await;
    sqlx::query("UPDATE acl_state SET sensitivity = 'restricted' WHERE evidence_id = $1")
        .bind(&k)
        .execute(&w.db.owner)
        .await
        .unwrap();
    let g = ready(&w, SHA).await;
    assert_eq!(
        ids_for(&w, g, &json!({"type": "person"})).await,
        ["a"],
        "no excerpt may come from k, so its edge is not shown either"
    );
    w.db.finish().await;
}

/// `hub` points at `t0..t{n}`, each edge claimed by evidence of its own (`k0..`).
async fn hub_with_edges(w: &World, n: usize) {
    ingest(w, "hub").await;
    for i in 0..n {
        ingest(w, &format!("t{i}")).await;
        let k = ingest(w, &format!("k{i}")).await;
        claims(w, &k, "hub", &format!("t{i}")).await;
    }
}

fn hub_object() -> Object {
    Object {
        object_type: NonEmpty::parse("issue").unwrap(),
        native_id: NonEmpty::parse("hub").unwrap(),
        revision: NonEmpty::parse("3").unwrap(),
        fragment: None,
    }
}

/// Runs the neighbor read for `hub` straight against the database.
async fn related_of_hub(
    w: &World,
    g: i64,
    recipients: &[Recipient],
    max_edge_evidence: usize,
) -> kb_service::db::query::Related {
    let repo = RepoRef {
        org: NonEmpty::parse("example-org").unwrap(),
        provider_instance: NonEmpty::parse("scm.example.invalid").unwrap(),
        repository: NonEmpty::parse("repo-17").unwrap(),
    };
    let mut conn = w.db.api.acquire().await.unwrap();
    let window = Window {
        as_of: None,
        now: database_now(&mut conn).await.unwrap(),
        max_ingest_seq: None,
    };
    let filter = Filter {
        repo: &repo,
        window: &window,
        objects: None,
        text: None,
        purpose: "review",
        limit: 50,
        code_revision: None,
    };
    let nodes = [hub_object()];
    let around = Neighborhood {
        nodes: &nodes,
        generation: Generation {
            number: g,
            git_sha: SHA,
        },
        exclude: &[],
        recipients,
        max_edge_evidence,
    };
    find_related_rows(&w.scope, &mut conn, &filter, &around, 50)
        .await
        .unwrap()
}

fn person() -> Recipient {
    serde_json::from_value(json!({"type": "person"})).unwrap()
}

#[tokio::test]
async fn the_edge_evidence_read_for_outgoing_neighbors_is_bounded_and_a_cut_is_reported() {
    let w = world().await;
    hub_with_edges(&w, 3).await;
    let g = ready(&w, SHA).await;
    let all = related_of_hub(&w, g, &[person()], 3).await;
    assert!(!all.edges_truncated);
    assert_eq!(all.rows.len(), 3);
    let cut = related_of_hub(&w, g, &[person()], 2).await;
    assert!(cut.edges_truncated);
    assert_eq!(cut.rows.len(), 2, "only what the bounded edges point at");
    w.db.finish().await;
}

#[tokio::test]
async fn a_query_without_recipients_follows_no_outgoing_edge_and_reports_no_gap() {
    let w = world().await;
    hub_with_edges(&w, 2).await;
    let g = ready(&w, SHA).await;
    let related = related_of_hub(&w, g, &[], 1).await;
    assert!(related.rows.is_empty());
    assert!(
        !related.edges_truncated,
        "nothing was read, so nothing was cut"
    );
    let response = ask(
        &w,
        &json!({"snapshot": {"generation": g}, "objects": [json!({"type": "issue", "native_id": "hub", "revision": "3"})], "recipients": []}),
    )
    .await;
    assert_eq!(native_ids(&response), ["hub"]);
    assert!(!gaps(&response).contains(&"relations_truncated"));
    w.db.finish().await;
}

fn model() -> Recipient {
    serde_json::from_value(json!({"type": "model", "region": "example-region"})).unwrap()
}

/// `hub` has `closed` outgoing edges whose evidence lives in a binding closed to models, and `open`
/// more whose evidence is open to a model of `example-region`.
async fn hub_with_closed_and_open_edges(w: &World, closed: usize, open: usize) {
    hub_with_edges(w, closed + open).await;
    sqlx::query(
        "UPDATE source_bindings SET external_model = true, model_regions = '{example-region}' \
         WHERE binding_id = $1",
    )
    .bind(w.binding)
    .execute(&w.db.owner)
    .await
    .unwrap();
    let shut =
        w.db.binding(
            w.repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    for i in 0..closed {
        sqlx::query(
            "UPDATE evidence SET binding_id = $1 WHERE repository_id = $2 AND native_id = $3",
        )
        .bind(shut)
        .bind(w.repository)
        .bind(format!("k{i}"))
        .execute(&w.db.owner)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn edge_evidence_closed_to_a_model_does_not_make_a_gap_for_that_model() {
    let w = world().await;
    hub_with_closed_and_open_edges(&w, 3, 0).await;
    let g = ready(&w, SHA).await;
    // More closed edges than the bound: a model must not learn that they exist.
    let for_model = related_of_hub(&w, g, &[model()], 2).await;
    assert!(!for_model.edges_truncated);
    assert!(for_model.rows.is_empty());
    // A person may be told about all of them, so the same bound is a gap.
    let for_person = related_of_hub(&w, g, &[person()], 2).await;
    assert!(for_person.edges_truncated);
    assert_eq!(for_person.rows.len(), 2);
    w.db.finish().await;
}

#[tokio::test]
async fn edge_evidence_closed_to_the_recipients_does_not_use_up_the_bound() {
    let w = world().await;
    hub_with_closed_and_open_edges(&w, 3, 1).await; // k0..k2 closed, k3 open
    let g = ready(&w, SHA).await;
    let for_model = related_of_hub(&w, g, &[model()], 1).await;
    assert!(!for_model.edges_truncated);
    let ids: Vec<&str> = for_model
        .rows
        .iter()
        .map(|r| r.row.native_id.as_str())
        .collect();
    assert_eq!(ids, ["t3"]);
    w.db.finish().await;
}

/// The binding names and cursors of a generation are for the operator that asked for it. A reader
/// gets the generation number and nothing about how the generation was made.
#[tokio::test]
async fn a_reader_is_not_told_which_sources_a_generation_was_made_from() {
    let w = world().await;
    let item = serde_json::from_value(ingest_item("early", "text")).unwrap();
    let checkpoint = kb_service::db::sync::Checkpoint {
        after: 0,
        advance_to: Some("position-from-the-source".to_owned()),
    };
    kb_service::db::evidence::write_batch(
        &w.scope,
        &w.db.api,
        w.binding,
        &[item],
        Some(&checkpoint),
    )
    .await
    .unwrap();
    let g = ready(&w, SHA).await;
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM snapshot_sources")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(recorded, 1);
    let mut request = query_request("repo-17", &json!({"snapshot": {"generation": g}}));
    request["recipients"] = json!([{"type": "person"}]);
    let (status, body) = post_json(&app(&w.db, 5000), "/v1/query", Some(&w.token), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["snapshot"], json!({"generation": g}));
    // The answer holds the evidence, which names its own binding as it always did; nothing of the
    // record of the generation is in it.
    let text = body.to_string();
    for leaked in ["sources", "position-from-the-source", "checkpoint"] {
        assert!(!text.contains(leaked), "{leaked} is in the answer: {text}");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn a_query_pinned_to_a_snapshot_carries_no_sync_gaps_but_an_unpinned_one_does() {
    let w = world().await;
    // The binding is tracked (the helper turns it off) and has never synced.
    sqlx::query("UPDATE source_bindings SET freshness_limit_seconds = 86400")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let g = ready(&w, SHA).await;
    let unpinned = ask(&w, &json!({})).await;
    assert!(
        unpinned
            .gaps
            .iter()
            .any(|gap| gap.as_str() == "sync_never binding=tracker-east"),
        "{:?}",
        unpinned.gaps
    );
    for pin in [
        json!({"snapshot": {"generation": g}}),
        json!({"revision": SHA}),
    ] {
        let pinned = ask(&w, &pin).await;
        assert!(pinned.snapshot.is_some());
        assert!(
            pinned
                .gaps
                .iter()
                .all(|gap| !gap.as_str().starts_with("sync_")),
            "{:?}",
            pinned.gaps
        );
    }
    w.db.finish().await;
}
