#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The sharing rule exists twice: `share::shareable` in Rust, and the SQL predicate that bounds the
//! edge evidence read for a query. They must never disagree, so this runs every combination of the
//! inputs through both.

mod common;
use common::TestDb;
use kb_contract::Recipient;
use kb_service::db::query::shareable_in_sql;
use kb_service::share::shareable;
use serde_json::json;

fn recipient(kind: &str, region: Option<&str>) -> Recipient {
    match region {
        Some(region) => serde_json::from_value(json!({"type": kind, "region": region})),
        None => serde_json::from_value(json!({"type": kind})),
    }
    .unwrap()
}

fn recipient_sets() -> Vec<Vec<Recipient>> {
    vec![
        vec![],
        vec![recipient("person", None)],
        vec![recipient("person", None), recipient("person", None)],
        vec![recipient("person", Some("r1"))],
        vec![recipient("model", Some("r1"))],
        vec![recipient("model", Some("r2"))],
        vec![recipient("model", Some("elsewhere"))],
        vec![recipient("model", None)],
        vec![recipient("service", Some("r1"))],
        vec![recipient("service", None)],
        vec![
            recipient("model", Some("r1")),
            recipient("model", Some("r2")),
        ],
        vec![
            recipient("model", Some("r1")),
            recipient("model", Some("r1")),
        ],
        vec![recipient("person", None), recipient("model", Some("r1"))],
        vec![recipient("person", None), recipient("model", None)],
        vec![recipient("model", None), recipient("model", Some("r1"))],
    ]
}

#[tokio::test]
async fn the_sql_predicate_and_share_shareable_agree_for_every_combination() {
    let db = TestDb::migrated().await;
    let mut conn = db.api.acquire().await.unwrap();
    let sensitivities = [
        "public",
        "internal",
        "confidential",
        "restricted",
        "unknown",
        "Public",
        "secret",
        "",
    ];
    let region_lists: [&[&str]; 5] = [&[], &["r1"], &["r2"], &["r1", "r2"], &["r1", "r1", "r3"]];
    let sets = recipient_sets();
    let mut checked = 0_usize;
    let mut shared = 0_usize;
    for sensitivity in sensitivities {
        for external_model in [false, true] {
            for regions in region_lists {
                let regions: Vec<String> = regions.iter().map(|r| (*r).to_owned()).collect();
                for recipients in &sets {
                    let expected = shareable(sensitivity, external_model, &regions, recipients);
                    let actual = shareable_in_sql(
                        &mut conn,
                        sensitivity,
                        external_model,
                        &regions,
                        recipients,
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        actual, expected,
                        "{sensitivity:?} external_model={external_model} regions={regions:?} recipients={recipients:?}"
                    );
                    checked += 1;
                    shared += usize::from(expected);
                }
            }
        }
    }
    // Guard against a vacuous run: both outcomes occur.
    assert_eq!(checked, 8 * 2 * 5 * sets.len());
    assert!(shared > 0 && shared < checked);
    drop(conn);
    db.finish().await;
}
