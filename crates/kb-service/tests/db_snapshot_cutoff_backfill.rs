#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]
//! Migration 0010 on data that already exists: each row gets a number, and each existing snapshot
//! a cutoff number, so that "the rows up to the number" is exactly "the rows recorded by the time"
//! it was before. The data is synthetic.

mod common;
use common::TestDb;
use kb_service::TenantScope;
use kb_service::db::snapshots::create_building;

const BEFORE_CUTOFF_SEQ: i64 = 10;
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Seconds from the base time of the rows and snapshots below.
const EVIDENCE_AT: [i64; 4] = [0, 100, 100, 300];
/// (evidence index, claim set number, seconds)
const SETS: [(usize, i32, i64); 3] = [(0, 1, 50), (1, 1, 100), (0, 2, 400)];
/// `cutoff_at` of the existing snapshots: before everything, after the first, at the second that
/// holds three rows, later with nothing new, and after everything.
const CUTOFFS: [i64; 5] = [-10, 50, 100, 200, 1000];

#[tokio::test]
async fn existing_rows_and_snapshots_keep_the_rows_each_generation_held() {
    let db = TestDb::migrated_before(BEFORE_CUTOFF_SEQ).await;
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
    let base: time::OffsetDateTime =
        sqlx::query_scalar("SELECT date_trunc('second', now()) - interval '1 day'")
            .fetch_one(&db.owner)
            .await
            .unwrap();
    let at = |seconds: i64| base + time::Duration::seconds(seconds);
    let mut evidence = Vec::new();
    for (i, seconds) in EVIDENCE_AT.into_iter().enumerate() {
        let id = db.put_evidence(binding, &format!("e{i}"), "x").await;
        sqlx::query("UPDATE evidence SET recorded_at = $2 WHERE evidence_id = $1")
            .bind(&id)
            .bind(at(seconds))
            .execute(&db.owner)
            .await
            .unwrap();
        evidence.push(id);
    }
    for (index, number, seconds) in SETS {
        sqlx::query(
            "INSERT INTO claim_sets (evidence_id, repository_id, claim_set, recorded_at) VALUES ($1, $2, $3, $4)",
        )
        .bind(&evidence[index])
        .bind(repository)
        .bind(number)
        .bind(at(seconds))
        .execute(&db.owner)
        .await
        .unwrap();
    }
    for seconds in CUTOFFS {
        sqlx::query(
            "INSERT INTO snapshots (repository_id, git_sha, cutoff_at) VALUES ($1, $2, $3)",
        )
        .bind(repository)
        .bind(SHA)
        .bind(at(seconds))
        .execute(&db.owner)
        .await
        .unwrap();
    }

    kb_service::db::migrate(&db.owner).await.unwrap();

    // For every existing generation: the rows up to its number are the rows up to its time.
    let mut held = Vec::new();
    for generation in 1..=5_i64 {
        let by_number: Vec<(String, i64)> = sqlx::query_as(
            "SELECT e.native_id, e.ingest_seq FROM evidence e, snapshots s \
             WHERE s.generation = $1 AND e.ingest_seq <= s.cutoff_seq ORDER BY e.native_id",
        )
        .bind(generation)
        .fetch_all(&db.owner)
        .await
        .unwrap();
        let by_time: Vec<String> = sqlx::query_scalar(
            "SELECT e.native_id FROM evidence e, snapshots s \
             WHERE s.generation = $1 AND e.recorded_at <= s.cutoff_at ORDER BY e.native_id",
        )
        .bind(generation)
        .fetch_all(&db.owner)
        .await
        .unwrap();
        let numbered: Vec<&str> = by_number.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(numbered, by_time, "evidence of generation {generation}");

        let sets_by_number: Vec<(String, i32)> = sqlx::query_as(
            "SELECT e.native_id, c.claim_set FROM claim_sets c JOIN evidence e ON e.evidence_id = c.evidence_id, snapshots s \
             WHERE s.generation = $1 AND c.ingest_seq <= s.cutoff_seq ORDER BY 1, 2",
        )
        .bind(generation)
        .fetch_all(&db.owner)
        .await
        .unwrap();
        let sets_by_time: Vec<(String, i32)> = sqlx::query_as(
            "SELECT e.native_id, c.claim_set FROM claim_sets c JOIN evidence e ON e.evidence_id = c.evidence_id, snapshots s \
             WHERE s.generation = $1 AND c.recorded_at <= s.cutoff_at ORDER BY 1, 2",
        )
        .bind(generation)
        .fetch_all(&db.owner)
        .await
        .unwrap();
        assert_eq!(
            sets_by_number, sets_by_time,
            "claim sets of generation {generation}"
        );
        held.push((by_number.len(), sets_by_number.len()));
    }
    // The cases are not all the same: nothing, one row, the three rows of one second, no more, all.
    assert_eq!(held, [(0, 0), (1, 1), (3, 2), (3, 2), (4, 3)]);

    // Rows of one second share a number; a later second has a higher one.
    let numbers: Vec<i64> =
        sqlx::query_scalar("SELECT ingest_seq FROM evidence ORDER BY native_id")
            .fetch_all(&db.owner)
            .await
            .unwrap();
    assert_eq!(numbers[1], numbers[2]);
    assert!(numbers[0] < numbers[1] && numbers[2] < numbers[3]);

    // The generations that were made before the cursors were recorded list none.
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM snapshot_sources")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    assert_eq!(recorded, 0);

    // Whatever is written from now on is after every existing row and generation.
    let highest: i64 = sqlx::query_scalar(
        "SELECT greatest((SELECT max(ingest_seq) FROM evidence), (SELECT max(ingest_seq) FROM claim_sets), \
         (SELECT max(cutoff_seq) FROM snapshots))",
    )
    .fetch_one(&db.owner)
    .await
    .unwrap();
    let late = db.put_evidence(binding, "late", "x").await;
    let late_seq: i64 =
        sqlx::query_scalar("SELECT ingest_seq FROM evidence WHERE evidence_id = $1")
            .bind(&late)
            .fetch_one(&db.owner)
            .await
            .unwrap();
    assert!(late_seq > highest);
    let mut tx = db.api.begin().await.unwrap();
    let generation = create_building(
        &TenantScope::for_tests("tenant-a"),
        &mut tx,
        repository,
        SHA,
        true,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    let cutoff: i64 = sqlx::query_scalar("SELECT cutoff_seq FROM snapshots WHERE generation = $1")
        .bind(generation)
        .fetch_one(&db.owner)
        .await
        .unwrap();
    assert!(cutoff > late_seq);
    db.finish().await;
}

#[tokio::test]
async fn a_database_with_nothing_in_it_starts_at_one() {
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
    let id = db.put_evidence(binding, "first", "x").await;
    let seq: i64 = sqlx::query_scalar("SELECT ingest_seq FROM evidence WHERE evidence_id = $1")
        .bind(&id)
        .fetch_one(&db.owner)
        .await
        .unwrap();
    assert_eq!(seq, 1);
    db.finish().await;
}
