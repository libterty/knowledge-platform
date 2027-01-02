#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Replay is idempotent (#6, `02-github.md` Synchronization step 3: "retrying a page after a crash
//! must produce the same state"). One fixed log of source events, over two bindings, is applied in
//! order, with every event sent twice and in a seeded random order, each time to a fresh database.
//! After a rebuild and the worker, the three databases must hold the same thing, read through a
//! canonical projection that leaves out what is order-dependent on purpose (row ids, the time a row
//! was written, the epoch it was written at).
//!
//! The log is built so that the events of one identity and digest carry the same claims: claim sets
//! are versioned and the newest wins, so two different claim lists for one evidence are an order
//! on purpose. A permission recheck only tightens and every check has its own time, because the
//! fold into `acl_state` takes the later of two checks and breaks a tie by arrival. The data is
//! synthetic.

mod common;
use axum::Router;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post_json, query_request};
use kb_contract::RebuildResponse;
use kb_contract::schema_tag::decode;
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One source event.
#[derive(Debug, Clone)]
enum Op {
    Ingest {
        west: bool,
        item: Value,
    },
    RevokeObject {
        binding: &'static str,
        native_id: &'static str,
    },
}

struct World {
    db: TestDb,
    router: Router,
    east: String,
    west: String,
    reader: String,
    policy: String,
    operator: String,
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
        east: db.connector("tenant-a", east).await,
        west: db.connector("tenant-a", west).await,
        reader: db
            .reader("tenant-a", repository, &["review"], &["self"])
            .await,
        policy: db.policy("tenant-a", repository).await,
        operator: db.operator("tenant-a", repository).await,
        router: app(&db, 5000),
        db,
    }
}

fn issue(west: bool, native_id: &str, revision: &str, digest: char, edges: &[(&str, &str)]) -> Op {
    let mut item = ingest_item(native_id, &format!("content of {native_id} at {revision}"));
    item["object"]["revision"] = json!(revision);
    item["content_digest"] = json!(format!("sha256:{}", digest.to_string().repeat(64)));
    if west {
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
                "type": "refers_to", "resolution": "resolved", "confidence": 1.0
            })
        })
        .collect();
    Op::Ingest { west, item }
}

/// The same event seen again with a stricter permission, checked `seconds_ago` seconds ago.
fn recheck(op: &Op, sensitivity: &str, acl_version: &str, seconds_ago: i64) -> Op {
    let Op::Ingest { west, item } = op else {
        panic!("only an ingest can be rechecked");
    };
    let mut item = item.clone();
    item["sensitivity"] = json!(sensitivity);
    item["acl_version"] = json!(acl_version);
    item["acl_checked_at"] = json!(ago(seconds_ago));
    Op::Ingest { west: *west, item }
}

/// The fixed event log. Every event of one identity and digest carries the same claims.
fn log() -> Vec<Op> {
    let a1 = issue(false, "1", "3", 'a', &[("1", "2")]);
    let a1_revision_4 = issue(false, "1", "4", 'b', &[("1", "3")]);
    let a2 = issue(false, "2", "3", 'c', &[]);
    let secret = issue(false, "secret-7", "3", 'd', &[("secret-7", "1")]);
    let secret_revision_4 = issue(false, "secret-7", "4", 'e', &[("secret-7", "2")]);
    let w1 = issue(true, "10", "3", 'f', &[("10", "1")]);
    let w2 = issue(true, "11", "3", 'a', &[]);
    let w2_revision_4 = issue(true, "11", "4", 'b', &[("11", "10")]);
    vec![
        a1.clone(),
        a1.clone(),
        recheck(&a1, "confidential", "acl-8", 50),
        recheck(&a1, "confidential", "acl-9", 40),
        a1_revision_4,
        a2.clone(),
        a2,
        secret.clone(),
        Op::RevokeObject {
            binding: "tracker-east",
            native_id: "secret-7",
        },
        // Late events about the revoked object: a resend of the old one and a newer revision.
        secret,
        secret_revision_4,
        w1.clone(),
        w1.clone(),
        recheck(&w1, "confidential", "acl-8", 45),
        w2,
        w2_revision_4,
    ]
}

/// xorshift64 and a Fisher-Yates shuffle: a fixed permutation for a fixed seed, no dependency.
fn permute<T: Clone>(items: &[T], seed: u64) -> Vec<T> {
    let mut state = seed;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut out = items.to_vec();
    for i in (1..out.len()).rev() {
        let j = usize::try_from(next() % (i as u64 + 1)).unwrap();
        out.swap(i, j);
    }
    out
}

fn twice(ops: &[Op]) -> Vec<Op> {
    ops.iter().flat_map(|op| [op.clone(), op.clone()]).collect()
}

async fn apply(w: &World, op: &Op) {
    let (status, body) = match op {
        Op::Ingest { west, item } => {
            let token = if *west { &w.west } else { &w.east };
            post_json(
                &w.router,
                "/v1/ingest",
                Some(token),
                &ingest_request(std::slice::from_ref(item)),
            )
            .await
        }
        Op::RevokeObject { binding, native_id } => {
            post_json(
                &w.router,
                "/v1/revoke",
                Some(&w.policy),
                &json!({
                    "schema": "revoke-request/v1", "target": "object", "binding": binding,
                    "object": {"type": "issue", "native_id": native_id, "revision": "3"},
                    "reason": "owner request (synthetic)", "effective_at": ago(5)
                }),
            )
            .await
        }
    };
    assert_eq!(status, StatusCode::OK, "{op:?}: {body}");
}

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
    let (status, body) = post_json(
        &w.router,
        "/v1/rebuild",
        Some(&w.operator),
        &json!({
            "schema": "rebuild-request/v1",
            "repo": {"org": "example-org", "provider_instance": "scm.example.invalid", "repository": "repo-17"},
            "revision": SHA, "default": true, "reason": "after replay (synthetic)"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let generation = i64::try_from(decode::<RebuildResponse>(&body).unwrap().generation).unwrap();
    drain_worker(w).await;
    generation
}

/// Drops the fields that depend on when or at which epoch a row was written.
fn without_write_order(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("recorded_at");
            map.remove("policy_epoch");
            map.values_mut().for_each(without_write_order);
        }
        Value::Array(items) => items.iter_mut().for_each(without_write_order),
        _ => {}
    }
}

/// Asks as a reader that lets a person see the answer.
async fn ask(w: &World, generation: i64, objects: &[(&str, &str)]) -> Value {
    let mut request = query_request(
        "repo-17",
        &json!({
            "recipients": [{"type": "person"}],
            "snapshot": {"generation": generation}
        }),
    );
    if !objects.is_empty() {
        request["objects"] = objects
            .iter()
            .map(|(id, revision)| json!({"type": "issue", "native_id": id, "revision": revision}))
            .collect();
    }
    let (status, mut body) = post_json(&w.router, "/v1/query", Some(&w.reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    without_write_order(&mut body);
    // A query with no objects answers "recent" first, which is by `recorded_at`: the order the
    // events arrived in, on purpose. What must not depend on it is which items are there.
    if let Some(items) = body["items"].as_array_mut() {
        items.sort_by_key(|item| item["evidence"]["evidence_id"].to_string());
    }
    body
}

type AclRow = (String, String, String, Option<String>, Option<String>);

/// What must be the same however the events arrived.
#[derive(Debug, PartialEq)]
struct Projection {
    /// Every piece of evidence and its digest.
    evidence: Vec<(String, String)>,
    /// The permission state in effect, without the time of the check.
    acl: Vec<AclRow>,
    revoked: Vec<String>,
    /// The edges of the newest claim set of each piece of evidence.
    claims: BTreeMap<String, BTreeSet<String>>,
    /// The identities of the relations of the rebuilt generation.
    relations: Vec<String>,
    /// What fixed reader queries answer.
    answers: Vec<Value>,
}

async fn project(w: &World, generation: i64) -> Projection {
    let owner = &w.db.owner;
    let evidence = sqlx::query_as("SELECT evidence_id, content_digest FROM evidence ORDER BY 1")
        .fetch_all(owner)
        .await
        .unwrap();
    let acl = sqlx::query_as(
        "SELECT evidence_id, acl_version, sensitivity, valid_to::text, expires_at::text \
         FROM acl_state ORDER BY 1",
    )
    .fetch_all(owner)
    .await
    .unwrap();
    let revoked = sqlx::query_scalar("SELECT evidence_id FROM revoked_evidence ORDER BY 1")
        .fetch_all(owner)
        .await
        .unwrap();
    let edges: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.evidence_id, c.from_kind || ':' || c.from_id || ' ' || c.rel_type || ' ' \
                || c.to_kind || ':' || c.to_id || ' ' || c.resolution || ' ' || c.confidence::text \
         FROM relation_candidates c \
         WHERE c.claim_set = (SELECT max(s.claim_set) FROM claim_sets s WHERE s.evidence_id = c.evidence_id)",
    )
    .fetch_all(owner)
    .await
    .unwrap();
    let mut claims: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (evidence_id, edge) in edges {
        claims.entry(evidence_id).or_default().insert(edge);
    }
    let relations = sqlx::query_scalar(
        "SELECT encode(identity_sha256, 'hex') FROM relations WHERE generation = $1 ORDER BY 1",
    )
    .bind(generation)
    .fetch_all(owner)
    .await
    .unwrap();
    let answers = vec![
        ask(w, generation, &[]).await,
        ask(w, generation, &[("1", "3")]).await,
        ask(w, generation, &[("10", "3"), ("11", "4")]).await,
        ask(w, generation, &[("secret-7", "3"), ("secret-7", "4")]).await,
    ];
    Projection {
        evidence,
        acl,
        revoked,
        claims,
        relations,
        answers,
    }
}

/// Compares field by field, so a failure says which part of the state differs.
fn same(got: &Projection, want: &Projection, what: &str) {
    assert_eq!(got.evidence, want.evidence, "{what}: evidence");
    assert_eq!(got.acl, want.acl, "{what}: acl state");
    assert_eq!(got.revoked, want.revoked, "{what}: revoked");
    assert_eq!(got.claims, want.claims, "{what}: claims");
    assert_eq!(got.relations, want.relations, "{what}: relations");
    assert_eq!(got.answers, want.answers, "{what}: reader answers");
}

/// Applies `ops` to a fresh database, rebuilds the default branch, runs the worker dry and reads
/// the result.
async fn run(ops: &[Op]) -> Projection {
    let w = world().await;
    for op in ops {
        apply(&w, op).await;
    }
    drain_worker(&w).await;
    let generation = rebuild(&w).await;
    let projection = project(&w, generation).await;
    w.db.finish().await;
    projection
}

#[tokio::test]
async fn the_same_events_in_order_twice_over_or_shuffled_leave_the_same_state() {
    let log = log();
    let in_order = run(&log).await;

    // The projection is not empty: the comparison below is about something.
    assert_eq!(in_order.evidence.len(), 8);
    assert_eq!(in_order.revoked.len(), 2);
    assert_eq!(in_order.relations.len(), 4);
    assert_eq!(
        in_order.claims.len(),
        4,
        "only evidence with edges, and not the revoked ones"
    );
    assert!(in_order.acl.iter().any(|row| row.2 == "confidential"));
    assert!(in_order.answers.iter().any(|answer| {
        answer["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    }));

    let shuffled = permute(&log, 0x9E37_79B9_7F4A_7C15);
    assert_ne!(
        shuffled
            .iter()
            .map(|o| format!("{o:?}"))
            .collect::<Vec<_>>(),
        log.iter().map(|o| format!("{o:?}")).collect::<Vec<_>>(),
        "the seed must give another order"
    );
    let (doubled, permuted) = (run(&twice(&log)).await, run(&shuffled).await);
    same(&doubled, &in_order, "every event sent twice");
    same(&permuted, &in_order, "a seeded permutation");
}

#[tokio::test]
async fn a_late_event_about_revoked_evidence_never_brings_it_back_in_any_order() {
    let secret = issue(false, "secret-7", "3", 'd', &[("secret-7", "1")]);
    let secret_revision_4 = issue(false, "secret-7", "4", 'e', &[("secret-7", "2")]);
    let live = issue(false, "1", "3", 'a', &[("1", "2")]);
    let revoke = Op::RevokeObject {
        binding: "tracker-east",
        native_id: "secret-7",
    };
    let events = vec![
        secret.clone(),
        secret.clone(),
        secret_revision_4,
        live,
        revoke.clone(),
    ];
    let mut orders = vec![
        events.clone(),
        // The revocation first: every later event is "late".
        std::iter::once(revoke)
            .chain(events.iter().take(4).cloned())
            .collect(),
    ];
    orders.extend((1..=6).map(|seed| permute(&events, seed * 0x2545_F491_4F6C_DD1D)));
    for (number, order) in orders.iter().enumerate() {
        let w = world().await;
        for op in order {
            apply(&w, op).await;
        }
        drain_worker(&w).await;
        let generation = rebuild(&w).await;
        let what = format!("order {number}");

        let secret_ids: Vec<String> =
            sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE native_id = 'secret-7'")
                .fetch_all(&w.db.owner)
                .await
                .unwrap();
        assert_eq!(secret_ids.len(), 2, "{what}");
        let revoked: i64 =
            sqlx::query_scalar("SELECT count(*) FROM revoked_evidence WHERE evidence_id = ANY($1)")
                .bind(&secret_ids)
                .fetch_one(&w.db.owner)
                .await
                .unwrap();
        assert_eq!(revoked, 2, "{what}: both are revoked");
        // Nothing of it is left to serve or to build from.
        for (table, column) in [
            ("evidence", "body IS NOT NULL"),
            ("evidence_search", "true"),
            ("claim_sets", "true"),
            ("relation_candidates", "true"),
            ("relations", "true"),
        ] {
            let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} WHERE evidence_id = ANY($1) AND {column}"
            )))
            .bind(&secret_ids)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
            assert_eq!(left, 0, "{what}: {table} still holds revoked evidence");
        }
        let edges: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM relations WHERE from_id = 'secret-7' OR to_id = 'secret-7'",
        )
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
        assert_eq!(edges, 0, "{what}");
        for objects in [
            vec![],
            vec![("1", "3")],
            vec![("2", "3")],
            vec![("secret-7", "3"), ("secret-7", "4")],
        ] {
            let answer = ask(&w, generation, &objects).await.to_string();
            assert!(!answer.contains("secret-7"), "{what}: {objects:?}");
            for id in &secret_ids {
                assert!(!answer.contains(id.as_str()), "{what}: {objects:?}");
            }
        }
        w.db.finish().await;
    }
}
