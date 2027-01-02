#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! What a generation is made of, exactly (issue #6): the cursor of every binding and the evidence
//! that came before it, both taken while no writer of the repository is in flight. The data is
//! synthetic.

mod common;
use common::{TestDb, sqlstate};
use kb_contract::IngestItem;
use kb_service::TenantScope;
use kb_service::db::evidence::write_batch;
use kb_service::db::snapshots::{SourceRow, create_building, materialize, sources};
use kb_service::db::sync::Checkpoint;
use serde_json::json;
use std::time::Duration;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DENIED: &str = "42501";

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    east: i64,
    west: i64,
    other_east: i64,
}

async fn world() -> World {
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
    let west = db
        .binding(
            repository,
            "tracker-west",
            ("tracker", "tracker-west.example.invalid"),
            3600,
        )
        .await;
    let other = db
        .repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
        .await;
    let other_east = db
        .binding(
            other,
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
        west,
        other_east,
    }
}

/// An item of `tracker-<side>` that claims `native_id` refers to `later-<native_id>`.
fn item(side: &str, native_id: &str) -> IngestItem {
    serde_json::from_value(json!({
        "binding": format!("tracker-{side}"),
        "source": {"provider": "tracker", "instance": format!("tracker-{side}.example.invalid")},
        "object": {"type": "issue", "native_id": native_id, "revision": "3"},
        "locator": format!("https://tracker-{side}.example.invalid/issues/{native_id}"),
        "content_digest": format!("sha256:{}", "a".repeat(64)),
        "retrieved_at": "2026-01-04T08:00:00Z",
        "event_time": "2026-01-03T00:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": "internal",
        "acl_version": "acl-7",
        "acl_checked_at": "2026-01-04T08:00:00Z",
        "retention": {"policy": "default"},
        "content": "text",
        "relations": [{
            "from": {"kind": "issue", "id": native_id},
            "to": {"kind": "issue", "id": format!("later-{native_id}")},
            "type": "refers_to", "resolution": "resolved", "confidence": 1.0
        }]
    }))
    .unwrap()
}

/// One committed batch of one item that also advances the cursor: `after` to `after + 1`.
async fn advance(w: &World, binding: i64, side: &str, native_id: &str, after: u64, to: &str) {
    let checkpoint = Checkpoint {
        after,
        advance_to: Some(to.to_owned()),
    };
    write_batch(
        &w.scope,
        &w.db.api,
        binding,
        &[item(side, native_id)],
        Some(&checkpoint),
    )
    .await
    .unwrap();
}

/// One committed batch without a checkpoint.
async fn ingest(w: &World, binding: i64, side: &str, native_id: &str) {
    write_batch(&w.scope, &w.db.api, binding, &[item(side, native_id)], None)
        .await
        .unwrap();
}

/// A new building generation, as the rebuild endpoint makes it (`kb_api`).
async fn create(w: &World) -> i64 {
    let mut tx = w.db.api.begin().await.unwrap();
    let generation = create_building(&w.scope, &mut tx, w.repository, SHA, true, None)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    generation
}

/// What the worker does first: the relations of the generation, as `(from_id, to_id)`.
async fn built(w: &World, generation: i64) -> Vec<String> {
    let mut tx = w.db.worker.begin().await.unwrap();
    materialize(&w.scope, &mut tx, w.repository, generation)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query_scalar(
        "SELECT from_id FROM relations WHERE repository_id = $1 AND generation = $2 ORDER BY from_id",
    )
    .bind(w.repository)
    .bind(generation)
    .fetch_all(&w.db.owner)
    .await
    .unwrap()
}

/// The `recorded_at` of the evidence `native_id` and of its claim sets, as text.
async fn recorded(w: &World, id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT recorded_at::text FROM evidence WHERE native_id = $1 \
         UNION ALL SELECT cs.recorded_at::text FROM claim_sets cs JOIN evidence e ON e.evidence_id = cs.evidence_id \
         WHERE e.native_id = $1",
    )
    .bind(id)
    .fetch_all(&w.db.owner)
    .await
    .unwrap()
}

async fn listed(w: &World, generation: i64) -> Vec<(String, u64, String)> {
    let mut conn = w.db.api.acquire().await.unwrap();
    sources(&w.scope, &mut conn, w.repository, generation)
        .await
        .unwrap()
        .into_iter()
        .map(
            |SourceRow {
                 binding_key,
                 seq,
                 position,
             }| (binding_key, seq, position),
        )
        .collect()
}

fn listing(rows: &[(&str, u64, &str)]) -> Vec<(String, u64, String)> {
    rows.iter()
        .map(|(b, s, p)| ((*b).to_owned(), *s, (*p).to_owned()))
        .collect()
}

#[tokio::test]
async fn a_generation_records_the_cursor_of_every_binding_that_has_one_at_its_creation() {
    let w = world().await;
    advance(&w, w.east, "east", "e1", 0, "east-page-1").await;
    advance(&w, w.east, "east", "e2", 1, "east-page-2").await;
    // Another tenant's binding with a cursor never shows up here.
    let checkpoint = Checkpoint {
        after: 0,
        advance_to: Some("foreign-page-1".to_owned()),
    };
    write_batch(
        &TenantScope::for_tests("tenant-b"),
        &w.db.api,
        w.other_east,
        &[item("east", "foreign")],
        Some(&checkpoint),
    )
    .await
    .unwrap();
    let first = create(&w).await;
    // west has no cursor: it is not listed (no row is seq 0, as in `sync_cursors`).
    assert_eq!(
        listed(&w, first).await,
        listing(&[("tracker-east", 2, "east-page-2")])
    );

    // Progress after the creation is not in it, and the record never changes.
    advance(&w, w.east, "east", "e3", 2, "east-page-3").await;
    advance(&w, w.west, "west", "w1", 0, "west-page-1").await;
    assert_eq!(
        listed(&w, first).await,
        listing(&[("tracker-east", 2, "east-page-2")])
    );

    let second = create(&w).await;
    assert_eq!(
        listed(&w, second).await,
        listing(&[
            ("tracker-east", 3, "east-page-3"),
            ("tracker-west", 1, "west-page-1")
        ])
    );
    assert_eq!(
        listed(&w, first).await,
        listing(&[("tracker-east", 2, "east-page-2")])
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_generation_of_a_repository_without_cursors_lists_no_source() {
    let w = world().await;
    ingest(&w, w.east, "east", "e1").await;
    let generation = create(&w).await;
    assert!(listed(&w, generation).await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn the_cursor_of_a_generation_is_the_last_advance_whose_items_it_holds() {
    let w = world().await;
    advance(&w, w.east, "east", "e1", 0, "east-page-1").await;
    let first = create(&w).await;
    advance(&w, w.east, "east", "e2", 1, "east-page-2").await;
    let second = create(&w).await;
    assert_eq!(built(&w, first).await, ["e1"]);
    assert_eq!(built(&w, second).await, ["e1", "e2"]);
    assert_eq!(
        listed(&w, first).await,
        listing(&[("tracker-east", 1, "east-page-1")])
    );
    assert_eq!(
        listed(&w, second).await,
        listing(&[("tracker-east", 2, "east-page-2")])
    );
    w.db.finish().await;
}

/// The limit this replaces: both batches are recorded in the second the rebuild was requested in,
/// and the time can not tell them apart. Each attempt needs the three writes in one second; a
/// second that ends in between is a new attempt with new names.
#[tokio::test]
async fn a_batch_committed_after_the_creation_is_left_out_even_in_the_same_second() {
    let w = world().await;
    let mut same_second = false;
    for attempt in 0..20 {
        let (before, after) = (format!("before-{attempt}"), format!("after-{attempt}"));
        ingest(&w, w.east, "east", &before).await;
        let generation = create(&w).await;
        ingest(&w, w.east, "east", &after).await;
        let cutoff: String = sqlx::query_scalar(
            "SELECT cutoff_at::text FROM snapshots WHERE repository_id = $1 AND generation = $2",
        )
        .bind(w.repository)
        .bind(generation)
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        let mut stamps = recorded(&w, &before).await;
        stamps.extend(recorded(&w, &after).await);
        if stamps.iter().any(|stamp| *stamp != cutoff) {
            continue;
        }
        same_second = true;
        let relations = built(&w, generation).await;
        assert!(
            relations.contains(&before),
            "committed before: {relations:?}"
        );
        assert!(
            !relations.contains(&after),
            "committed after: {relations:?}"
        );
        break;
    }
    assert!(same_second, "the clock crossed a second in every attempt");
    w.db.finish().await;
}

#[tokio::test]
async fn a_batch_in_flight_when_a_rebuild_asks_is_waited_for_and_is_in_the_generation() {
    let w = world().await;
    ingest(&w, w.east, "east", "settled").await;
    // A writer that holds the repository's shared lock, as every batch does from its start, and
    // writes its claim set before it commits.
    let mut writer = w.db.owner.begin().await.unwrap();
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('kb.revocation:' || $1::text, 0))",
    )
    .bind(w.repository)
    .execute(&mut *writer)
    .await
    .unwrap();
    let evidence: String =
        sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE native_id = 'settled'")
            .fetch_one(&mut *writer)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO claim_sets (evidence_id, repository_id, claim_set) VALUES ($1, $2, 2)",
    )
    .bind(&evidence)
    .bind(w.repository)
    .execute(&mut *writer)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO relation_candidates (repository_id, from_kind, from_id, to_kind, to_id, rel_type, \
             resolution, confidence, evidence_id, claim_set) \
         VALUES ($1, 'issue', 'settled', 'issue', 'in-flight', 'refers_to', 'resolved', 1, $2, 2)",
    )
    .bind(w.repository)
    .bind(&evidence)
    .execute(&mut *writer)
    .await
    .unwrap();

    let api = w.db.api.clone();
    let scope = TenantScope::for_tests("tenant-a");
    let repository = w.repository;
    let rebuild = tokio::spawn(async move {
        let mut tx = api.begin().await.unwrap();
        let generation = create_building(&scope, &mut tx, repository, SHA, true, None)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        generation
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !rebuild.is_finished(),
        "the rebuild did not wait for the writer"
    );
    writer.commit().await.unwrap();
    let generation = rebuild.await.unwrap();

    let mut tx = w.db.worker.begin().await.unwrap();
    materialize(&w.scope, &mut tx, w.repository, generation)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let to: Vec<String> = sqlx::query_scalar(
        "SELECT to_id FROM relations WHERE repository_id = $1 AND generation = $2 ORDER BY to_id",
    )
    .bind(w.repository)
    .bind(generation)
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    // Set 2 is the newest set at the cutoff, so only its claim answers.
    assert_eq!(to, ["in-flight"]);
    w.db.finish().await;
}

#[tokio::test]
async fn nobody_but_the_database_chooses_where_a_generation_ends_and_it_never_moves() {
    let w = world().await;
    let generation = create(&w).await;
    let choose = sqlx::query(
        "INSERT INTO snapshots (repository_id, git_sha, cutoff_seq) VALUES ($1, $2, 1)",
    )
    .bind(w.repository)
    .bind(SHA)
    .execute(&w.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&choose).as_deref(), Some(DENIED));
    for (pool, who) in [
        (&w.db.api, "kb_api"),
        (&w.db.worker, "kb_worker"),
        (&w.db.owner, "kb_owner"),
    ] {
        let moved =
            sqlx::query("UPDATE snapshots SET cutoff_seq = cutoff_seq - 1 WHERE generation = $1")
                .bind(generation)
                .execute(pool)
                .await
                .unwrap_err();
        assert_eq!(sqlstate(&moved).as_deref(), Some(DENIED), "{who}");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn the_sources_of_a_generation_are_appended_once_and_never_changed_by_any_role() {
    let w = world().await;
    advance(&w, w.east, "east", "e1", 0, "east-page-1").await;
    let generation = create(&w).await;
    // Only the service that asks for the rebuild writes them: a worker or a reader client of the
    // database does not.
    let worker = sqlx::query(
        "INSERT INTO snapshot_sources (repository_id, generation, binding_id, seq, position) VALUES ($1, $2, $3, 1, 'x')",
    )
    .bind(w.repository)
    .bind(generation)
    .bind(w.west)
    .execute(&w.db.worker)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&worker).as_deref(), Some(DENIED));
    for (pool, who) in [(&w.db.api, "kb_api"), (&w.db.owner, "kb_owner")] {
        for sql in [
            "UPDATE snapshot_sources SET seq = 9",
            "DELETE FROM snapshot_sources",
            "TRUNCATE snapshot_sources",
        ] {
            let error = sqlx::query(sql).execute(pool).await.unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{who}: {sql}");
        }
    }
    // A binding has one row per generation, and a row is a real cursor value (1 or more, with a position).
    for (binding, seq, position) in [(w.east, 1_i64, "again"), (w.west, 0, "x"), (w.west, 1, "")] {
        let error = sqlx::query(
            "INSERT INTO snapshot_sources (repository_id, generation, binding_id, seq, position) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(w.repository)
        .bind(generation)
        .bind(binding)
        .bind(seq)
        .bind(position)
        .execute(&w.db.owner)
        .await
        .unwrap_err();
        assert!(sqlstate(&error).is_some(), "{binding} {seq} {position:?}");
    }
    assert_eq!(
        listed(&w, generation).await,
        listing(&[("tracker-east", 1, "east-page-1")])
    );
    w.db.finish().await;
}

fn percentile(sorted: &[Duration], per_cent: usize) -> Duration {
    sorted[(sorted.len() * per_cent / 100).min(sorted.len() - 1)]
}

fn summary(label: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    println!(
        "{label}: n={} p50={:?} p95={:?} max={:?}",
        times.len(),
        percentile(&times, 50),
        percentile(&times, 95),
        times.last().unwrap()
    );
}

/// What the exclusive lock of a rebuild costs: how long `create_building` takes while writers send
/// batches of 50 items without pause, and how much longer a batch takes while rebuilds happen.
/// Run it on its own:
/// `cargo test -p kb-service --features db-tests --test db_snapshot_sources -- --ignored --nocapture`.
/// It prints timings and asserts only a generous bound, so it measures and does not flake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: prints timings"]
async fn the_wait_of_a_rebuild_for_the_batches_in_flight() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;

    let w = world().await;
    let pool = w.db.api_pool(16);
    let rebuild = |pool: sqlx::PgPool| {
        let scope = TenantScope::for_tests("tenant-a");
        let repository = w.repository;
        async move {
            let started = Instant::now();
            let mut tx = pool.begin().await.unwrap();
            create_building(&scope, &mut tx, repository, SHA, true, None)
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            started.elapsed()
        }
    };

    let mut idle = Vec::new();
    for _ in 0..20 {
        idle.push(rebuild(pool.clone()).await);
    }
    summary("rebuild, no writer", idle);

    let stop = Arc::new(AtomicBool::new(false));
    let names = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let mut writers = Vec::new();
    for _ in 0..4 {
        let (pool, stop, names) = (pool.clone(), stop.clone(), names.clone());
        let (scope, binding) = (TenantScope::for_tests("tenant-a"), w.east);
        writers.push(tokio::spawn(async move {
            let mut batches = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let first = names.fetch_add(50, Ordering::Relaxed);
                let items: Vec<IngestItem> = (first..first + 50)
                    .map(|n| item("east", &format!("load-{n}")))
                    .collect();
                let at = Instant::now();
                write_batch(&scope, &pool, binding, &items, None)
                    .await
                    .unwrap();
                batches.push((at.duration_since(started), at.elapsed()));
            }
            batches
        }));
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let rebuilding_from = started.elapsed();
    let mut loaded = Vec::new();
    for _ in 0..20 {
        loaded.push(rebuild(pool.clone()).await);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let rebuilding_to = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    let (mut quiet, mut busy) = (Vec::new(), Vec::new());
    for writer in writers {
        for (at, took) in writer.await.unwrap() {
            if at < rebuilding_from {
                quiet.push(took);
            } else if at < rebuilding_to {
                busy.push(took);
            }
        }
    }
    summary("rebuild, 4 writers of 50-item batches", loaded.clone());
    summary("batch, before the first rebuild", quiet);
    summary("batch, while rebuilds happen", busy);
    assert!(loaded.iter().all(|took| *took < Duration::from_secs(30)));
    pool.close().await;
    w.db.finish().await;
}

#[tokio::test]
async fn a_generation_is_refused_in_a_transaction_that_is_not_read_committed() {
    let w = world().await;
    let mut tx = w.db.api.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let refused = create_building(&w.scope, &mut tx, w.repository, SHA, true, None).await;
    assert!(refused.is_err());
    drop(tx);
    let written: i64 = sqlx::query_scalar("SELECT count(*) FROM snapshots")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(written, 0);
    w.db.finish().await;
}
