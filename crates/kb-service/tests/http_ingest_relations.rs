#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! Relation claims in `POST /v1/ingest`: written as candidates with the evidence, when the item is
//! new. Through the real router and a real database. The data is synthetic.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{ago, app, ingest_item, ingest_request, post, post_json};
use kb_contract::schema_tag::decode;
use kb_contract::{ErrorCode, ErrorResponse, IngestResponse, IngestStatus};
use kb_service::worker::{Outcome, run_once};
use serde_json::{Value, json};

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct World {
    db: TestDb,
    repository: i64,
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
    let token = db.connector("tenant-a", binding).await;
    World {
        db,
        repository,
        token,
    }
}

/// An item of a code object, so its claims name the object's revision.
fn code_item(native_id: &str, relations: Vec<Value>) -> Value {
    let mut item = ingest_item(native_id, &format!("content of {native_id}"));
    item["object"] = json!({"type": "file", "native_id": native_id, "revision": REV});
    item["relations"] = Value::Array(relations);
    item
}

fn claim(to: &str, line: u32) -> Value {
    json!({
        "from": {"kind": "symbol", "id": "OrderService.create"},
        "to": {"kind": "symbol", "id": to},
        "type": "calls",
        "location": {"path": "src/orders.rs", "line_start": line, "line_end": line + 1, "revision": REV},
        "resolution": "resolved",
        "confidence": 0.75
    })
}

async fn ingest(w: &World, items: &[Value]) -> (StatusCode, Value) {
    post_json(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&w.token),
        &ingest_request(items),
    )
    .await
}

async fn count(w: &World, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

/// Every table a write touches, so "nothing was written" is one comparison.
async fn footprint(w: &World) -> Vec<i64> {
    let mut sizes = Vec::new();
    for table in [
        "evidence",
        "acl_checks",
        "outbox",
        "evidence_basis",
        "revoked_evidence",
        "relation_candidates",
        "claim_sets",
    ] {
        sizes.push(count(w, table).await);
    }
    sizes
}

async fn candidates_of(w: &World, native_id: &str) -> Vec<(String, String, String, i32, i32, f64)> {
    sqlx::query_as(
        "SELECT c.to_id, c.rel_type, c.resolution, c.line_start, c.line_end, c.confidence \
         FROM relation_candidates c JOIN evidence e USING (evidence_id) \
         WHERE e.native_id = $1 ORDER BY c.line_start, c.to_id",
    )
    .bind(native_id)
    .fetch_all(&w.db.owner)
    .await
    .unwrap()
}

fn status_of(body: &Value) -> Vec<IngestStatus> {
    decode::<IngestResponse>(body)
        .unwrap()
        .items
        .iter()
        .map(|i| i.status)
        .collect()
}

fn error_code(body: &Value) -> ErrorCode {
    decode::<ErrorResponse>(body).unwrap().error.code
}

#[tokio::test]
async fn the_claims_of_a_new_item_are_stored_with_its_evidence_in_one_row_each() {
    let w = world().await;
    let item = code_item("src/a.rs", vec![claim("B.run", 10), claim("C.run", 20)]);
    let (status, body) = ingest(&w, &[item]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(status_of(&body), [IngestStatus::Created]);
    assert_eq!(
        candidates_of(&w, "src/a.rs").await,
        [
            (
                "B.run".into(),
                "calls".into(),
                "resolved".into(),
                10,
                11,
                0.75
            ),
            (
                "C.run".into(),
                "calls".into(),
                "resolved".into(),
                20,
                21,
                0.75
            ),
        ]
    );
    let row: (String, String, String, String, String, i64) = sqlx::query_as(
        "SELECT from_kind, from_id, to_kind, path, revision, repository_id FROM relation_candidates \
         ORDER BY line_start LIMIT 1",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "symbol".into(),
            "OrderService.create".into(),
            "symbol".into(),
            "src/orders.rs".into(),
            REV.into(),
            w.repository
        )
    );
    // Nothing reaches `relations`: a candidate is not a relation.
    assert_eq!(count(&w, "relations").await, 0);
    w.db.finish().await;
}

/// `(target, path, line_start, line_end, revision)` of a candidate; the last four are NULL without a location.
type Located = (
    String,
    Option<String>,
    Option<i32>,
    Option<i32>,
    Option<String>,
);

/// An item of an issue: not a code object, so its claims may have no location.
fn issue_item(native_id: &str, relations: Vec<Value>) -> Value {
    let mut item = ingest_item(native_id, &format!("content of {native_id}"));
    item["relations"] = Value::Array(relations);
    item
}

fn unlocated(to: &str) -> Value {
    let mut c = claim(to, 1);
    c.as_object_mut().unwrap().remove("location");
    c
}

#[tokio::test]
async fn a_claim_about_a_non_code_object_is_stored_without_a_location() {
    let w = world().await;
    let located = claim("C.run", 7);
    let (status, body) = ingest(
        &w,
        &[issue_item(
            "42",
            vec![unlocated("B.run"), located, unlocated("B.run")],
        )],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows: Vec<Located> = sqlx::query_as(
        "SELECT to_id, path, line_start, line_end, revision FROM relation_candidates \
             ORDER BY to_id",
    )
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            ("B.run".into(), None, None, None, None),
            (
                "C.run".into(),
                Some("src/orders.rs".into()),
                Some(7),
                Some(8),
                Some(REV.into())
            ),
        ]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn an_item_that_conflicts_is_named_by_its_position_in_the_409() {
    let w = world().await;
    ingest(&w, &[issue_item("2", vec![])]).await;
    let mut changed = issue_item("2", vec![]);
    changed["content_digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    let before = footprint(&w).await;
    let batch = [issue_item("1", vec![]), issue_item("3", vec![]), changed];
    let (status, body) = ingest(&w, &batch).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let error = decode::<ErrorResponse>(&body).unwrap().error;
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(error.item, Some(2));
    // A fixed message: nothing of the item is repeated.
    assert_eq!(
        error.message.as_str(),
        "an item conflicts with stored evidence; nothing was written"
    );
    assert_eq!(footprint(&w).await, before);
    w.db.finish().await;
}

#[tokio::test]
async fn an_item_without_claims_or_with_an_empty_list_stores_no_candidates() {
    let w = world().await;
    let (status, _) = ingest(
        &w,
        &[ingest_item("1", "plain"), code_item("src/empty.rs", vec![])],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count(&w, "relation_candidates").await, 0);
    assert_eq!(count(&w, "evidence").await, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_claim_twice_in_an_item_is_one_candidate() {
    let w = world().await;
    let item = code_item(
        "src/a.rs",
        vec![claim("B.run", 10), claim("B.run", 10), claim("B.run", 11)],
    );
    let (status, _) = ingest(&w, &[item]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(candidates_of(&w, "src/a.rs").await.len(), 2);
    // Claims that differ only in confidence are two claims, not one.
    let mut other = claim("B.run", 30);
    other["confidence"] = json!(0.25);
    let (status, _) = ingest(
        &w,
        &[code_item("src/b.rs", vec![claim("B.run", 30), other])],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(candidates_of(&w, "src/b.rs").await.len(), 2);
    w.db.finish().await;
}

#[tokio::test]
async fn sending_an_unchanged_item_again_with_the_same_claims_writes_nothing_new() {
    let w = world().await;
    let item = code_item("src/a.rs", vec![claim("B.run", 10), claim("C.run", 20)]);
    ingest(&w, std::slice::from_ref(&item)).await;
    let before = footprint(&w).await;
    // Same set in another order, with a duplicate.
    let again = code_item(
        "src/a.rs",
        vec![claim("C.run", 20), claim("B.run", 10), claim("C.run", 20)],
    );
    let (status, body) = ingest(&w, &[again]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(status_of(&body), [IngestStatus::Unchanged]);
    let after = footprint(&w).await;
    // Only the permission check is new, as for any unchanged item.
    assert_eq!(
        after
            .iter()
            .zip(&before)
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>(),
        [0, 1, 0, 0, 0, 0, 0]
    );
    w.db.finish().await;
}

/// `(claim set, targets)` for each set of the evidence, oldest first. The sets are the rows of
/// `claim_sets`, so an empty set shows with no targets.
async fn sets_of(w: &World, native_id: &str) -> Vec<(i32, Vec<String>)> {
    let rows: Vec<(i32, Option<String>)> = sqlx::query_as(
        "SELECT s.claim_set, c.to_id || ':' || coalesce(c.line_start::text, '') \
         FROM claim_sets s JOIN evidence e USING (evidence_id) \
         LEFT JOIN relation_candidates c ON c.evidence_id = s.evidence_id AND c.claim_set = s.claim_set \
         WHERE e.native_id = $1 ORDER BY s.claim_set, c.to_id, c.line_start",
    )
    .bind(native_id)
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    let mut sets: Vec<(i32, Vec<String>)> = Vec::new();
    for (number, target) in rows {
        if sets.last().is_none_or(|(n, _)| *n != number) {
            sets.push((number, Vec::new()));
        }
        if let (Some(target), Some(last)) = (target, sets.last_mut()) {
            last.1.push(target);
        }
    }
    sets
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[tokio::test]
async fn a_changed_claim_set_of_an_unchanged_item_is_appended_as_the_newest() {
    let w = world().await;
    let (_, body) = ingest(
        &w,
        &[code_item(
            "src/a.rs",
            vec![claim("B.run", 10), claim("C.run", 20)],
        )],
    )
    .await;
    assert_eq!(status_of(&body), [IngestStatus::Created]);
    assert_eq!(
        sets_of(&w, "src/a.rs").await,
        [(1, names(&["B.run:10", "C.run:20"]))]
    );

    let mut other_confidence = claim("B.run", 10);
    other_confidence["confidence"] = json!(0.76);
    let versions: [(&str, Vec<Value>, i32); 5] = [
        (
            "an extra claim",
            vec![claim("B.run", 10), claim("C.run", 20), claim("D.run", 30)],
            2,
        ),
        // Back to the first set: the newest differs from it, so it is a new version.
        (
            "the first set again",
            vec![claim("C.run", 20), claim("B.run", 10)],
            3,
        ),
        (
            "another confidence",
            vec![other_confidence, claim("C.run", 20)],
            4,
        ),
        ("none", vec![], 5),
        ("a claim again", vec![claim("E.run", 1)], 6),
    ];
    for (what, relations, number) in versions {
        // A new item first in the batch is written with it: nothing conflicts.
        let batch = [
            code_item(&format!("src/new{number}.rs"), vec![claim("N.run", 1)]),
            code_item("src/a.rs", relations),
        ];
        let (status, body) = ingest(&w, &batch).await;
        assert_eq!(status, StatusCode::OK, "{what}: {body}");
        assert_eq!(
            status_of(&body),
            [IngestStatus::Created, IngestStatus::Unchanged],
            "{what}"
        );
        let sets = sets_of(&w, "src/a.rs").await;
        assert_eq!(sets.last().map(|s| s.0), Some(number), "{what}");
        assert_eq!(sets.len(), usize::try_from(number).unwrap(), "{what}");
    }
    // Every older set is still there, and an empty one is a set of its own.
    let sets = sets_of(&w, "src/a.rs").await;
    assert_eq!(
        sets,
        [
            (1, names(&["B.run:10", "C.run:20"])),
            (2, names(&["B.run:10", "C.run:20", "D.run:30"])),
            (3, names(&["B.run:10", "C.run:20"])),
            (4, names(&["B.run:10", "C.run:20"])),
            (5, vec![]),
            (6, names(&["E.run:1"])),
        ]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn the_same_claim_set_as_the_newest_writes_no_new_set() {
    let w = world().await;
    ingest(
        &w,
        &[code_item(
            "src/a.rs",
            vec![claim("B.run", 10), claim("C.run", 20)],
        )],
    )
    .await;
    ingest(&w, &[code_item("src/a.rs", vec![claim("D.run", 30)])]).await;
    let before = footprint(&w).await;
    for relations in [
        vec![claim("D.run", 30)],
        vec![claim("D.run", 30), claim("D.run", 30)],
    ] {
        let (status, body) = ingest(&w, &[code_item("src/a.rs", relations)]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(status_of(&body), [IngestStatus::Unchanged]);
    }
    let after = footprint(&w).await;
    // Only the permission checks, one per resend.
    assert_eq!(
        after
            .iter()
            .zip(&before)
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>(),
        [0, 2, 0, 0, 0, 0, 0]
    );
    // An empty newest set is also matched by an item that leaves the field out.
    ingest(&w, &[code_item("src/a.rs", vec![])]).await;
    let before = footprint(&w).await;
    let mut omitted = code_item("src/a.rs", vec![]);
    omitted.as_object_mut().unwrap().remove("relations");
    ingest(&w, &[omitted, code_item("src/a.rs", vec![])]).await;
    let after = footprint(&w).await;
    assert_eq!(
        after
            .iter()
            .zip(&before)
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>(),
        [0, 2, 0, 0, 0, 0, 0]
    );
    w.db.finish().await;
}

/// The `method` of every stored candidate, oldest set first.
async fn methods(w: &World) -> Vec<Option<String>> {
    sqlx::query_scalar("SELECT method FROM relation_candidates ORDER BY claim_set")
        .fetch_all(&w.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_method_of_a_claim_is_stored_and_a_change_of_method_alone_is_a_new_set() {
    let w = world().await;
    let with_method = |method: &str| {
        let mut c = claim("B.run", 10);
        c["method"] = json!(method);
        c
    };
    let (status, body) = ingest(&w, &[code_item("src/a.rs", vec![with_method("text")])]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(methods(&w).await, [Some("text".to_owned())]);
    // The same claim again writes nothing.
    ingest(&w, &[code_item("src/a.rs", vec![with_method("text")])]).await;
    assert_eq!(methods(&w).await.len(), 1);
    // Only the method differs: the claims changed, so it is the next set.
    ingest(&w, &[code_item("src/a.rs", vec![with_method("indexer:x")])]).await;
    assert_eq!(
        methods(&w).await,
        [Some("text".to_owned()), Some("indexer:x".to_owned())]
    );
    // A claim without a method is stored with none.
    ingest(&w, &[code_item("src/a.rs", vec![claim("B.run", 10)])]).await;
    assert_eq!(methods(&w).await.last(), Some(&None));
    // A method the contract refuses is a 400 and writes nothing.
    let before = footprint(&w).await;
    let (status, _) = ingest(
        &w,
        &[code_item("src/a.rs", vec![with_method("Bad Method")])],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(footprint(&w).await, before);
    w.db.finish().await;
}

#[tokio::test]
async fn an_item_stored_without_claims_gets_its_first_set_when_they_arrive() {
    let w = world().await;
    ingest(
        &w,
        &[code_item("src/a.rs", vec![]), issue_item("7", vec![])],
    )
    .await;
    assert_eq!(count(&w, "claim_sets").await, 0);
    let (status, body) = ingest(
        &w,
        &[
            code_item("src/a.rs", vec![claim("B.run", 10)]),
            issue_item("7", vec![unlocated("X")]),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        status_of(&body),
        [IngestStatus::Unchanged, IngestStatus::Unchanged]
    );
    assert_eq!(sets_of(&w, "src/a.rs").await, [(1, names(&["B.run:10"]))]);
    assert_eq!(sets_of(&w, "7").await, [(1, names(&["X:"]))]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_changed_digest_is_still_a_conflict_whatever_the_claims() {
    let w = world().await;
    ingest(&w, &[code_item("src/a.rs", vec![claim("B.run", 10)])]).await;
    let before = footprint(&w).await;
    let mut changed = code_item("src/a.rs", vec![claim("Z.run", 99)]);
    changed["content_digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    let (status, body) = ingest(&w, &[changed]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(footprint(&w).await, before);
    w.db.finish().await;
}

#[tokio::test]
async fn concurrent_resends_with_different_claim_sets_take_distinct_numbers() {
    let w = world().await;
    ingest(&w, &[code_item("src/a.rs", vec![claim("B.run", 1)])]).await;
    let requests: Vec<Value> = (2..=9)
        .map(|n| ingest_request(&[code_item("src/a.rs", vec![claim("B.run", n)])]))
        .collect();
    for (status, body) in send_at_once(&w, requests).await {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(status_of(&body), [IngestStatus::Unchanged]);
    }
    let numbers: Vec<i32> = sets_of(&w, "src/a.rs")
        .await
        .into_iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(numbers, (1..=9).collect::<Vec<_>>());
    // Eight resends of one new set add exactly one.
    let same = ingest_request(&[code_item("src/a.rs", vec![claim("Q.run", 5)])]);
    for (status, body) in send_at_once(&w, vec![same; 8]).await {
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(sets_of(&w, "src/a.rs").await.len(), 10);
    w.db.finish().await;
}

/// Sends the requests at the same time, each on its own task, and returns the answers in order.
async fn send_at_once(w: &World, requests: Vec<Value>) -> Vec<(StatusCode, Value)> {
    let router = app(&w.db, 5000);
    let handles: Vec<_> = requests
        .into_iter()
        .map(|request| {
            let (router, token) = (router.clone(), w.token.clone());
            tokio::spawn(
                async move { post_json(&router, "/v1/ingest", Some(&token), &request).await },
            )
        })
        .collect();
    let mut answers = Vec::new();
    for handle in handles {
        answers.push(handle.await.unwrap());
    }
    answers
}

async fn revoke_object(w: &World, native_id: &str) {
    let policy = w.db.policy("tenant-a", w.repository).await;
    let (status, body) = post_json(
        &app(&w.db, 5000),
        "/v1/revoke",
        Some(&policy),
        &json!({
            "schema": "revoke-request/v1", "target": "object", "binding": "tracker-east",
            "object": {"type": "file", "native_id": native_id, "revision": REV},
            "reason": "owner request (synthetic)", "effective_at": ago(5)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn evidence_revoked_when_it_is_written_keeps_no_candidates() {
    let w = world().await;
    // Revoke first (the object is known to the revocation ledger, not yet to the evidence table).
    ingest(&w, &[code_item("src/gone.rs", vec![])]).await;
    revoke_object(&w, "src/gone.rs").await;
    // A later revision of the same object is written revoked at once (see revoke_if_covered).
    let mut later = code_item("src/gone.rs", vec![claim("B.run", 10)]);
    later["object"]["revision"] = json!("b".repeat(40));
    later["relations"][0]["location"]["revision"] = json!("b".repeat(40));
    let (status, body) = ingest(&w, &[later.clone()]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(status_of(&body), [IngestStatus::Created]);
    assert_eq!(count(&w, "revoked_evidence").await, 2);
    assert_eq!(count(&w, "relation_candidates").await, 0);
    assert_eq!(count(&w, "claim_sets").await, 0);
    // Sending it again with other claims is answered `Unchanged` and stores no set: revoked
    // evidence has no visible candidates.
    let mut again = later;
    let mut other = claim("C.run", 20);
    other["location"]["revision"] = json!("b".repeat(40));
    again["relations"] = json!([other]);
    let (status, body) = ingest(&w, &[again]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(status_of(&body), [IngestStatus::Unchanged]);
    assert_eq!(count(&w, "relation_candidates").await, 0);
    assert_eq!(count(&w, "claim_sets").await, 0);
    w.db.finish().await;
}

#[tokio::test]
async fn a_claim_the_database_cannot_hold_is_refused_whether_or_not_the_evidence_is_revoked() {
    let w = world().await;
    ingest(&w, &[code_item("src/gone.rs", vec![])]).await;
    revoke_object(&w, "src/gone.rs").await;
    let before = footprint(&w).await;
    // A line number over what a 32 bit column holds: the contract allows it, the service does not.
    let huge = |native_id: &str, revision: &str| {
        let mut item = code_item(native_id, vec![claim("B.run", 1)]);
        item["object"]["revision"] = json!(revision);
        item["relations"][0]["location"]["revision"] = json!(revision);
        item["relations"][0]["location"]["line_start"] = json!(2_147_483_648_u64);
        item["relations"][0]["location"]["line_end"] = json!(2_147_483_649_u64);
        item
    };
    // This one would be revoked as it is written (same object, later revision); this one would not.
    for (what, item) in [
        ("revoked at write", huge("src/gone.rs", &"b".repeat(40))),
        ("not revoked", huge("src/live.rs", &"c".repeat(40))),
    ] {
        let (status, body) = ingest(&w, &[item]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {body}");
        assert_eq!(error_code(&body), ErrorCode::InvalidRequest, "{what}");
        assert_eq!(footprint(&w).await, before, "{what}");
    }
    // The largest line the column holds is fine.
    let mut at_limit = huge("src/live.rs", &"c".repeat(40));
    at_limit["relations"][0]["location"]["line_start"] = json!(2_147_483_647_u64);
    at_limit["relations"][0]["location"]["line_end"] = json!(2_147_483_647_u64);
    let (status, body) = ingest(&w, &[at_limit]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    w.db.finish().await;
}

#[tokio::test]
async fn revoking_evidence_hides_its_candidates_from_a_resend_and_the_purge_deletes_them() {
    let w = world().await;
    ingest(
        &w,
        &[
            code_item("src/gone.rs", vec![claim("B.run", 10), claim("C.run", 20)]),
            code_item("src/kept.rs", vec![claim("B.run", 10)]),
        ],
    )
    .await;
    assert_eq!(count(&w, "relation_candidates").await, 3);
    revoke_object(&w, "src/gone.rs").await;
    // Rows are still there until the worker purges, but a resend adds no set to revoked evidence.
    assert_eq!(count(&w, "relation_candidates").await, 3);
    let (status, body) = ingest(&w, &[code_item("src/gone.rs", vec![claim("Z.run", 1)])]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(status_of(&body), [IngestStatus::Unchanged]);
    assert_eq!(count(&w, "relation_candidates").await, 3);
    assert_eq!(sets_of(&w, "src/gone.rs").await.len(), 1);

    // The queue holds two index jobs and the purge; run all of them.
    let mut done = 0;
    while run_once(&w.db.worker).await.unwrap() == Outcome::Done {
        done += 1;
    }
    assert_eq!(done, 3);
    assert!(candidates_of(&w, "src/gone.rs").await.is_empty());
    assert!(sets_of(&w, "src/gone.rs").await.is_empty());
    assert_eq!(candidates_of(&w, "src/kept.rs").await.len(), 1);
    assert_eq!(sets_of(&w, "src/kept.rs").await.len(), 1);
    assert_eq!(count(&w, "evidence").await, 2);
    w.db.finish().await;
}

#[tokio::test]
async fn a_target_in_another_repository_is_stored_as_text_and_matched_to_nothing() {
    let w = world().await;
    let other_repository =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-99")
            .await;
    let other_binding =
        w.db.binding(
            other_repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    let other_token = w.db.connector("tenant-b", other_binding).await;
    let (status, _) = post_json(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&other_token),
        &ingest_request(&[code_item("src/b.rs", vec![claim("Secret.node", 1)])]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let foreign_id: String =
        sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE repository_id = $1")
            .bind(other_repository)
            .fetch_one(&w.db.owner)
            .await
            .unwrap();

    // Repository A points at B's node name and at B's evidence ID.
    let item = code_item(
        "src/a.rs",
        vec![
            claim("Secret.node", 5),
            claim(&foreign_id, 6),
            claim("repo-99/Secret.node", 7),
        ],
    );
    let (status, body) = ingest(&w, &[item]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let per_repository: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT repository_id, count(*) FROM relation_candidates GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(
        per_repository,
        [(w.repository, 3), (other_repository, 1)]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
    // Every candidate cites evidence of its own repository.
    let crossed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM relation_candidates c JOIN evidence e USING (evidence_id) \
         WHERE e.repository_id <> c.repository_id",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap();
    assert_eq!(crossed, 0);
    // B's own candidates did not change.
    let b: Vec<String> =
        sqlx::query_scalar("SELECT to_id FROM relation_candidates WHERE repository_id = $1")
            .bind(other_repository)
            .fetch_all(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(b, ["Secret.node"]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_request_over_eight_mebibytes_of_claims_is_refused_with_413_and_writes_nothing() {
    let w = world().await;
    // 100 items of 1000 claims is far over the 8 MiB body limit.
    let claims: Vec<Value> = (1..=1000).map(|n| claim("Some.target", n)).collect();
    let items: Vec<Value> = (0..100)
        .map(|n| code_item(&format!("src/{n}.rs"), claims.clone()))
        .collect();
    let body = serde_json::to_vec(&ingest_request(&items)).unwrap();
    assert!(body.len() > 8 * 1024 * 1024, "{} bytes", body.len());
    let (status, bytes) = post(&app(&w.db, 5000), "/v1/ingest", Some(&w.token), body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error_code(&error), ErrorCode::PayloadTooLarge);
    assert_eq!(footprint(&w).await, [0; 7]);
    w.db.finish().await;
}

#[tokio::test]
async fn many_candidates_in_one_request_are_all_stored() {
    let w = world().await;
    // 20 items of 1000 claims is about 7 MiB: under the limit, and 20 000 rows.
    let claims: Vec<Value> = (1..=1000).map(|n| claim("Some.target", n)).collect();
    let items: Vec<Value> = (0..20)
        .map(|n| code_item(&format!("src/{n}.rs"), claims.clone()))
        .collect();
    let body = serde_json::to_vec(&ingest_request(&items)).unwrap();
    assert!(body.len() < 8 * 1024 * 1024, "{} bytes", body.len());
    let (status, bytes) = post(&app(&w.db, 5000), "/v1/ingest", Some(&w.token), body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(count(&w, "relation_candidates").await, 20_000);
    w.db.finish().await;
}

#[tokio::test]
async fn a_string_with_a_nul_character_is_a_400_and_writes_nothing() {
    let w = world().await;
    let base = code_item("src/a.rs", vec![claim("B.run", 10)]);
    let pointers = [
        "/relations/0/from/kind",
        "/relations/0/from/id",
        "/relations/0/to/kind",
        "/relations/0/to/id",
        "/relations/0/type",
        "/relations/0/location/path",
        "/content",
        "/binding",
        "/acl_version",
        "/object/native_id",
        "/object/type",
        "/retention/policy",
        "/source/provider",
    ];
    for pointer in pointers {
        let mut item = base.clone();
        *item.pointer_mut(pointer).unwrap() = json!("before\u{0}after");
        let (status, body) = ingest(&w, &[item]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{pointer}: {body}");
        assert_eq!(error_code(&body), ErrorCode::InvalidRequest, "{pointer}");
        assert_eq!(footprint(&w).await, [0; 7], "{pointer} wrote something");
    }
    // The NUL in the second item stops the batch.
    let mut second = base.clone();
    second["relations"][0]["to"]["id"] = json!("x\u{0}");
    second["object"]["native_id"] = json!("src/b.rs");
    let (status, _) = ingest(&w, &[code_item("src/ok.rs", vec![]), second]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(footprint(&w).await, [0; 7]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_nul_character_in_any_other_field_of_an_item_is_a_400_and_writes_nothing() {
    let w = world().await;
    // An issue, so the revision is free text and only the NUL check can refuse it.
    let mut base = issue_item("42", vec![unlocated("B.run")]);
    base["object"]["fragment"] = json!("part");
    base["derivation"] = json!({
        "basis": [], "generator": {"name": "gen", "version": "1"}, "generation": 0
    });
    let (status, body) = ingest(&w, std::slice::from_ref(&base)).await;
    assert_eq!(status, StatusCode::OK, "the base item is valid: {body}");
    let pointers = [
        "/object/revision",
        "/object/fragment",
        "/source/instance",
        "/derivation/generator/name",
        "/derivation/generator/version",
        "/relations/0/from/kind",
    ];
    let before = footprint(&w).await;
    for pointer in pointers {
        let mut item = base.clone();
        item["object"]["native_id"] = json!("43");
        *item.pointer_mut(pointer).unwrap() = json!("a\u{0}b");
        let (status, body) = ingest(&w, &[item]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{pointer}: {body}");
        assert_eq!(error_code(&body), ErrorCode::InvalidRequest, "{pointer}");
        assert_eq!(footprint(&w).await, before, "{pointer} wrote something");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn claims_that_break_a_contract_rule_are_a_400_and_write_nothing() {
    let w = world().await;
    let base = code_item("src/a.rs", vec![claim("B.run", 10)]);
    let mut too_many = base.clone();
    too_many["relations"] = Value::Array(vec![claim("B.run", 10); 1001]);
    let mut wrong_revision = base.clone();
    wrong_revision["relations"][0]["location"]["revision"] = json!("b".repeat(40));
    let mut backwards = base.clone();
    backwards["relations"][0]["location"]["line_end"] = json!(5);
    let mut confidence = base.clone();
    confidence["relations"][0]["confidence"] = json!(1.5);
    let mut unknown = base.clone();
    unknown["relations"][0]["resolution"] = json!("guess");
    let mut empty = base.clone();
    empty["relations"][0]["to"]["id"] = json!("");
    let mut null = base.clone();
    null["relations"] = Value::Null;
    let mut no_location = base.clone();
    no_location["relations"][0]
        .as_object_mut()
        .unwrap()
        .remove("location");
    // A line number the database column (a 32 bit integer) can not hold.
    let mut huge = base.clone();
    huge["relations"][0]["location"]["line_start"] = json!(2_147_483_648_u64);
    huge["relations"][0]["location"]["line_end"] = json!(2_147_483_649_u64);
    for (what, item) in [
        ("1001 claims", too_many),
        ("another revision", wrong_revision),
        ("line_end before line_start", backwards),
        ("confidence 1.5", confidence),
        ("unknown resolution", unknown),
        ("empty target", empty),
        ("null", null),
        ("a code claim without a location", no_location),
        ("line over i32", huge),
    ] {
        let (status, body) = ingest(&w, &[item]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {body}");
        assert_eq!(footprint(&w).await, [0; 7], "{what} wrote something");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn a_reader_cannot_write_claims() {
    let w = world().await;
    let reader =
        w.db.reader("tenant-a", w.repository, &["review"], &["self"])
            .await;
    let (status, _) = post_json(
        &app(&w.db, 5000),
        "/v1/ingest",
        Some(&reader),
        &ingest_request(&[code_item("src/a.rs", vec![claim("B.run", 1)])]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(footprint(&w).await, [0; 7]);
    w.db.finish().await;
}

#[tokio::test]
async fn two_requests_with_the_same_new_item_store_its_candidates_once() {
    let w = world().await;
    let item = code_item("src/a.rs", (1..=200).map(|n| claim("B.run", n)).collect());
    let router = app(&w.db, 5000);
    let request = ingest_request(std::slice::from_ref(&item));
    let send = || post_json(&router, "/v1/ingest", Some(&w.token), &request);
    let ((first, a), (second, b)) = tokio::join!(send(), send());
    assert_eq!((first, second), (StatusCode::OK, StatusCode::OK), "{a} {b}");
    let mut statuses = [status_of(&a), status_of(&b)].concat();
    statuses.sort_by_key(|s| *s == IngestStatus::Unchanged);
    assert_eq!(statuses, [IngestStatus::Created, IngestStatus::Unchanged]);
    assert_eq!(count(&w, "relation_candidates").await, 200);
    w.db.finish().await;
}
