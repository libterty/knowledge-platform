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
use kb_contract::{
    CodeRevision, EvidenceId, Location, NodeRef, NonEmpty, RepoRef, Resolution, Timestamp,
};
use kb_service::TenantScope;
use kb_service::db::query::Window;
use kb_service::db::relations::{
    Direction, NewRelation, SQL_INCOMING, SQL_OUTGOING, insert_relation, neighbors,
};
use std::num::NonZeroU32;

const NOW: &str = "2026-01-10T00:00:00Z";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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

fn node(kind: &str, id: &str) -> NodeRef {
    NodeRef {
        kind: ne(kind),
        id: ne(id),
    }
}

fn window() -> Window {
    Window {
        as_of: None,
        now: Timestamp::parse(NOW).unwrap(),
        max_ingest_seq: None,
    }
}

fn relation(evidence_id: &str, generation: u64) -> NewRelation {
    NewRelation {
        generation,
        from: node("symbol", "pkg::caller"),
        to: node("symbol", "pkg::callee"),
        relation_type: ne("calls"),
        location: Location {
            path: ne("src/lib.rs"),
            line_start: NonZeroU32::new(10).unwrap(),
            line_end: NonZeroU32::new(12).unwrap(),
            revision: CodeRevision::parse(SHA).unwrap(),
        },
        resolution: Resolution::Resolved,
        confidence: 0.9,
        method: None,
        evidence_id: EvidenceId::parse(evidence_id).unwrap(),
    }
}

struct World {
    db: TestDb,
    scope: TenantScope,
    evidence_id: String,
}

async fn put_evidence(
    db: &TestDb,
    repository: i64,
    binding: i64,
    tag: char,
    acl_checked_at: &str,
) -> String {
    let id: String = sqlx::query_scalar(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, locator, content_digest, retrieved_at, recorded_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy) \
         VALUES ('ev-' || repeat($1, 64), $2, $3, 'scm', 'scm.example.invalid', 'file', 'src/' || $1 || '.rs', $4, 'https://scm.example.invalid/x', \
         'sha256:' || repeat('b', 64), now(), '2026-01-02T00:00:00Z', '2026-01-01T00:00:00Z', 'internal', 'acl-1', $5::timestamptz, 1, 'standard') \
         RETURNING evidence_id",
    )
    .bind(tag.to_string())
    .bind(repository)
    .bind(binding)
    .bind(SHA)
    .bind(acl_checked_at)
    .fetch_one(&db.owner)
    .await
    .unwrap();
    db.first_acl_check(&id).await;
    id
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(repository, "scm", ("scm", "scm.example.invalid"), 300)
        .await;
    let evidence_id = put_evidence(&db, repository, binding, 'a', "2026-01-09T23:59:00Z").await;
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        evidence_id,
    }
}

async fn found(
    w: &World,
    scope: &TenantScope,
    direction: Direction,
    n: &NodeRef,
    generation: u64,
) -> Vec<(String, String)> {
    let mut conn = w.db.api.acquire().await.unwrap();
    neighbors(
        scope,
        &mut conn,
        &repo(),
        &window(),
        "review",
        generation,
        direction,
        n,
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| (r.from_id, r.to_id))
    .collect()
}

#[tokio::test]
async fn an_inserted_relation_is_found_from_both_ends() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    let pk = insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    assert!(pk.is_some());
    conn.commit().await.unwrap();

    let want = vec![("pkg::caller".to_owned(), "pkg::callee".to_owned())];
    assert_eq!(
        found(
            &w,
            &w.scope,
            Direction::From,
            &node("symbol", "pkg::caller"),
            1
        )
        .await,
        want
    );
    assert_eq!(
        found(
            &w,
            &w.scope,
            Direction::To,
            &node("symbol", "pkg::callee"),
            1
        )
        .await,
        want
    );
    // The ends are not interchangeable.
    assert!(
        found(
            &w,
            &w.scope,
            Direction::To,
            &node("symbol", "pkg::caller"),
            1
        )
        .await
        .is_empty()
    );
    assert!(
        found(
            &w,
            &w.scope,
            Direction::From,
            &node("file", "pkg::caller"),
            1
        )
        .await
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn another_generation_is_not_mixed_in() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    conn.commit().await.unwrap();
    assert!(
        found(
            &w,
            &w.scope,
            Direction::From,
            &node("symbol", "pkg::caller"),
            2
        )
        .await
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn another_tenant_can_neither_read_nor_write_relations() {
    let w = world().await;
    let other = TenantScope::for_tests("tenant-b");
    let mut conn = w.db.worker.begin().await.unwrap();
    assert_eq!(
        insert_relation(&other, &mut conn, &repo(), &relation(&w.evidence_id, 1))
            .await
            .unwrap(),
        None
    );
    insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    conn.commit().await.unwrap();
    assert!(
        found(
            &w,
            &other,
            Direction::From,
            &node("symbol", "pkg::caller"),
            1
        )
        .await
        .is_empty()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM relations")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(count, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_relation_cannot_cite_evidence_of_another_repository() {
    let w = world().await;
    let other_repo =
        w.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    let other_binding =
        w.db.binding(other_repo, "scm", ("scm", "scm.example.invalid"), 300)
            .await;
    let foreign = put_evidence(
        &w.db,
        other_repo,
        other_binding,
        'f',
        "2026-01-09T23:59:00Z",
    )
    .await;
    let mut conn = w.db.worker.begin().await.unwrap();
    assert_eq!(
        insert_relation(&w.scope, &mut conn, &repo(), &relation(&foreign, 1))
            .await
            .unwrap(),
        None
    );
    conn.commit().await.unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn a_relation_whose_evidence_has_a_stale_permission_is_hidden() {
    let w = world().await;
    let repository: i64 = sqlx::query_scalar("SELECT repository_id FROM repositories")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let binding: i64 = sqlx::query_scalar("SELECT binding_id FROM source_bindings")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    let stale = put_evidence(&w.db, repository, binding, 'd', "2026-01-09T23:00:00Z").await;
    let mut conn = w.db.worker.begin().await.unwrap();
    insert_relation(&w.scope, &mut conn, &repo(), &relation(&stale, 1))
        .await
        .unwrap();
    conn.commit().await.unwrap();
    assert!(
        found(
            &w,
            &w.scope,
            Direction::From,
            &node("symbol", "pkg::caller"),
            1
        )
        .await
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn both_directions_use_their_index() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    for i in 0..200 {
        let mut r = relation(&w.evidence_id, 1);
        r.from = node("symbol", &format!("pkg::from_{i}"));
        r.to = node("symbol", &format!("pkg::to_{i}"));
        insert_relation(&w.scope, &mut conn, &repo(), &r)
            .await
            .unwrap();
    }
    conn.commit().await.unwrap();
    sqlx::query("ANALYZE").execute(&w.db.owner).await.unwrap();

    let mut conn = w.db.api.acquire().await.unwrap();
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    for (sql, index) in [
        (SQL_OUTGOING, "relations_from_idx"),
        (SQL_INCOMING, "relations_to_idx"),
    ] {
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
            .bind("tenant-a")
            .bind("example-org")
            .bind("scm.example.invalid")
            .bind("repo-17")
            .bind(
                Timestamp::parse(NOW)
                    .map(|t| time::OffsetDateTime::from_unix_timestamp(t.unix()).unwrap())
                    .unwrap(),
            )
            .bind(
                time::OffsetDateTime::from_unix_timestamp(Timestamp::parse(NOW).unwrap().unix())
                    .unwrap(),
            )
            .bind(None::<i64>)
            .bind(1_i64)
            .bind("symbol")
            .bind("pkg::from_7")
            .bind("review")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains(index), "{index} not used:\n{plan}");
    }
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn writing_the_same_relation_twice_keeps_one_row_and_returns_its_key() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    let first = insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    let second = insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    assert!(first.is_some());
    assert_eq!(first, second);
    // Another line range, generation or evidence is another relation.
    let mut moved = relation(&w.evidence_id, 1);
    moved.location.line_start = NonZeroU32::new(20).unwrap();
    moved.location.line_end = NonZeroU32::new(22).unwrap();
    let third = insert_relation(&w.scope, &mut conn, &repo(), &moved)
        .await
        .unwrap();
    assert!(third.is_some() && third != first);
    let next_generation =
        insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 2))
            .await
            .unwrap();
    assert!(next_generation.is_some() && next_generation != first);
    conn.commit().await.unwrap();

    let from = node("symbol", "pkg::caller");
    assert_eq!(
        found(&w, &w.scope, Direction::From, &from, 1).await.len(),
        2
    );
    assert_eq!(
        found(&w, &w.scope, Direction::From, &from, 2).await.len(),
        1
    );
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_relation_from_another_tenant_is_not_a_duplicate_to_return() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    let other = TenantScope::for_tests("tenant-b");
    // The existing row is another tenant's: the answer is the same as for evidence that is not theirs.
    assert_eq!(
        insert_relation(&other, &mut conn, &repo(), &relation(&w.evidence_id, 1))
            .await
            .unwrap(),
        None
    );
    conn.commit().await.unwrap();
    w.db.finish().await;
}

#[tokio::test]
async fn an_edge_of_a_binding_that_does_not_list_the_purpose_is_not_a_neighbor() {
    let w = world().await;
    let mut conn = w.db.worker.begin().await.unwrap();
    insert_relation(&w.scope, &mut conn, &repo(), &relation(&w.evidence_id, 1))
        .await
        .unwrap();
    conn.commit().await.unwrap();
    let from = node("symbol", "pkg::caller");
    let mut api = w.db.api.acquire().await.unwrap();
    let mut count = Vec::new();
    for purpose in ["review", "onboarding"] {
        let rows = neighbors(
            &w.scope,
            &mut api,
            &repo(),
            &window(),
            purpose,
            1,
            Direction::From,
            &from,
        )
        .await
        .unwrap();
        count.push(rows.len());
    }
    assert_eq!(count, [1, 0]);
    drop(api);
    w.db.finish().await;
}

#[tokio::test]
async fn a_relation_with_an_end_longer_than_an_index_entry_is_found_by_that_end() {
    let w = world().await;
    let long: String = sqlx::query_scalar(
        "SELECT string_agg(encode(sha256(g::text::bytea), 'hex'), '') FROM generate_series(1, 1600) g",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relations (repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id) \
         SELECT repository_id, 1, 'symbol', 'pkg::caller', 'symbol', $1, 'calls', 'resolved', 1, evidence_id \
         FROM evidence",
    )
    .bind(&long)
    .execute(&w.db.worker)
    .await
    .unwrap();
    let mut conn = w.db.api.acquire().await.unwrap();
    let to = NodeRef {
        kind: ne("symbol"),
        id: NonEmpty::parse(&long).unwrap(),
    };
    let rows = neighbors(
        &w.scope,
        &mut conn,
        &repo(),
        &window(),
        "review",
        1,
        Direction::To,
        &to,
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].path, None,
        "an edge without a location reads back as one"
    );
    drop(conn);
    w.db.finish().await;
}
