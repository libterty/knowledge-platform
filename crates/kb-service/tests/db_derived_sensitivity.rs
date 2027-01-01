#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Derived evidence takes the strictest sensitivity of its basis, now and later (issue #123). The
//! database keeps it in `acl_state`: a new basis edge and every later tightening of a basis are
//! pushed down the lineage, so the readers and the sharing rule need no lineage walk of their own.

mod common;
use common::TestDb;
use kb_contract::{IngestItem, NonEmpty, Recipient, RepoRef, Timestamp};
use kb_service::TenantScope;
use kb_service::db::evidence::{EvidenceRow, WriteOutcome, write_evidence};
use kb_service::db::query::{Filter, Window, find};
use kb_service::share::excerpt_eligible;
use serde_json::json;

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct World {
    db: TestDb,
    scope: TenantScope,
    binding: i64,
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    // A long permission age: the tests read with the database clock, long after the checks.
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            i32::MAX,
        )
        .await;
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        binding,
    }
}

fn item(native_id: &str, sensitivity: &str, basis: &[&str]) -> IngestItem {
    let mut value = json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": native_id, "revision": "1"},
        "locator": format!("https://tracker.example.invalid/issues/{native_id}?rev=1"),
        "content_digest": DIGEST,
        "retrieved_at": "2026-01-04T08:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": sensitivity,
        "acl_version": "acl-1",
        "acl_checked_at": "2026-01-04T08:00:00Z",
        "retention": {"policy": "standard"},
        "content": "summary text"
    });
    if !basis.is_empty() {
        value["derivation"] = json!({
            "basis": basis,
            "generator": {"name": "summarizer", "version": "1"},
            "generation": 1
        });
    }
    serde_json::from_value(value).unwrap()
}

/// Writes one item and returns its evidence ID and whether it was new.
async fn send(
    w: &World,
    native_id: &str,
    sensitivity: &str,
    basis: &[&str],
) -> (String, WriteOutcome) {
    let result = write_evidence(
        &w.scope,
        &w.db.api,
        w.binding,
        &item(native_id, sensitivity, basis),
    )
    .await
    .unwrap();
    (result.evidence_id, result.outcome)
}

async fn put(w: &World, native_id: &str, sensitivity: &str, basis: &[&str]) -> String {
    let (id, outcome) = send(w, native_id, sensitivity, basis).await;
    assert_eq!(outcome, WriteOutcome::Created);
    id
}

/// A later permission check of an existing item: same content, a new sensitivity.
async fn recheck(w: &World, native_id: &str, sensitivity: &str, basis: &[&str]) {
    let (_, outcome) = send(w, native_id, sensitivity, basis).await;
    assert_eq!(outcome, WriteOutcome::Unchanged);
}

fn repo() -> RepoRef {
    RepoRef {
        org: NonEmpty::parse("example-org").unwrap(),
        provider_instance: NonEmpty::parse("scm.example.invalid").unwrap(),
        repository: NonEmpty::parse("repo-17").unwrap(),
    }
}

/// What a reader finds now, as rows.
async fn read(w: &World) -> Vec<EvidenceRow> {
    let now: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM date_trunc('second', now())))::bigint")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    let window = Window {
        as_of: None,
        now: Timestamp::from_unix(now),
    };
    let repo = repo();
    let mut conn = w.db.api.acquire().await.unwrap();
    find(
        &w.scope,
        &mut conn,
        &Filter {
            repo: &repo,
            window: &window,
            objects: None,
            text: None,
            purpose: "review",
            limit: 50,
            code_revision: None,
        },
    )
    .await
    .unwrap()
    .items
}

async fn row_of(w: &World, id: &str) -> EvidenceRow {
    read(w)
        .await
        .into_iter()
        .find(|row| row.evidence_id == id)
        .unwrap()
}

async fn sensitivity_of(w: &World, id: &str) -> String {
    row_of(w, id).await.sensitivity
}

fn person() -> Vec<Recipient> {
    vec![serde_json::from_value(json!({"type": "person"})).unwrap()]
}

#[tokio::test]
async fn a_restricted_basis_makes_an_internal_derivative_restricted_and_withholds_its_excerpt() {
    let w = world().await;
    let basis = put(&w, "basis", "restricted", &[]).await;
    let derived = put(&w, "summary", "internal", &[&basis]).await;
    let row = row_of(&w, &derived).await;
    assert_eq!(row.sensitivity, "restricted");
    assert!(!excerpt_eligible(&row, &person()));

    // Control: an internal item with no basis still gets its excerpt.
    let plain = put(&w, "plain", "internal", &[]).await;
    assert!(excerpt_eligible(&row_of(&w, &plain).await, &person()));
    w.db.finish().await;
}

#[tokio::test]
async fn the_strictest_of_several_bases_wins_and_unknown_ranks_with_restricted() {
    let w = world().await;
    let a = put(&w, "a", "confidential", &[]).await;
    let b = put(&w, "b", "unknown", &[]).await;
    let c = put(&w, "c", "public", &[]).await;
    let mixed = put(&w, "mixed", "internal", &[&a, &c]).await;
    let with_unknown = put(&w, "with-unknown", "public", &[&b, &c]).await;
    assert_eq!(sensitivity_of(&w, &mixed).await, "confidential");
    assert_eq!(sensitivity_of(&w, &with_unknown).await, "unknown");
    assert!(!excerpt_eligible(
        &row_of(&w, &with_unknown).await,
        &person()
    ));
    // Restricted beats unknown when both meet, as in every fold of acl_state.
    let own = put(&w, "own", "restricted", &[&b]).await;
    assert_eq!(sensitivity_of(&w, &own).await, "restricted");
    w.db.finish().await;
}

#[tokio::test]
async fn a_looser_basis_does_not_loosen_the_derivative() {
    let w = world().await;
    let basis = put(&w, "basis", "public", &[]).await;
    let derived = put(&w, "summary", "confidential", &[&basis]).await;
    assert_eq!(sensitivity_of(&w, &derived).await, "confidential");
    recheck(&w, "summary", "public", &[&basis]).await;
    assert_eq!(sensitivity_of(&w, &derived).await, "confidential");
    assert_eq!(sensitivity_of(&w, &basis).await, "public");
    w.db.finish().await;
}

#[tokio::test]
async fn tightening_a_basis_later_tightens_its_derivative() {
    let w = world().await;
    let basis = put(&w, "basis", "internal", &[]).await;
    let derived = put(&w, "summary", "internal", &[&basis]).await;
    assert_eq!(sensitivity_of(&w, &derived).await, "internal");

    recheck(&w, "basis", "restricted", &[]).await;
    let row = row_of(&w, &derived).await;
    assert_eq!(row.sensitivity, "restricted");
    assert!(!excerpt_eligible(&row, &person()));

    // Loosening the basis again changes nothing.
    recheck(&w, "basis", "public", &[]).await;
    assert_eq!(sensitivity_of(&w, &basis).await, "restricted");
    assert_eq!(sensitivity_of(&w, &derived).await, "restricted");
    w.db.finish().await;
}

#[tokio::test]
async fn sensitivity_follows_the_lineage_through_two_levels_and_a_diamond() {
    let w = world().await;
    let root = put(&w, "root", "internal", &[]).await;
    let middle = put(&w, "middle", "internal", &[&root]).await;
    let leaf = put(&w, "leaf", "internal", &[&middle]).await;
    let other = put(&w, "other", "internal", &[]).await;
    let diamond = put(&w, "diamond", "internal", &[&middle, &other]).await;
    let unrelated = put(&w, "unrelated", "internal", &[&other]).await;

    // Written with the root already strict: two levels down inherit at write time.
    let strict_root = put(&w, "strict-root", "confidential", &[]).await;
    let strict_middle = put(&w, "strict-middle", "internal", &[&strict_root]).await;
    let strict_leaf = put(&w, "strict-leaf", "public", &[&strict_middle]).await;
    assert_eq!(sensitivity_of(&w, &strict_middle).await, "confidential");
    assert_eq!(sensitivity_of(&w, &strict_leaf).await, "confidential");

    // Tightened after the fact: every descendant, and nothing else.
    recheck(&w, "root", "restricted", &[]).await;
    for id in [&root, &middle, &leaf, &diamond] {
        assert_eq!(sensitivity_of(&w, id).await, "restricted");
    }
    assert_eq!(sensitivity_of(&w, &other).await, "internal");
    assert_eq!(sensitivity_of(&w, &unrelated).await, "internal");

    // A basis is never tightened by what is built from it.
    recheck(&w, "strict-leaf", "restricted", &[&strict_middle]).await;
    assert_eq!(sensitivity_of(&w, &strict_leaf).await, "restricted");
    assert_eq!(sensitivity_of(&w, &strict_middle).await, "confidential");
    assert_eq!(sensitivity_of(&w, &strict_root).await, "confidential");
    w.db.finish().await;
}

#[tokio::test]
async fn an_edge_added_by_the_owner_outside_ingest_also_tightens_the_derivative() {
    let w = world().await;
    let basis = put(&w, "basis", "restricted", &[]).await;
    let derived = put(&w, "summary", "internal", &[]).await;
    w.db.derive(&derived, &basis).await;
    assert_eq!(sensitivity_of(&w, &derived).await, "restricted");
    w.db.finish().await;
}

#[tokio::test]
async fn the_migration_tightens_derivatives_written_before_it() {
    let db = TestDb::migrated_before(8).await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            i32::MAX,
        )
        .await;
    let basis = db.put_evidence(binding, "basis", "basis").await;
    let middle = db.put_evidence(binding, "middle", "middle").await;
    let leaf = db.put_evidence(binding, "leaf", "leaf").await;
    db.derive(&middle, &basis).await;
    db.derive(&leaf, &middle).await;
    sqlx::query("UPDATE acl_state SET sensitivity = 'restricted' WHERE evidence_id = $1")
        .bind(&basis)
        .execute(&db.owner)
        .await
        .unwrap();
    kb_service::db::migrate(&db.owner).await.unwrap();
    let levels: Vec<(String,)> =
        sqlx::query_as("SELECT sensitivity FROM acl_state WHERE evidence_id = ANY($1)")
            .bind(vec![middle, leaf])
            .fetch_all(&db.owner)
            .await
            .unwrap();
    assert_eq!(levels.len(), 2);
    assert!(levels.iter().all(|(level,)| level == "restricted"));
    db.finish().await;
}
