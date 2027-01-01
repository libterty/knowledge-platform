#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Building a snapshot: which claims become the relations of a generation, and how the build ends.
//! The data is synthetic.

mod common;
use common::TestDb;
use kb_contract::RevokeRequest;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::revoke::revoke;
use kb_service::db::snapshots::{
    create_building, get, latest_ready, latest_ready_for_revision, materialize, publish,
};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    east: i64,
    other_repository: i64,
    other_east: i64,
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
    let other_repository = db
        .repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
        .await;
    let other_east = db
        .binding(
            other_repository,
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
        other_repository,
        other_east,
    }
}

/// An edge as a claim states it. `location` is `(path, line_start, line_end, revision)`.
#[derive(Clone, Copy)]
struct Edge<'a> {
    from: &'a str,
    to: &'a str,
    location: Option<(&'a str, i32, i32, &'a str)>,
    resolution: &'a str,
    confidence: f64,
    method: Option<&'a str>,
}

fn edge<'a>(from: &'a str, to: &'a str) -> Edge<'a> {
    Edge {
        from,
        to,
        location: None,
        resolution: "resolved",
        confidence: 1.0,
        method: None,
    }
}

/// Stores claim set `number` of `evidence`, recorded `seconds` from now, with its edges, as the
/// owner (the API cannot choose the time).
async fn claim_set(
    pool: &PgPool,
    repository: i64,
    evidence: &str,
    number: i32,
    seconds: i64,
    edges: &[Edge<'_>],
) {
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set, recorded_at) \
         VALUES ($1, $2, $3, date_trunc('second', now()) + make_interval(secs => $4))",
    )
    .bind(evidence)
    .bind(repository)
    .bind(number)
    .bind(seconds as f64)
    .execute(pool)
    .await
    .unwrap();
    for e in edges {
        sqlx::query(
            "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
                 path, line_start, line_end, revision, resolution, confidence, evidence_id, claim_set, method) \
             VALUES ($1, 'issue', $2, 'symbol', $3, 'mentions', $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(repository)
        .bind(e.from)
        .bind(e.to)
        .bind(e.location.map(|l| l.0))
        .bind(e.location.map(|l| l.1))
        .bind(e.location.map(|l| l.2))
        .bind(e.location.map(|l| l.3))
        .bind(e.resolution)
        .bind(e.confidence)
        .bind(evidence)
        .bind(number)
        .bind(e.method)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// A new building snapshot of the default branch at `git_sha`, as the rebuild endpoint makes it
/// (`kb_api`) for a request with `default: true`.
async fn snapshot(w: &World, git_sha: &str) -> i64 {
    snapshot_of(w, git_sha, true).await
}

async fn snapshot_of(w: &World, git_sha: &str, is_default: bool) -> i64 {
    let mut tx = w.db.api.begin().await.unwrap();
    let generation = create_building(&w.scope, &mut tx, w.repository, git_sha, is_default, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    generation
}

async fn build(w: &World, generation: i64) -> u64 {
    let mut tx = w.db.worker.begin().await.unwrap();
    let rows = materialize(&w.scope, &mut tx, w.repository, generation)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    rows
}

/// `(from_id, to_id)` of the relations of a generation, sorted.
async fn relations(w: &World, generation: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT from_id, to_id FROM relations WHERE repository_id = $1 AND generation = $2 \
         ORDER BY from_id, to_id",
    )
    .bind(w.repository)
    .bind(generation)
    .fetch_all(&w.db.owner)
    .await
    .unwrap()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

#[tokio::test]
async fn only_the_newest_set_of_each_piece_of_evidence_becomes_relations() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "x").await;
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        1,
        0,
        &[edge("a", "old"), edge("a", "kept")],
    )
    .await;
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        2,
        0,
        &[edge("a", "kept"), edge("a", "new")],
    )
    .await;
    claim_set(&w.db.owner, w.repository, &b, 1, 0, &[edge("b", "only")]).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 3);
    assert_eq!(
        relations(&w, g).await,
        pairs(&[("a", "kept"), ("a", "new"), ("b", "only")])
    );
    w.db.finish().await;
}

#[tokio::test]
async fn an_empty_newest_set_retracts_the_claims_before_it() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "gone")]).await;
    claim_set(&w.db.owner, w.repository, &a, 2, 0, &[]).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 0);
    assert!(relations(&w, g).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_set_recorded_after_the_cutoff_is_not_used() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "x").await;
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        1,
        0,
        &[edge("a", "at_cutoff")],
    )
    .await;
    // Appended after the snapshot was requested: the set before it still answers.
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        2,
        3600,
        &[edge("a", "later")],
    )
    .await;
    // A set that only exists after the cutoff is no set at the cutoff.
    claim_set(
        &w.db.owner,
        w.repository,
        &b,
        1,
        3600,
        &[edge("b", "later")],
    )
    .await;
    let g = snapshot(&w, SHA).await;
    build(&w, g).await;
    assert_eq!(relations(&w, g).await, pairs(&[("a", "at_cutoff")]));
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_recorded_after_the_cutoff_is_not_used() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let late = w.db.put_evidence(w.east, "late", "x").await;
    sqlx::query(
        "UPDATE evidence SET recorded_at = now() + interval '1 hour' WHERE evidence_id = $1",
    )
    .bind(&late)
    .execute(&w.db.owner)
    .await
    .unwrap();
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "in")]).await;
    claim_set(
        &w.db.owner,
        w.repository,
        &late,
        1,
        0,
        &[edge("late", "out")],
    )
    .await;
    let g = snapshot(&w, SHA).await;
    build(&w, g).await;
    assert_eq!(relations(&w, g).await, pairs(&[("a", "in")]));
    w.db.finish().await;
}

#[tokio::test]
async fn revoked_evidence_and_other_repositories_are_never_used() {
    let w = world().await;
    let kept = w.db.put_evidence(w.east, "kept", "x").await;
    let revoked = w.db.put_evidence(w.east, "revoked", "x").await;
    let foreign = w.db.put_evidence(w.other_east, "foreign", "x").await;
    claim_set(&w.db.owner, w.repository, &kept, 1, 0, &[edge("kept", "k")]).await;
    claim_set(
        &w.db.owner,
        w.repository,
        &revoked,
        1,
        0,
        &[edge("revoked", "r")],
    )
    .await;
    claim_set(
        &w.db.owner,
        w.other_repository,
        &foreign,
        1,
        0,
        &[edge("foreign", "f")],
    )
    .await;
    let request: RevokeRequest = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "revoked", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(10)
    }))
    .unwrap();
    revoke(&w.scope, &w.db.api, w.repository, &request)
        .await
        .unwrap();
    let g = snapshot(&w, SHA).await;
    build(&w, g).await;
    assert_eq!(relations(&w, g).await, pairs(&[("kept", "k")]));
    let in_other: i64 =
        sqlx::query_scalar("SELECT count(*) FROM relations WHERE repository_id = $1")
            .bind(w.other_repository)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(in_other, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_scope_of_another_tenant_builds_nothing_and_finds_nothing() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "x")]).await;
    let g = snapshot(&w, SHA).await;
    let other = TenantScope::for_tests("tenant-b");
    let mut tx = w.db.worker.begin().await.unwrap();
    assert_eq!(
        materialize(&other, &mut tx, w.repository, g).await.unwrap(),
        0
    );
    assert!(!publish(&other, &mut tx, w.repository, g).await.unwrap());
    tx.commit().await.unwrap();
    assert!(relations(&w, g).await.is_empty());
    let mut conn = w.db.api.acquire().await.unwrap();
    assert!(
        get(&other, &mut conn, w.repository, g)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        latest_ready(&other, &mut conn, w.repository)
            .await
            .unwrap()
            .is_none()
    );
    let mut tx = w.db.api.begin().await.unwrap();
    assert_eq!(
        create_building(&other, &mut tx, w.repository, SHA, true, None)
            .await
            .unwrap(),
        None
    );
    tx.rollback().await.unwrap();
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn variants_of_one_edge_in_a_set_become_one_relation_chosen_by_a_fixed_rule() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let weak = Edge {
        resolution: "unknown",
        confidence: 0.5,
        ..edge("a", "t")
    };
    let confident_unknown = Edge {
        resolution: "unknown",
        confidence: 0.9,
        ..edge("a", "t")
    };
    let confident_inferred = Edge {
        resolution: "inferred",
        confidence: 0.9,
        ..edge("a", "t")
    };
    let confident_resolved = Edge {
        resolution: "resolved",
        confidence: 0.9,
        ..edge("a", "t")
    };
    // Stored in an order the rule must not depend on.
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        1,
        0,
        &[
            confident_inferred,
            weak,
            confident_resolved,
            confident_unknown,
        ],
    )
    .await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 1);
    let (resolution, confidence): (String, f64) =
        sqlx::query_as("SELECT resolution, confidence FROM relations WHERE generation = $1")
            .bind(g)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!((resolution.as_str(), confidence), ("resolved", 0.9));
    w.db.finish().await;
}

#[tokio::test]
async fn the_method_is_not_part_of_identity_and_the_smallest_method_breaks_a_tie() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let with = |method| Edge {
        method,
        ..edge("a", "t")
    };
    // Same confidence and resolution: the smallest method wins, whatever the storage order; a
    // missing method loses to any method.
    let tied = [
        with(None),
        with(Some("text")),
        with(Some("tree-sitter/rust@0.24.2:use_alias")),
        with(Some("indexer:scip")),
    ];
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &tied).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 1, "variants collapse to one relation");
    let method: Option<String> =
        sqlx::query_scalar("SELECT method FROM relations WHERE generation = $1")
            .bind(g)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(method.as_deref(), Some("indexer:scip"));
    // Confidence comes before the method.
    let b = w.db.put_evidence(w.east, "b", "y").await;
    let sure = Edge {
        confidence: 0.99,
        ..with(Some("z"))
    };
    let unsure = Edge {
        confidence: 0.5,
        ..with(Some("a"))
    };
    claim_set(&w.db.owner, w.repository, &b, 1, 0, &[unsure, sure]).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(
        build(&w, g).await,
        2,
        "two pieces of evidence, two relations"
    );
    let methods: Vec<Option<String>> =
        sqlx::query_scalar("SELECT method FROM relations WHERE generation = $1 ORDER BY method")
            .bind(g)
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        methods,
        [Some("indexer:scip".to_owned()), Some("z".to_owned())]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn the_database_refuses_a_method_the_contract_refuses() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[]).await;
    for bad in ["", "Text", " a", "a\n", "-a"] {
        let refused = sqlx::query(
            "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, \
                 rel_type, resolution, confidence, evidence_id, claim_set, method) \
             VALUES ($1, 'issue', 'a', 'symbol', 't', 'mentions', 'resolved', 1, $2, 1, $3)",
        )
        .bind(w.repository)
        .bind(&a)
        .bind(bad)
        .execute(&w.db.owner)
        .await;
        assert!(refused.is_err(), "{bad:?}");
        let refused = sqlx::query(
            "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, \
                 rel_type, resolution, confidence, evidence_id, method) \
             VALUES ($1, 1, 'issue', 'a', 'symbol', 't', 'mentions', 'resolved', 1, $2, $3)",
        )
        .bind(w.repository)
        .bind(&a)
        .bind(bad)
        .execute(&w.db.owner)
        .await
        .unwrap_err();
        assert_eq!(
            refused.as_database_error().and_then(|e| e.constraint()),
            Some("relations_method_check"),
            "{bad:?}"
        );
    }
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_edge_from_two_pieces_of_evidence_is_two_relations() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("same", "t")]).await;
    claim_set(&w.db.owner, w.repository, &b, 1, 0, &[edge("same", "t")]).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn an_edge_with_an_end_of_one_hundred_kilobytes_is_built() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let long: String = sqlx::query_scalar(
        "SELECT string_agg(encode(sha256(g::text::bytea), 'hex'), '') FROM generate_series(1, 1600) g",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert!(long.len() >= 100_000);
    let variant = Edge {
        confidence: 0.4,
        ..edge("a", &long)
    };
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        1,
        0,
        &[edge("a", &long), variant, edge(&long, "a")],
    )
    .await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn edges_without_a_location_are_kept_and_code_edges_only_at_the_revision_of_the_snapshot() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let at = |revision| Edge {
        location: Some(("src/a.rs", 1, 2, revision)),
        ..edge("a", "code")
    };
    claim_set(
        &w.db.owner,
        w.repository,
        &a,
        1,
        0,
        &[
            edge("a", "no_location"),
            Edge {
                location: Some(("src/a.rs", 1, 2, SHA)),
                ..edge("a", "at_sha")
            },
            Edge {
                location: Some(("src/a.rs", 1, 2, OTHER_SHA)),
                ..edge("a", "at_other")
            },
            at(OTHER_SHA),
        ],
    )
    .await;
    let g = snapshot(&w, SHA).await;
    build(&w, g).await;
    assert_eq!(
        relations(&w, g).await,
        pairs(&[("a", "at_sha"), ("a", "no_location")])
    );
    let other = snapshot(&w, OTHER_SHA).await;
    build(&w, other).await;
    assert_eq!(
        relations(&w, other).await,
        pairs(&[("a", "at_other"), ("a", "code"), ("a", "no_location")])
    );
    w.db.finish().await;
}

#[tokio::test]
async fn building_twice_changes_nothing_and_only_a_building_snapshot_is_built() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "t")]).await;
    let g = snapshot(&w, SHA).await;
    assert_eq!(build(&w, g).await, 1);
    assert_eq!(build(&w, g).await, 0, "a rerun finds every row there");
    assert_eq!(relations(&w, g).await.len(), 1);

    let mut tx = w.db.worker.begin().await.unwrap();
    assert!(publish(&w.scope, &mut tx, w.repository, g).await.unwrap());
    assert!(
        !publish(&w.scope, &mut tx, w.repository, g).await.unwrap(),
        "already ready"
    );
    tx.commit().await.unwrap();
    // A ready snapshot is final: building it again writes nothing even for new claims.
    claim_set(&w.db.owner, w.repository, &a, 2, 0, &[edge("a", "new")]).await;
    assert_eq!(build(&w, g).await, 0);
    assert_eq!(relations(&w, g).await, pairs(&[("a", "t")]));
    w.db.finish().await;
}

#[tokio::test]
async fn an_abandoned_build_leaves_nothing_and_the_next_one_builds() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "t")]).await;
    let g = snapshot(&w, SHA).await;
    let mut tx = w.db.worker.begin().await.unwrap();
    assert_eq!(
        materialize(&w.scope, &mut tx, w.repository, g)
            .await
            .unwrap(),
        1
    );
    drop(tx);
    assert!(relations(&w, g).await.is_empty());
    assert_eq!(build(&w, g).await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn publishing_makes_the_snapshot_ready_and_stamps_it() {
    let w = world().await;
    let g = snapshot(&w, SHA).await;
    let before = get(
        &w.scope,
        &mut w.db.api.acquire().await.unwrap(),
        w.repository,
        g,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        (before.state.as_str(), before.git_sha.as_str()),
        ("building", SHA)
    );
    assert!(before.published_at.is_none());
    assert!(
        latest_ready(
            &w.scope,
            &mut w.db.api.acquire().await.unwrap(),
            w.repository
        )
        .await
        .unwrap()
        .is_none()
    );

    let mut tx = w.db.worker.begin().await.unwrap();
    assert!(publish(&w.scope, &mut tx, w.repository, g).await.unwrap());
    tx.commit().await.unwrap();
    let mut conn = w.db.api.acquire().await.unwrap();
    let after = get(&w.scope, &mut conn, w.repository, g)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, "ready");
    assert!(after.published_at.is_some());
    assert_eq!(
        latest_ready(&w.scope, &mut conn, w.repository)
            .await
            .unwrap()
            .map(|s| s.generation),
        Some(g)
    );
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_revoked_between_the_read_and_the_publish_leaves_no_relation_behind() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "x").await;
    let b = w.db.put_evidence(w.east, "b", "x").await;
    claim_set(&w.db.owner, w.repository, &a, 1, 0, &[edge("a", "t")]).await;
    claim_set(&w.db.owner, w.repository, &b, 1, 0, &[edge("b", "t")]).await;
    let g = snapshot(&w, SHA).await;

    let mut tx: Transaction<'_, Postgres> = w.db.worker.begin().await.unwrap();
    assert_eq!(
        materialize(&w.scope, &mut tx, w.repository, g)
            .await
            .unwrap(),
        2
    );
    // A revocation commits after the candidates were read and before the build ends.
    let request: RevokeRequest = decode(&json!({
        "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
        "object": {"type": "issue", "native_id": "a", "revision": "1"},
        "reason": "owner request (synthetic)", "effective_at": common::http::ago(10)
    }))
    .unwrap();
    revoke(&w.scope, &w.db.api, w.repository, &request)
        .await
        .unwrap();
    assert!(publish(&w.scope, &mut tx, w.repository, g).await.unwrap());
    tx.commit().await.unwrap();

    assert_eq!(relations(&w, g).await, pairs(&[("b", "t")]));
    let candidates: i64 =
        sqlx::query_scalar("SELECT count(*) FROM relation_candidates WHERE evidence_id = $1")
            .bind(&a)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        candidates, 0,
        "the purge of the revoked evidence ran with it"
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_snapshot_is_found_by_generation_and_revision_in_its_own_repository_only() {
    let w = world().await;
    let g1 = snapshot(&w, SHA).await;
    let g2 = snapshot(&w, OTHER_SHA).await;
    let g3 = snapshot(&w, SHA).await;
    for g in [g1, g2] {
        let mut tx = w.db.worker.begin().await.unwrap();
        publish(&w.scope, &mut tx, w.repository, g).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut conn = w.db.api.acquire().await.unwrap();
    // The newest ready one, not the newest one (g3 is still building).
    assert_eq!(
        latest_ready(&w.scope, &mut conn, w.repository)
            .await
            .unwrap()
            .unwrap()
            .generation,
        g2
    );
    assert_eq!(
        latest_ready_for_revision(&w.scope, &mut conn, w.repository, SHA)
            .await
            .unwrap()
            .unwrap()
            .generation,
        g1
    );
    assert!(
        latest_ready_for_revision(&w.scope, &mut conn, w.repository, &"c".repeat(40))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        get(&w.scope, &mut conn, w.repository, g3)
            .await
            .unwrap()
            .unwrap()
            .state,
        "building"
    );
    // The same number in another repository is another snapshot, or none.
    assert!(
        get(&w.scope, &mut conn, w.other_repository, g1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        get(&w.scope, &mut conn, w.repository, g3 + 1)
            .await
            .unwrap()
            .is_none()
    );
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn asking_for_a_snapshot_queues_its_build_and_records_the_binding() {
    let w = world().await;
    let mut tx = w.db.api.begin().await.unwrap();
    let g = create_building(
        &w.scope,
        &mut tx,
        w.repository,
        SHA,
        true,
        Some("tracker-east"),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    let (kind, generation, evidence): (String, Option<i64>, Option<String>) =
        sqlx::query_as("SELECT kind, generation, evidence_id FROM outbox WHERE repository_id = $1")
            .bind(w.repository)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), generation, evidence),
        ("build_snapshot", Some(g), None)
    );
    let binding: Option<String> = sqlx::query_scalar("SELECT requested_binding FROM snapshots")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(binding.as_deref(), Some("tracker-east"));
    // A rolled back request leaves neither.
    let mut tx = w.db.api.begin().await.unwrap();
    create_building(&w.scope, &mut tx, w.repository, SHA, true, None)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(jobs, 1);
    w.db.finish().await;
}

/// Step 6 of the restore procedure: placeholders for the numbers after `restored` up to `reserved`.
async fn reserve(w: &World, restored: i64, reserved: i64) {
    sqlx::query(
        "INSERT INTO snapshots (repository_id, git_sha) \
         SELECT $1, repeat('0', 40) FROM generate_series(1, $2::bigint)",
    )
    .bind(w.repository)
    .bind(reserved - restored)
    .execute(&w.db.owner)
    .await
    .unwrap();
}

/// The fence of step 6: by the range of numbers inserted, not by `git_sha`.
async fn fence_reserved(w: &World, restored: i64, reserved: i64) -> u64 {
    sqlx::query(
        "UPDATE snapshots SET state = 'fenced' WHERE repository_id = $1 AND state = 'building' \
         AND generation > $2 AND generation <= $3",
    )
    .bind(w.repository)
    .bind(restored)
    .bind(reserved)
    .execute(&w.db.owner)
    .await
    .unwrap()
    .rows_affected()
}

#[tokio::test]
async fn fencing_the_reserved_range_leaves_a_real_building_snapshot_with_the_placeholder_revision()
{
    let w = world().await;
    // The restored database already holds a real build whose revision is forty zeros.
    let real = snapshot(&w, &"0".repeat(40)).await;
    assert_eq!(real, 1);
    // The live database had issued 4: reserve 2..=4.
    reserve(&w, 1, 4).await;
    assert_eq!(fence_reserved(&w, 1, 4).await, 3);
    let states: Vec<(i64, String)> =
        sqlx::query_as("SELECT generation, state FROM snapshots ORDER BY generation")
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        states,
        [
            (1, "building".to_owned()),
            (2, "fenced".to_owned()),
            (3, "fenced".to_owned()),
            (4, "fenced".to_owned())
        ]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn reserving_the_generations_of_the_live_database_after_a_restore_keeps_numbers_unique() {
    // The restored database knows no generation of this repository (a backup from before the
    // first rebuild); the live one had issued 3. The operations guide has the owner reserve them.
    let w = world().await;
    reserve(&w, 0, 3).await;
    assert_eq!(fence_reserved(&w, 0, 3).await, 3);
    let (counter, states): (i64, Vec<String>) = (
        sqlx::query_scalar("SELECT last_generation FROM repositories WHERE repository_id = $1")
            .bind(w.repository)
            .fetch_one(&w.db.owner)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT DISTINCT state FROM snapshots")
            .fetch_all(&w.db.owner)
            .await
            .unwrap(),
    );
    assert_eq!(counter, 3);
    assert_eq!(states, ["fenced"], "no reserved generation can answer");
    // The next rebuild gets the next number, so a replay pinned to 2 never finds another build.
    assert_eq!(snapshot(&w, SHA).await, 4);
    let mut conn = w.db.api.acquire().await.unwrap();
    assert!(
        latest_ready(&w.scope, &mut conn, w.repository)
            .await
            .unwrap()
            .is_none()
    );
    drop(conn);
    w.db.finish().await;
}

async fn publish_now(w: &World, generation: i64) {
    let mut tx = w.db.worker.begin().await.unwrap();
    assert!(
        publish(&w.scope, &mut tx, w.repository, generation)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

async fn unpinned(w: &World) -> Option<i64> {
    latest_ready(
        &w.scope,
        &mut w.db.api.acquire().await.unwrap(),
        w.repository,
    )
    .await
    .unwrap()
    .map(|s| s.generation)
}

#[tokio::test]
async fn a_newer_snapshot_that_is_not_of_the_default_branch_is_not_the_unpinned_one() {
    let w = world().await;
    let default = snapshot_of(&w, SHA, true).await;
    publish_now(&w, default).await;
    let pull_request = snapshot_of(&w, OTHER_SHA, false).await;
    publish_now(&w, pull_request).await;
    assert!(pull_request > default);
    assert_eq!(unpinned(&w).await, Some(default));
    // A pinned read still finds the pull request head.
    let mut conn = w.db.api.acquire().await.unwrap();
    assert_eq!(
        latest_ready_for_revision(&w.scope, &mut conn, w.repository, OTHER_SHA)
            .await
            .unwrap()
            .map(|s| s.generation),
        Some(pull_request)
    );
    // The next default rebuild is newer than both and wins again.
    let next = snapshot_of(&w, SHA, true).await;
    publish_now(&w, next).await;
    assert_eq!(unpinned(&w).await, Some(next));
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn a_repository_with_only_default_snapshots_uses_the_newest_and_one_with_none_of_them_has_none()
 {
    let w = world().await;
    let first = snapshot_of(&w, SHA, true).await;
    publish_now(&w, first).await;
    let second = snapshot_of(&w, OTHER_SHA, true).await;
    publish_now(&w, second).await;
    assert_eq!(unpinned(&w).await, Some(second));
    w.db.finish().await;

    let w = world().await;
    let pull_request = snapshot_of(&w, SHA, false).await;
    publish_now(&w, pull_request).await;
    assert_eq!(unpinned(&w).await, None);
    w.db.finish().await;
}

#[tokio::test]
async fn a_snapshot_written_without_saying_is_not_of_the_default_branch() {
    let w = world().await;
    sqlx::query("INSERT INTO snapshots (repository_id, git_sha) VALUES ($1, $2)")
        .bind(w.repository)
        .bind(SHA)
        .execute(&w.db.api)
        .await
        .unwrap();
    let is_default: bool = sqlx::query_scalar("SELECT is_default FROM snapshots")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert!(!is_default);
    w.db.finish().await;
}

#[tokio::test]
async fn only_the_owner_can_correct_the_default_flag_of_a_snapshot() {
    let w = world().await;
    let g = snapshot_of(&w, SHA, false).await;
    publish_now(&w, g).await;
    assert_eq!(unpinned(&w).await, None);
    for pool in [&w.db.api, &w.db.worker] {
        let refused = sqlx::query("UPDATE snapshots SET is_default = true")
            .execute(pool)
            .await;
        assert!(refused.is_err());
    }
    sqlx::query(
        "UPDATE snapshots SET is_default = true WHERE repository_id = $1 AND generation = $2",
    )
    .bind(w.repository)
    .bind(g)
    .execute(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(unpinned(&w).await, Some(g));
    w.db.finish().await;
}
