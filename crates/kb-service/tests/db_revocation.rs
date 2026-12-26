#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Revoking a binding or an object, and what is derived from it. The data is synthetic.

mod common;
use common::TestDb;
use kb_contract::RevokeRequest;
use kb_contract::schema_tag::decode;
use kb_service::TenantScope;
use kb_service::db::revoke::{RevokeError, Revoked, revoke};
use serde_json::json;
use std::collections::BTreeSet;

struct World {
    db: TestDb,
    scope: TenantScope,
    repository: i64,
    east: i64,
    west: i64,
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
        db,
        scope: TenantScope::for_tests("tenant-a"),
        repository,
        east,
        west,
    }
}

fn binding_request(binding: &str) -> RevokeRequest {
    decode(&json!({
        "schema": "revoke-request/v1",
        "target": "binding",
        "binding": binding,
        "reason": "owner request (synthetic)",
        "effective_at": common::http::ago(10)
    }))
    .unwrap()
}

fn object_request(
    binding: &str,
    native_id: &str,
    revision: &str,
    fragment: Option<&str>,
) -> RevokeRequest {
    let mut object = json!({"type": "issue", "native_id": native_id, "revision": revision});
    if let Some(fragment) = fragment {
        object["fragment"] = json!(fragment);
    }
    decode(&json!({
        "schema": "revoke-request/v1",
        "target": "object",
        "binding": binding,
        "object": object,
        "reason": "owner request (synthetic)",
        "effective_at": common::http::ago(10)
    }))
    .unwrap()
}

async fn run(w: &World, request: &RevokeRequest) -> Result<Revoked, RevokeError> {
    revoke(&w.scope, &w.db.api, w.repository, request).await
}

async fn revoked(w: &World) -> BTreeSet<String> {
    sqlx::query_scalar("SELECT evidence_id FROM revoked_evidence")
        .fetch_all(&w.db.owner)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

async fn purge_jobs(w: &World) -> BTreeSet<String> {
    sqlx::query_scalar("SELECT evidence_id FROM outbox WHERE kind = 'purge' AND state = 'pending'")
        .fetch_all(&w.db.owner)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

async fn ledger_rows(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revocations")
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

/// A revision of an object other than revision `1`, written by hand.
async fn put_revision(
    w: &World,
    binding: i64,
    native_id: &str,
    revision: &str,
    fragment: &str,
) -> String {
    let id =
        w.db.put_evidence(
            binding,
            &format!("{native_id}@{revision}#{fragment}"),
            "body",
        )
        .await;
    sqlx::query(
        "UPDATE evidence SET native_id = $2, revision = $3, fragment = $4 WHERE evidence_id = $1",
    )
    .bind(&id)
    .bind(native_id)
    .bind(revision)
    .bind(fragment)
    .execute(&w.db.owner)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn revoking_a_binding_revokes_all_its_evidence_and_nothing_of_other_bindings() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "1", "a").await;
    let b = w.db.put_evidence(w.east, "2", "b").await;
    let other = w.db.put_evidence(w.west, "1", "c").await;

    let done = run(&w, &binding_request("tracker-east")).await.unwrap();

    assert_eq!(
        done,
        Revoked {
            policy_epoch: 1,
            evidence: 2
        }
    );
    assert_eq!(revoked(&w).await, BTreeSet::from([a.clone(), b.clone()]));
    assert!(!revoked(&w).await.contains(&other));
    assert_eq!(purge_jobs(&w).await, BTreeSet::from([a, b]));
    let (target, reason, binding_key): (String, String, String) = sqlx::query_as(
        "SELECT r.target, r.reason, b.binding_key FROM revocations r \
         JOIN source_bindings b ON b.binding_id = r.binding_id",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        (target.as_str(), reason.as_str(), binding_key.as_str()),
        ("binding", "owner request (synthetic)", "tracker-east")
    );
    w.db.finish().await;
}

#[tokio::test]
async fn revoking_an_object_without_a_fragment_covers_every_fragment_and_revision_of_it() {
    let w = world().await;
    let r1 = put_revision(&w, w.east, "42", "1", "").await;
    let r2 = put_revision(&w, w.east, "42", "2", "").await;
    let comment = put_revision(&w, w.east, "42", "1", "comment-7").await;
    let later_comment = put_revision(&w, w.east, "42", "3", "comment-8").await;
    let other_object = put_revision(&w, w.east, "43", "1", "").await;
    let other_binding = put_revision(&w, w.west, "42", "1", "").await;

    // The revision in the request is only a name for the object: all revisions go.
    let done = run(&w, &object_request("tracker-east", "42", "2", None))
        .await
        .unwrap();

    assert_eq!(done.evidence, 4);
    assert_eq!(
        revoked(&w).await,
        BTreeSet::from([r1, r2, comment, later_comment])
    );
    assert!(!revoked(&w).await.contains(&other_object));
    assert!(!revoked(&w).await.contains(&other_binding));
    w.db.finish().await;
}

#[tokio::test]
async fn revoking_a_fragment_covers_only_that_fragment_in_every_revision() {
    let w = world().await;
    let whole = put_revision(&w, w.east, "42", "1", "").await;
    let c7_r1 = put_revision(&w, w.east, "42", "1", "comment-7").await;
    let c7_r2 = put_revision(&w, w.east, "42", "2", "comment-7").await;
    let c8 = put_revision(&w, w.east, "42", "1", "comment-8").await;

    let done = run(
        &w,
        &object_request("tracker-east", "42", "1", Some("comment-7")),
    )
    .await
    .unwrap();

    assert_eq!(done.evidence, 2);
    assert_eq!(revoked(&w).await, BTreeSet::from([c7_r1, c7_r2]));
    assert!(!revoked(&w).await.contains(&whole));
    assert!(!revoked(&w).await.contains(&c8));
    w.db.finish().await;
}

#[tokio::test]
async fn revocation_follows_the_lineage_down_through_several_levels_and_bindings() {
    let w = world().await;
    // a -> b -> c, and d is built from both b and c (a diamond), in the other binding. e is unrelated
    // and f is built from e.
    let a = w.db.put_evidence(w.east, "a", "a").await;
    let b = w.db.put_evidence(w.east, "b", "b").await;
    let c = w.db.put_evidence(w.east, "c", "c").await;
    let d = w.db.put_evidence(w.west, "d", "d").await;
    let e = w.db.put_evidence(w.east, "e", "e").await;
    let f = w.db.put_evidence(w.east, "f", "f").await;
    for (derived, basis) in [(&b, &a), (&c, &b), (&d, &b), (&d, &c), (&f, &e)] {
        w.db.derive(derived, basis).await;
    }

    // Revoking the middle takes its descendants and leaves its ancestor.
    let middle = run(&w, &object_request("tracker-east", "b", "1", None))
        .await
        .unwrap();
    assert_eq!(middle.evidence, 3);
    assert_eq!(
        revoked(&w).await,
        BTreeSet::from([b.clone(), c.clone(), d.clone()])
    );

    // Revoking the root takes what is left of the lineage, and not what was revoked already twice.
    let root = run(&w, &object_request("tracker-east", "a", "1", None))
        .await
        .unwrap();
    assert_eq!(root.evidence, 1);
    assert_eq!(
        revoked(&w).await,
        BTreeSet::from([a.clone(), b.clone(), c.clone(), d.clone()])
    );
    assert_eq!(purge_jobs(&w).await, revoked(&w).await);
    // The unrelated chain is untouched.
    assert!(!revoked(&w).await.contains(&e));
    assert!(!revoked(&w).await.contains(&f));
    w.db.finish().await;
}

#[tokio::test]
async fn a_cycle_in_the_lineage_does_not_loop() {
    let w = world().await;
    let a = w.db.put_evidence(w.east, "a", "a").await;
    let b = w.db.put_evidence(w.east, "b", "b").await;
    // Ingest cannot produce this, but nothing in the table forbids it, so the walk must stop anyway.
    w.db.derive(&b, &a).await;
    w.db.derive(&a, &b).await;
    let done = run(&w, &binding_request("tracker-east")).await.unwrap();
    assert_eq!(done.evidence, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn revoking_again_takes_a_new_epoch_and_queues_no_second_purge() {
    let w = world().await;
    w.db.put_evidence(w.east, "1", "a").await;
    let first = run(&w, &binding_request("tracker-east")).await.unwrap();
    let again = run(&w, &binding_request("tracker-east")).await.unwrap();
    assert_eq!((first.policy_epoch, again.policy_epoch), (1, 2));
    assert_eq!(again.evidence, 0);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox WHERE kind = 'purge'")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(jobs, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn an_object_that_has_no_evidence_yet_is_still_recorded() {
    let w = world().await;
    let done = run(&w, &object_request("tracker-east", "99", "1", None))
        .await
        .unwrap();
    assert_eq!((done.policy_epoch, done.evidence), (1, 0));
    assert_eq!(ledger_rows(&w).await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn an_unknown_binding_is_refused_the_same_for_every_cause_and_writes_nothing() {
    let w = world().await;
    let other =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
            .await;
    w.db.binding(
        other,
        "tracker-north",
        ("tracker", "tracker-north.example.invalid"),
        3600,
    )
    .await;
    w.db.put_evidence(w.east, "1", "a").await;
    // A binding of another tenant's repository, and one that does not exist at all.
    for key in ["tracker-north", "no-such-binding"] {
        let error = run(&w, &binding_request(key)).await.unwrap_err();
        assert!(
            matches!(error, RevokeError::UnknownBinding),
            "{key}: {error}"
        );
    }
    assert_eq!(ledger_rows(&w).await, 0);
    assert!(revoked(&w).await.is_empty());
    let epochs: Vec<i64> = sqlx::query_scalar("SELECT policy_epoch FROM repositories")
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
    assert!(epochs.iter().all(|epoch| *epoch == 0), "{epochs:?}");
    w.db.finish().await;
}

#[tokio::test]
async fn effective_at_may_be_past_or_now_but_not_more_than_a_minute_ahead() {
    let w = world().await;
    w.db.put_evidence(w.east, "1", "a").await;
    let with = |effective_at: String| {
        let mut request = binding_request("tracker-east");
        request.effective_at = kb_contract::Timestamp::parse(&effective_at).unwrap();
        request
    };
    for ok in [
        common::http::ago(86_400 * 30),
        common::http::ago(0),
        common::http::ago(-30),
    ] {
        run(&w, &with(ok.clone()))
            .await
            .unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    let before = ledger_rows(&w).await;
    for late in [common::http::ago(-120), common::http::ago(-86_400)] {
        let error = run(&w, &with(late.clone())).await.unwrap_err();
        assert!(matches!(error, RevokeError::EffectiveAtInFuture), "{late}");
    }
    assert_eq!(ledger_rows(&w).await, before);
    // The stored value is the one sent: recorded, not acted on.
    let oldest = kb_contract::Timestamp::parse(&common::http::ago(86_400 * 30)).unwrap();
    let stored: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM effective_at)::bigint FROM revocations ORDER BY revocation_id LIMIT 1",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert!(
        (stored - oldest.unix()).abs() <= 5,
        "{stored} vs {}",
        oldest.unix()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_failure_in_the_middle_leaves_no_ledger_row_no_epoch_and_no_revoked_evidence() {
    let w = world().await;
    w.db.put_evidence(w.east, "1", "a").await;
    sqlx::query("REVOKE INSERT ON outbox FROM kb_api")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let error = run(&w, &binding_request("tracker-east")).await.unwrap_err();
    assert!(matches!(error, RevokeError::Db(_)), "{error}");
    assert_eq!(ledger_rows(&w).await, 0);
    assert!(revoked(&w).await.is_empty());
    let epoch: i64 =
        sqlx::query_scalar("SELECT policy_epoch FROM repositories WHERE repository_id = $1")
            .bind(w.repository)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(epoch, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn concurrent_revocations_get_distinct_strictly_increasing_epochs() {
    let w = world().await;
    for i in 0..4 {
        w.db.put_evidence(w.east, &format!("e{i}"), "a").await;
    }
    let pool = w.db.api_pool(8);
    let tasks: Vec<_> = (0..8)
        .map(|i| {
            let pool = pool.clone();
            let scope = w.scope.clone();
            let repository = w.repository;
            // Half revoke the binding, half an object that is also in it: they overlap on purpose.
            let request = if i % 2 == 0 {
                binding_request("tracker-east")
            } else {
                object_request("tracker-east", "e1", "1", None)
            };
            tokio::spawn(async move { revoke(&scope, &pool, repository, &request).await.unwrap() })
        })
        .collect();
    let mut epochs = Vec::new();
    for task in tasks {
        epochs.push(task.await.unwrap().policy_epoch);
    }
    epochs.sort_unstable();
    assert_eq!(epochs, (1..=8).collect::<Vec<u64>>());
    // The ledger agrees: in the order the rows were written the epochs only go up.
    let ledger: Vec<i64> =
        sqlx::query_scalar("SELECT policy_epoch FROM revocations ORDER BY revocation_id")
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert!(
        ledger.windows(2).all(|pair| pair[0] < pair[1]),
        "{ledger:?}"
    );
    assert_eq!(revoked(&w).await.len(), 4);
    assert_eq!(purge_jobs(&w).await.len(), 4);
    pool.close().await;
    w.db.finish().await;
}

/// How long the lineage walk takes on synthetic data. Run it on its own:
/// `cargo test -p kb-service --features db-tests --test db_revocation -- --ignored --nocapture`.
/// It prints the time and asserts only a generous bound, so it measures and does not flake.
#[tokio::test]
#[ignore = "benchmark: prints a timing"]
async fn lineage_walk_over_ten_thousand_pieces_of_evidence() {
    // (shape, layers, pieces per layer, how many of the previous layer a piece is built from)
    for (shape, layers, per_layer, spread) in [
        ("chain", 10_000_i64, 1_i64, 1_i64),
        ("layers", 100, 100, 100),
        ("fan-out", 2, 5_000, 1),
    ] {
        let w = world().await;
        // layers x per_layer pieces of evidence; each piece of a layer is built from two of the
        // previous layer (one when per_layer is 1).
        sqlx::query(
            "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
                 object_type, native_id, revision, locator, content_digest, body, retrieved_at, valid_from, \
                 sensitivity, acl_version, acl_checked_at, policy_epoch, retention_policy) \
             SELECT 'ev-' || lpad(to_hex(l * 100000 + i), 64, '0'), $1, $2, 'tracker', \
                 'tracker-east.example.invalid', 'issue', l || '-' || i, '1', 'https://tracker.example.invalid/x', \
                 'sha256:' || repeat('b', 64), 'body', now(), now(), 'internal', 'acl-1', now(), 0, 'standard' \
             FROM generate_series(0, $3 - 1) AS l, generate_series(0, $4 - 1) AS i",
        )
        .bind(w.repository)
        .bind(w.east)
        .bind(layers)
        .bind(per_layer)
        .execute(&w.db.owner)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO evidence_basis (evidence_id, basis_id, repository_id) \
             SELECT 'ev-' || lpad(to_hex(l * 100000 + i), 64, '0'), \
                    'ev-' || lpad(to_hex((l - 1) * 100000 + ((i + k) % $4)), 64, '0'), $1 \
             FROM generate_series(1, $3 - 1) AS l, generate_series(0, $2 - 1) AS i, generate_series(0, 1) AS k \
             WHERE k < LEAST(2, $4) \
             ON CONFLICT DO NOTHING",
        )
        .bind(w.repository)
        .bind(per_layer)
        .bind(layers)
        .bind(spread)
        .execute(&w.db.owner)
        .await
        .unwrap();
        sqlx::query("ANALYZE evidence_basis")
            .execute(&w.db.owner)
            .await
            .unwrap();
        sqlx::query("ANALYZE evidence")
            .execute(&w.db.owner)
            .await
            .unwrap();
        let edges: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence_basis")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
        // Revoke the object that sits at the root of the lineage.
        let request = object_request("tracker-east", "0-0", "1", None);
        let started = std::time::Instant::now();
        let done = run(&w, &request).await.unwrap();
        let took = started.elapsed();
        println!(
            "lineage {shape}: {} evidence, {edges} edges, revoked {} in {took:?}",
            layers * per_layer,
            done.evidence
        );
        assert!(done.evidence >= 1);
        assert!(
            took < std::time::Duration::from_secs(60),
            "{shape}: {took:?}"
        );
        w.db.finish().await;
    }
}
