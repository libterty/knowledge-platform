#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The cost of pushing a tightened sensitivity down the evidence lineage (issue #133, migration
//! 0008). Not a correctness test and not run by CI: every test here is `#[ignore]`d and prints
//! timings. Run it by hand against a local database:
//!
//! ```text
//! set -a; source .env.example; set +a
//! cargo test -p kb-service --features db-tests --locked --test db_lineage_push_perf -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The numbers in design-docs/operations.md are the median of five such runs.
//!
//! The lineage is synthetic: every node is a hand-written evidence row of one binding, and the
//! edges are written straight into `evidence_basis`, as ingest does.

mod common;
use common::TestDb;
use sqlx::PgConnection;
use std::time::Instant;

/// The evidence ID of node `n`, in SQL: a valid `ev-<64 hex>` that depends only on `n`.
const NODE_ID: &str = "'ev-' || encode(sha256(convert_to('perf/' || {n}, 'UTF8')), 'hex')";

fn node_id(n: &str) -> String {
    NODE_ID.replace("{n}", n)
}

/// A lineage shape: how many nodes, and which node was built from which. Node 0 is the root and
/// every other node descends from it, so one push from the root reaches them all.
struct Shape {
    name: &'static str,
    nodes: i64,
    /// `(derived, basis)` pairs, in the order ingest would write them (a basis before its derivative).
    edges: Vec<(i64, i64)>,
}

/// A chain of `depth` derivatives below the root.
fn chain(depth: i64) -> Shape {
    Shape {
        name: "chain",
        nodes: depth + 1,
        edges: (1..=depth).map(|n| (n, n - 1)).collect(),
    }
}

/// A tree: every node has `fan_out` derivatives, `depth` levels below the root.
fn tree(fan_out: i64, depth: u32) -> Shape {
    let nodes: i64 = (0..=depth).map(|level| fan_out.pow(level)).sum();
    Shape {
        name: "tree",
        nodes,
        edges: (1..nodes).map(|n| (n, (n - 1) / fan_out)).collect(),
    }
}

/// `layers` layers of `width` nodes below the root. Layer 1 is built from the root; every node of
/// a later layer from two neighbours of the layer above, so the lineage is full of diamonds.
fn layered(layers: i64, width: i64) -> Shape {
    let node = |layer: i64, j: i64| 1 + (layer - 1) * width + j;
    let mut edges = Vec::new();
    for j in 0..width {
        edges.push((node(1, j), 0));
    }
    for layer in 2..=layers {
        for j in 0..width {
            edges.push((node(layer, j), node(layer - 1, j)));
            edges.push((node(layer, j), node(layer - 1, (j + 1) % width)));
        }
    }
    Shape {
        name: "layered",
        nodes: 1 + layers * width,
        edges,
    }
}

fn shapes() -> Vec<(String, Shape)> {
    vec![
        ("chain depth 50".into(), chain(50)),
        ("tree fan-out 100, depth 1".into(), tree(100, 1)),
        ("tree fan-out 100, depth 2".into(), tree(100, 2)),
        ("layered 50 x 200".into(), layered(50, 200)),
    ]
}

/// A binding to write the lineage under.
async fn binding(db: &TestDb) -> i64 {
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    db.binding(
        repository,
        "tracker-east",
        ("tracker", "tracker-east.example.invalid"),
        i32::MAX,
    )
    .await
}

/// Writes the nodes (all `public`, each with its first permission check) and then the edges.
/// Returns how long the edges took, which after migration 0008 includes the inherit trigger.
async fn build(db: &TestDb, binding: i64, shape: &Shape) -> f64 {
    let evidence = format!(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, \
             source_instance, object_type, native_id, revision, locator, content_digest, body, \
             retrieved_at, event_time, valid_from, sensitivity, acl_version, acl_checked_at, \
             policy_epoch, retention_policy) \
         SELECT {id}, b.repository_id, b.binding_id, b.provider, b.source_instance, 'issue', \
             'n' || g, '1', 'https://tracker.example.invalid/n' || g, 'sha256:' || repeat('b', 64), \
             'body', now() - interval '2 hours', now() - interval '3 hours', \
             now() - interval '1 hour', 'public', 'acl-1', now() - interval '1 minute', 0, 'standard' \
         FROM source_bindings b, generate_series(0, $2 - 1) g WHERE b.binding_id = $1",
        id = node_id("g"),
    );
    sqlx::query(sqlx::AssertSqlSafe(evidence))
        .bind(binding)
        .bind(shape.nodes)
        .execute(&db.owner)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, acl_version, acl_checked_at, sensitivity FROM evidence",
    )
    .execute(&db.owner)
    .await
    .unwrap();

    let (derived, basis): (Vec<i64>, Vec<i64>) = shape.edges.iter().copied().unzip();
    let edges = format!(
        "INSERT INTO evidence_basis (evidence_id, basis_id, repository_id) \
         SELECT {d}, {b}, $3 FROM unnest($1::bigint[], $2::bigint[]) WITH ORDINALITY AS e(d, b, o) \
         ORDER BY o",
        d = node_id("e.d"),
        b = node_id("e.b"),
    );
    let repository: i64 =
        sqlx::query_scalar("SELECT repository_id FROM source_bindings WHERE binding_id = $1")
            .bind(binding)
            .fetch_one(&db.owner)
            .await
            .unwrap();
    let started = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(edges))
        .bind(derived)
        .bind(basis)
        .bind(repository)
        .execute(&db.owner)
        .await
        .unwrap();
    millis(started)
}

fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// One later permission check of the root at `level`, as ingest writes it. Returns milliseconds.
async fn recheck_root(conn: &mut PgConnection, level: &str) -> f64 {
    let sql = format!(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'acl-2', now(), $1 FROM evidence WHERE evidence_id = {root}",
        root = node_id("0"),
    );
    let started = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(level)
        .execute(&mut *conn)
        .await
        .unwrap();
    millis(started)
}

/// How many nodes are at `level`.
async fn count_at(db: &TestDb, level: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM acl_state WHERE sensitivity = $1")
        .bind(level)
        .fetch_one(&db.owner)
        .await
        .unwrap()
}

/// (a) A recheck of the root that tightens every descendant, three times per shape (public to
/// internal, to confidential, to restricted), and a recheck that changes nothing.
#[tokio::test]
#[ignore = "measurement for issue #133; run by hand with --ignored --nocapture"]
async fn fold_latency_of_a_root_whose_descendants_tighten() {
    for (label, shape) in shapes() {
        let db = TestDb::migrated().await;
        let binding = binding(&db).await;
        let edges_ms = build(&db, binding, &shape).await;
        let mut conn = db.owner.acquire().await.unwrap();
        sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
        let mut tightening = Vec::new();
        for level in ["internal", "confidential", "restricted"] {
            tightening.push(recheck_root(&mut conn, level).await);
            assert_eq!(
                count_at(&db, level).await,
                shape.nodes,
                "{label} at {level}"
            );
        }
        let unchanged = recheck_root(&mut conn, "restricted").await;
        drop(conn);
        println!(
            "fold {label} ({name}): nodes={nodes} edges={edges} write_edges_ms={edges_ms:.1} \
             tighten_ms={t:.1?} unchanged_ms={unchanged:.2}",
            name = shape.name,
            nodes = shape.nodes,
            edges = shape.edges.len(),
            t = tightening,
        );
        db.finish().await;
    }
}

/// Runs the migrations from 0008 on and returns milliseconds.
async fn time_migrate(db: &TestDb) -> f64 {
    let started = Instant::now();
    kb_service::db::migrate(&db.owner).await.unwrap();
    millis(started)
}

/// (b) The backfill of migration 0008 on a database migrated before it, for the two large shapes:
/// once with nothing to tighten and once with a restricted root, so every node rises. The first
/// line is the same migration run on an empty database, the fixed cost to subtract.
#[tokio::test]
#[ignore = "measurement for issue #133; run by hand with --ignored --nocapture"]
async fn backfill_time_of_migration_0008() {
    let db = TestDb::migrated_before(8).await;
    println!("backfill empty: migrate_ms={:.1}", time_migrate(&db).await);
    db.finish().await;

    for (label, shape) in shapes().into_iter().filter(|(_, s)| s.nodes > 1000) {
        for restricted_root in [false, true] {
            let db = TestDb::migrated_before(8).await;
            let binding = binding(&db).await;
            build(&db, binding, &shape).await;
            if restricted_root {
                let sql = format!(
                    "UPDATE acl_state SET sensitivity = 'restricted' WHERE evidence_id = {}",
                    node_id("0")
                );
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&db.owner)
                    .await
                    .unwrap();
            }
            let ms = time_migrate(&db).await;
            let expected = if restricted_root { shape.nodes } else { 0 };
            assert_eq!(count_at(&db, "restricted").await, expected, "{label}");
            println!(
                "backfill {label}: nodes={nodes} edges={edges} restricted_root={restricted_root} \
                 migrate_ms={ms:.1}",
                nodes = shape.nodes,
                edges = shape.edges.len(),
            );
            db.finish().await;
        }
    }
}
