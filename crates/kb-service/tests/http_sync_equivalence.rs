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
//! A second family of runs carries a checkpoint: every ingest is one logical commit that advances
//! the cursor of its binding, as a connector does, and one variant sends each request again after
//! a "lost response" (a check sent twice, an advance sent twice and refused the second time, then
//! the cursor is read and the connector goes on). The cursor must end at one step per commit.
//!
//! The log also holds deletes (#148). A delete covers the revisions the connector retrieved at or
//! before the time it saw the object gone, so a late older write stays deleted and a recreate
//! (retrieved later, another revision) reads, whatever the order. Deletes and writes carry fixed
//! timestamps, so the events of one object compare the same way in every run.
//!
//! The harness is not a guarantee beyond its precondition. `two_claim_lists_for_one_identity_are_
//! order_dependent_on_purpose` shows what happens without it.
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
    /// The source says the object is gone, seen `observed` seconds before the run's base time.
    Delete {
        native_id: &'static str,
        observed: i64,
    },
}

/// One moment for the whole test binary, so the timestamps of the events compare the same in
/// every run of a log (`ago` moves on with the clock).
fn at(seconds_ago: i64) -> String {
    static BASE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(|| time::OffsetDateTime::now_utc().unix_timestamp());
    kb_contract::Timestamp::from_unix(base - seconds_ago).to_string()
}

/// `op` with the time the connector retrieved it set.
fn retrieved(op: Op, seconds_ago: i64) -> Op {
    let Op::Ingest { west, mut item } = op else {
        panic!("only an ingest is retrieved");
    };
    item["retrieved_at"] = json!(at(seconds_ago));
    Op::Ingest { west, item }
}

/// The request that carries `op` to the service.
fn request_of(op: &Op) -> Value {
    match op {
        Op::Ingest { item, .. } => ingest_request(std::slice::from_ref(item)),
        Op::Delete {
            native_id,
            observed,
        } => json!({
            "schema": "ingest-request/v1",
            "items": [],
            "deletes": [{
                "binding": "tracker-east",
                "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
                "object": {"type": "issue", "native_id": native_id},
                "observed_at": at(*observed)
            }]
        }),
        Op::RevokeObject { .. } => panic!("a revocation is not an ingest"),
    }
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
    // One object the source deletes and brings back: revision 3 is read before the delete is seen,
    // revision 2 is an older one that arrives late, revision 5 is read after it (the recreate).
    let gone = retrieved(issue(false, "20", "3", 'a', &[("20", "1")]), 300);
    let gone_older = retrieved(issue(false, "20", "2", 'b', &[("20", "2")]), 400);
    let gone_recreated = retrieved(issue(false, "20", "5", 'c', &[("20", "3")]), 100);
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
        gone.clone(),
        Op::Delete {
            native_id: "20",
            observed: 200,
        },
        // Late events about the deleted object: a resend and an older revision.
        gone,
        gone_older,
        gone_recreated,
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
        Op::Ingest { west, .. } => {
            let token = if *west { &w.west } else { &w.east };
            post_json(&w.router, "/v1/ingest", Some(token), &request_of(op)).await
        }
        Op::Delete { .. } => {
            let (status, body) =
                post_json(&w.router, "/v1/ingest", Some(&w.east), &request_of(op)).await;
            let answer = body["deletes"][0]["status"].as_str();
            assert!(
                matches!(answer, Some("deleted" | "unchanged")),
                "{op:?}: {body}"
            );
            (status, body)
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

/// How the events are sent.
#[derive(Debug, Clone, Copy)]
enum Mode {
    /// One plain ingest request per event, no checkpoint.
    Plain,
    /// Each ingest is a logical commit with a checkpoint that advances the binding's cursor. With
    /// `resend`, every request is sent again as after a lost response.
    Checkpointed { resend: bool },
}

/// What a connector remembers: the `seq` it last read, per binding (east, west).
#[derive(Debug, Default)]
struct Connector {
    after: [u64; 2],
}

impl Connector {
    async fn ingest(&mut self, w: &World, west: bool, body: &Value, resend: bool) {
        let which = usize::from(west);
        let token = if west { &w.west } else { &w.east };
        let after = self.after[which];
        let position = format!("commit-{}-{}", which, after + 1);
        let send = |advance_to: Option<&str>| {
            let mut request = body.clone();
            request["checkpoint"] = json!({"after": after});
            if let Some(position) = advance_to {
                request["checkpoint"]["advance_to"] = json!(position);
            }
            request
        };
        // An intermediate batch: only the fence.
        let check = send(None);
        for time in 0..if resend { 2 } else { 1 } {
            let (status, body) = post_json(&w.router, "/v1/ingest", Some(token), &check).await;
            assert_eq!(status, StatusCode::OK, "check {time}: {body}");
            assert_eq!(body["checkpoint"]["seq"], json!(after), "{body}");
        }
        // The last batch: advance.
        let advance = send(Some(&position));
        let (status, body) = post_json(&w.router, "/v1/ingest", Some(token), &advance).await;
        assert_eq!(status, StatusCode::OK, "advance: {body}");
        assert_eq!(body["checkpoint"]["seq"], json!(after + 1), "{body}");
        self.after[which] = after + 1;
        if resend {
            // The answer was lost: the same request is refused, and the cursor says it went in.
            let (status, body) = post_json(&w.router, "/v1/ingest", Some(token), &advance).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            let (status, body) = post_json(
                &w.router,
                "/v1/checkpoint",
                Some(token),
                &json!({"schema": "checkpoint-request/v1"}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["seq"], json!(after + 1), "{body}");
            assert_eq!(body["position"], json!(position), "{body}");
        }
    }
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
    /// The newest delete of each object: what the ledger says about when it was seen gone.
    deletes: Vec<(String, String)>,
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
    let deletes = sqlx::query_as(
        "SELECT native_id, max(effective_at)::text FROM revocations WHERE target = 'delete' \
         GROUP BY native_id ORDER BY 1",
    )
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
        ask(w, generation, &[("20", "2"), ("20", "3"), ("20", "5")]).await,
    ];
    Projection {
        evidence,
        acl,
        revoked,
        deletes,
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
    assert_eq!(got.deletes, want.deletes, "{what}: deletes");
    assert_eq!(got.claims, want.claims, "{what}: claims");
    assert_eq!(got.relations, want.relations, "{what}: relations");
    assert_eq!(got.answers, want.answers, "{what}: reader answers");
}

/// Applies `ops` to a fresh database, rebuilds the default branch, runs the worker dry and reads
/// the result. With checkpoints, the cursors must end at one step per logical commit.
async fn run_with(ops: &[Op], mode: Mode) -> Projection {
    let w = world().await;
    let mut connector = Connector::default();
    let mut commits = [0_u64; 2];
    for op in ops {
        match (mode, op) {
            (Mode::Checkpointed { resend }, Op::Ingest { west, .. }) => {
                connector.ingest(&w, *west, &request_of(op), resend).await;
                commits[usize::from(*west)] += 1;
            }
            (Mode::Checkpointed { resend }, Op::Delete { .. }) => {
                connector.ingest(&w, false, &request_of(op), resend).await;
                commits[0] += 1;
            }
            _ => apply(&w, op).await,
        }
    }
    drain_worker(&w).await;
    if matches!(mode, Mode::Checkpointed { .. }) {
        let cursors: Vec<(i64, String)> = sqlx::query_as(
            "SELECT c.seq, c.position FROM sync_cursors c \
             JOIN source_bindings b ON b.binding_id = c.binding_id ORDER BY b.binding_key",
        )
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
        let want: Vec<(i64, String)> = [(0, 0), (1, 1)]
            .iter()
            .map(|&(which, index)| {
                let seq = commits[which];
                (i64::try_from(seq).unwrap(), format!("commit-{index}-{seq}"))
            })
            .collect();
        assert_eq!(cursors, want, "one step per logical commit");
    }
    let generation = rebuild(&w).await;
    let projection = project(&w, generation).await;
    w.db.finish().await;
    projection
}

async fn run(ops: &[Op]) -> Projection {
    run_with(ops, Mode::Plain).await
}

/// The log, then the whole log again: the duplicates are not next to each other.
fn repeated(ops: &[Op]) -> Vec<Op> {
    ops.iter().chain(ops).cloned().collect()
}

fn names(ops: &[Op]) -> Vec<String> {
    ops.iter().map(|op| format!("{op:?}")).collect()
}

/// Five seeds, each a different order from the log and from each other.
fn seeded_orders(log: &[Op]) -> Vec<Vec<Op>> {
    let orders: Vec<Vec<Op>> = (1..=5_u64)
        .map(|n| permute(log, n.wrapping_mul(0x9E37_79B9_7F4A_7C15)))
        .collect();
    for (i, order) in orders.iter().enumerate() {
        assert_ne!(names(order), names(log), "seed {i} gives the log itself");
        assert!(
            orders[..i].iter().all(|other| names(other) != names(order)),
            "seed {i} repeats an earlier order"
        );
    }
    orders
}

fn assert_not_empty(projection: &Projection) {
    assert_eq!(projection.evidence.len(), 11);
    // Two of the revoked object, revisions 3 and 2 of the deleted one (5 is the recreate).
    assert_eq!(projection.revoked.len(), 4);
    assert_eq!(projection.deletes.len(), 1);
    assert_eq!(projection.relations.len(), 5);
    assert_eq!(
        projection.claims.len(),
        5,
        "only evidence with edges, and not the revoked ones"
    );
    assert!(projection.acl.iter().any(|row| row.2 == "confidential"));
    assert!(projection.answers.iter().any(|answer| {
        answer["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    }));
}

#[tokio::test]
async fn the_same_events_sent_twice_or_in_another_order_leave_the_same_state() {
    let log = log();
    let in_order = run(&log).await;
    // The projection is not empty: the comparisons below are about something.
    assert_not_empty(&in_order);

    same(
        &run(&twice(&log)).await,
        &in_order,
        "every event sent twice, next to each other",
    );
    same(
        &run(&repeated(&log)).await,
        &in_order,
        "the whole log again, after it",
    );
    for (seed, order) in seeded_orders(&log).iter().enumerate() {
        same(&run(order).await, &in_order, &format!("permutation {seed}"));
    }
}

#[tokio::test]
async fn the_same_events_with_checkpoints_leave_the_same_state_and_one_cursor_step_per_commit() {
    let log = log();
    let in_order = run(&log).await;
    for resend in [false, true] {
        let mode = Mode::Checkpointed { resend };
        same(
            &run_with(&log, mode).await,
            &in_order,
            &format!("in order, {mode:?}"),
        );
    }
    let resend = Mode::Checkpointed { resend: true };
    same(
        &run_with(&repeated(&log), resend).await,
        &in_order,
        "the log again, resending",
    );
    same(
        &run_with(&twice(&log), resend).await,
        &in_order,
        "each twice, resending",
    );
    for (seed, order) in seeded_orders(&log).iter().enumerate().take(3) {
        same(
            &run_with(order, resend).await,
            &in_order,
            &format!("permutation {seed}, resending"),
        );
    }
}

/// The precondition of the tests above is that the events of one identity and digest carry the
/// same claims. Without it, order matters: claim sets are versioned and the newest wins, so the
/// claims an evidence ends with are the last ones sent. This is on purpose, and this test keeps
/// the tests above from being read as a guarantee about input that breaks the precondition.
#[tokio::test]
async fn two_claim_lists_for_one_identity_are_order_dependent_on_purpose() {
    let one = issue(false, "1", "3", 'a', &[("1", "2")]);
    let other = issue(false, "1", "3", 'a', &[("1", "3")]);
    let forward = run(&[one.clone(), other.clone()]).await;
    let backward = run(&[other, one]).await;
    assert_eq!(
        forward.evidence, backward.evidence,
        "the evidence is the same"
    );
    assert_ne!(
        forward.claims, backward.claims,
        "the newest claim set differs"
    );
    assert_ne!(forward.relations, backward.relations, "so do the relations");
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

#[tokio::test]
async fn a_late_older_write_after_a_delete_stays_deleted_and_a_recreate_reads_in_any_order() {
    let gone = retrieved(issue(false, "20", "3", 'a', &[("20", "1")]), 300);
    let older = retrieved(issue(false, "20", "2", 'b', &[("20", "2")]), 400);
    let recreated = retrieved(issue(false, "20", "5", 'c', &[("20", "3")]), 100);
    let delete = Op::Delete {
        native_id: "20",
        observed: 200,
    };
    let events = vec![
        gone.clone(),
        gone,
        older,
        recreated,
        delete.clone(),
        delete.clone(),
    ];
    let mut orders = vec![
        events.clone(),
        // The delete first: every write is "late".
        std::iter::once(delete)
            .chain(events.iter().take(4).cloned())
            .collect(),
    ];
    orders
        .extend((1..=8_u64).map(|seed| permute(&events, seed.wrapping_mul(0x2545_F491_4F6C_DD1D))));
    let mut first = None;
    for (number, order) in orders.iter().enumerate() {
        let w = world().await;
        for op in order {
            apply(&w, op).await;
        }
        drain_worker(&w).await;
        let generation = rebuild(&w).await;
        let what = format!("order {number}");

        let rows: Vec<(String, bool, bool)> = sqlx::query_as(
            "SELECT e.revision, e.body IS NOT NULL, r.evidence_id IS NOT NULL FROM evidence e \
             LEFT JOIN revoked_evidence r ON r.evidence_id = e.evidence_id \
             WHERE e.native_id = '20' ORDER BY 1",
        )
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
        // Revisions 2 and 3 were read before the delete was seen: deleted, purged. 5 reads.
        assert_eq!(
            rows,
            [
                ("2".to_owned(), false, true),
                ("3".to_owned(), false, true),
                ("5".to_owned(), true, false)
            ],
            "{what}"
        );
        let answer = ask(&w, generation, &[("20", "2"), ("20", "3"), ("20", "5")]).await;
        let items = answer["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{what}: {answer}");
        assert_eq!(items[0]["evidence"]["object"]["revision"], "5", "{what}");
        let edges: Vec<String> = sqlx::query_scalar(
            "SELECT to_id FROM relations WHERE from_id = '20' AND generation = $1 ORDER BY 1",
        )
        .bind(generation)
        .fetch_all(&w.db.owner)
        .await
        .unwrap();
        assert_eq!(edges, ["3"], "{what}: only the recreate's edge");
        // Same whichever way it arrived.
        match &first {
            None => first = Some(answer),
            Some(want) => assert_eq!(&answer, want, "{what}"),
        }
        w.db.finish().await;
    }
}
