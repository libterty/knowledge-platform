#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The acceptance flow of the issue: one repository serves a review-shaped request and an
//! onboarding-shaped request, neither of which carries pull request fields. The requests are the
//! contract's own examples, changed only where a field belongs to a later phase.

mod common;
use axum::http::StatusCode;
use common::TestDb;
use common::http::{app, ingest_item, ingest_request, post_json};
use kb_contract::QueryResponse;
use kb_contract::schema_tag::decode;
use serde_json::{Value, json};

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn example(name: &str) -> Value {
    let path = format!(
        "{}/../../contracts/v1/examples/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn item_of(binding: &str, object: Value, content: &str) -> Value {
    let mut item = ingest_item("x", content);
    item["binding"] = json!(binding);
    item["source"]["instance"] = json!(format!("{binding}.example.invalid"));
    item["locator"] = json!(format!("https://{binding}.example.invalid/o"));
    item["object"] = object;
    item
}

#[tokio::test]
async fn the_same_evidence_answers_a_review_request_and_an_onboarding_request() {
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
    sqlx::query(
        "UPDATE source_bindings SET purposes = '{review,onboarding}' WHERE binding_id = $1",
    )
    .bind(binding)
    .execute(&db.owner)
    .await
    .unwrap();
    // The reader may use a third purpose the binding does not serve.
    let reader = db
        .reader(
            "tenant-a",
            repository,
            &["review", "onboarding", "marketing"],
            &["self"],
        )
        .await;
    let router = app(&db, 5000);
    // One piece of evidence: a symbol that the review asks for by name and the onboarding finds by text.
    let item = item_of(
        "tracker-east",
        json!({"type": "symbol", "native_id": "OrderCreated.orderId", "revision": REVISION}),
        "How are orders created? An OrderService creates them and orderId is a string.",
    );
    let token = db.connector("tenant-a", binding).await;
    let (status, body) = post_json(
        &router,
        "/v1/ingest",
        Some(&token),
        &ingest_request(&[item]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    while kb_service::worker::run_once(&db.worker).await.unwrap()
        != kb_service::worker::Outcome::Idle
    {}

    // Review-shaped: the example, without the snapshot, revision and deadline of later phases.
    let mut review_request = example("query-request.review.json");
    for field in ["snapshot", "revision", "as_of", "deadline_ms"] {
        review_request.as_object_mut().unwrap().remove(field);
    }
    review_request["extra_field_of_a_later_minor_version"] = json!({"ignored": true});
    let (status, body) = post_json(&router, "/v1/query", Some(&reader), &review_request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    assert_eq!(response.items.len(), 1);
    let review_item = response.items.first().unwrap();
    assert_eq!(
        review_item.evidence.object.native_id.as_str(),
        "OrderCreated.orderId"
    );
    // The example declares a model as recipient, and the binding allows no external model.
    assert_eq!(review_item.excerpt, None);
    assert_eq!(
        review_item.excerpt_withheld.as_ref().map(|w| w.as_str()),
        Some("recipient")
    );

    // Onboarding-shaped: the example as it is, and it reads the same evidence.
    let (status, body) = post_json(
        &router,
        "/v1/query",
        Some(&reader),
        &example("query-request.onboarding.json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    assert_eq!(response.items.len(), 1);
    let onboarding_item = response.items.first().unwrap();
    assert_eq!(
        onboarding_item.evidence.evidence_id,
        review_item.evidence.evidence_id
    );
    // The example names no recipient, so it gets the locator and no excerpt.
    assert_eq!(onboarding_item.excerpt, None);
    assert_eq!(
        onboarding_item
            .excerpt_withheld
            .as_ref()
            .map(|w| w.as_str()),
        Some("recipient")
    );

    // Declaring a person as the only recipient makes the excerpt available.
    let mut declared = example("query-request.onboarding.json");
    declared["recipients"] = json!([{"type": "person"}]);
    let (status, body) = post_json(&router, "/v1/query", Some(&reader), &declared).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    assert!(response.complete, "{body}");
    let item = response.items.first().unwrap();
    assert_eq!(item.evidence.evidence_id, review_item.evidence.evidence_id);
    assert!(item.excerpt.as_deref().unwrap().contains("OrderService"));

    // A purpose the binding does not list sees nothing, and no gap says why.
    let mut other = example("query-request.onboarding.json");
    other["purpose"] = json!("marketing");
    let (status, body) = post_json(&router, "/v1/query", Some(&reader), &other).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: QueryResponse = decode(&body).unwrap();
    assert!(response.items.is_empty() && response.gaps.is_empty() && response.complete);

    // A future major version of the request is refused as such.
    let mut v2 = example("query-request.onboarding.json");
    v2["schema"] = json!("query-request/v2");
    let (status, body) = post_json(&router, "/v1/query", Some(&reader), &v2).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "unsupported_schema_version");
    db.finish().await;
}
