#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A permission re-check is a new `acl_checks` row. It can keep evidence visible and it can tighten
//! what a reader may see. It can never loosen it.

mod common;
use common::TestDb;
use kb_contract::{IngestItem, NonEmpty, RepoRef, Timestamp};
use kb_service::TenantScope;
use kb_service::db::evidence::{EvidenceRow, WriteError, WriteOutcome, write_evidence};
use kb_service::db::query::{Filter, GAP_PERMISSION_UNVERIFIED, Window, find};
use serde_json::{Value, json};
use time::OffsetDateTime;

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The binding allows a permission check to be this old.
const MAX_AGE: i64 = 3600;
/// Seconds after `base` at which every query in this file runs.
const NOW: i64 = 5000;
/// The database clock is this many seconds after `base` when the test begins. A permission check
/// may not be dated in the future, so every check of these tests sits before it.
const DB_NOW: i64 = 4900;

struct World {
    db: TestDb,
    scope: TenantScope,
    binding: i64,
    /// `DB_NOW` seconds before the database clock, in whole seconds, when the test began. Evidence
    /// is stamped with the database clock, so every time in a test is placed relative to it.
    base: i64,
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
            MAX_AGE as i32,
        )
        .await;
    let now: i64 = sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint")
        .fetch_one(&db.owner)
        .await
        .unwrap();
    let base = now - DB_NOW;
    World {
        db,
        scope: TenantScope::for_tests("tenant-a"),
        binding,
        base,
    }
}

fn at(base: i64, seconds: i64) -> Value {
    json!(Timestamp::from_unix(base + seconds))
}

/// What one ingest call sends about permissions. Times are seconds after `base`.
struct Check {
    acl_version: &'static str,
    checked_at: i64,
    sensitivity: &'static str,
    valid_to: Option<i64>,
    expires_at: Option<i64>,
}

fn check(acl_version: &'static str, checked_at: i64) -> Check {
    Check {
        acl_version,
        checked_at,
        sensitivity: "internal",
        valid_to: None,
        expires_at: None,
    }
}

fn item(base: i64, digest: &str, c: &Check) -> IngestItem {
    let mut value = json!({
        "binding": "tracker-east",
        "source": {"provider": "tracker", "instance": "tracker-east.example.invalid"},
        "object": {"type": "issue", "native_id": "42", "revision": "3"},
        "locator": "https://tracker.example.invalid/issues/42?rev=3",
        "content_digest": digest,
        "retrieved_at": "2026-01-04T08:00:00Z",
        "event_time": "2026-01-03T00:00:00Z",
        "valid_from": "2026-01-03T00:00:00Z",
        "sensitivity": c.sensitivity,
        "acl_version": c.acl_version,
        "acl_checked_at": at(base, c.checked_at),
        "retention": {"policy": "standard"},
        "content": "acceptance criteria"
    });
    if let Some(valid_to) = c.valid_to {
        value["valid_to"] = at(base, valid_to);
    }
    if let Some(expires_at) = c.expires_at {
        value["retention"]["expires_at"] = at(base, expires_at);
    }
    serde_json::from_value(value).unwrap()
}

async fn try_send(w: &World, c: &Check) -> Result<WriteOutcome, WriteError> {
    write_evidence(&w.scope, &w.db.api, w.binding, &item(w.base, DIGEST, c), 1)
        .await
        .map(|result| result.outcome)
}

async fn send(w: &World, c: &Check) -> WriteOutcome {
    try_send(w, c).await.unwrap()
}

fn repo() -> RepoRef {
    RepoRef {
        org: NonEmpty::parse("example-org").unwrap(),
        provider_instance: NonEmpty::parse("scm.example.invalid").unwrap(),
        repository: NonEmpty::parse("repo-17").unwrap(),
    }
}

/// The evidence a reader sees at `base + NOW`, and the gaps.
async fn read(w: &World) -> (Vec<EvidenceRow>, Vec<&'static str>) {
    read_at(w, w.base + NOW).await
}

/// The evidence a reader sees at the database clock, cut to the second: the moment right after a write.
async fn read_now(w: &World) -> (Vec<EvidenceRow>, Vec<&'static str>) {
    let now: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM date_trunc('second', now())))::bigint")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    read_at(w, now).await
}

async fn read_at(w: &World, now: i64) -> (Vec<EvidenceRow>, Vec<&'static str>) {
    let window = Window {
        as_of: None,
        now: Timestamp::from_unix(now),
    };
    let repo = repo();
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(
        &w.scope,
        &mut conn,
        &Filter {
            repo: &repo,
            window: &window,
            objects: None,
            text: None,
            limit: 50,
        },
    )
    .await
    .unwrap();
    (found.items, found.gaps)
}

fn unix(time: OffsetDateTime) -> i64 {
    time.unix_timestamp()
}

async fn count(w: &World, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_evidence_row_gets_its_first_check() {
    let w = world().await;
    assert_eq!(send(&w, &check("acl-1", 0)).await, WriteOutcome::Created);
    assert_eq!(count(&w, "evidence").await, 1);
    assert_eq!(count(&w, "acl_checks").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn a_recheck_of_unchanged_content_is_recorded_and_changes_nothing_else() {
    let w = world().await;
    send(&w, &check("acl-1", 0)).await;
    let before: (String, OffsetDateTime) =
        sqlx::query_as("SELECT acl_version, acl_checked_at FROM evidence")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(
        send(&w, &check("acl-2", 4000)).await,
        WriteOutcome::Unchanged
    );
    assert_eq!(count(&w, "evidence").await, 1);
    assert_eq!(count(&w, "outbox").await, 1);
    assert_eq!(count(&w, "acl_checks").await, 2);
    // Evidence is insert-only: the row keeps what the first write said.
    let after: (String, OffsetDateTime) =
        sqlx::query_as("SELECT acl_version, acl_checked_at FROM evidence")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    assert_eq!(before, after);
    w.db.finish().await;
}

#[tokio::test]
async fn a_recheck_keeps_evidence_visible_past_the_old_maximum_age() {
    let w = world().await;
    send(&w, &check("acl-1", 0)).await;
    // NOW is 5000 seconds after the first check and the binding allows 3600.
    let (items, gaps) = read(&w).await;
    assert!(items.is_empty());
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);

    assert_eq!(
        send(&w, &check("acl-1", 4000)).await,
        WriteOutcome::Unchanged
    );
    let (items, gaps) = read(&w).await;
    assert_eq!(items.len(), 1);
    assert!(gaps.is_empty());
    assert_eq!(unix(items[0].acl_checked_at), w.base + 4000);
    w.db.finish().await;
}

#[tokio::test]
async fn the_latest_check_decides_the_age_and_an_older_one_arriving_late_does_not() {
    let w = world().await;
    send(&w, &check("acl-1", 4000)).await;
    // A delayed delivery of an older check must not make the evidence look older or newer.
    send(&w, &check("acl-0", 100)).await;
    let (items, _) = read(&w).await;
    assert_eq!(items.len(), 1);
    assert_eq!(unix(items[0].acl_checked_at), w.base + 4000);
    assert_eq!(items[0].acl_version, "acl-1");
    w.db.finish().await;
}

#[tokio::test]
async fn two_checks_with_the_same_time_are_ordered_by_arrival() {
    let w = world().await;
    send(&w, &check("acl-first", 4000)).await;
    send(&w, &check("acl-second", 4000)).await;
    let (items, _) = read(&w).await;
    assert_eq!(items[0].acl_version, "acl-second");
    w.db.finish().await;
}

#[tokio::test]
async fn a_stricter_sensitivity_takes_effect_and_a_looser_one_does_not() {
    let w = world().await;
    let with = |version, checked_at, sensitivity| Check {
        sensitivity,
        ..check(version, checked_at)
    };
    send(&w, &with("acl-1", 4000, "internal")).await;
    send(&w, &with("acl-2", 4100, "confidential")).await;
    assert_eq!(read(&w).await.0[0].sensitivity, "confidential");

    // Looser: the write succeeds and the check time moves, the sensitivity stays.
    assert_eq!(
        send(&w, &with("acl-3", 4200, "public")).await,
        WriteOutcome::Unchanged
    );
    let (items, gaps) = read(&w).await;
    assert_eq!(items[0].sensitivity, "confidential");
    assert_eq!(items[0].acl_version, "acl-3");
    assert_eq!(unix(items[0].acl_checked_at), w.base + 4200);
    assert!(gaps.is_empty());

    send(&w, &with("acl-4", 4300, "restricted")).await;
    assert_eq!(read(&w).await.0[0].sensitivity, "restricted");
    // A level this version does not know counts as the strictest known one, never as a way down.
    send(&w, &with("acl-5", 4400, "eyes-only")).await;
    send(&w, &with("acl-6", 4500, "internal")).await;
    let sensitivity = read(&w).await.0[0].sensitivity.clone();
    assert!(
        sensitivity == "restricted" || sensitivity == "unknown",
        "{sensitivity}"
    );
    w.db.finish().await;
}

#[tokio::test]
async fn an_earlier_valid_to_takes_effect_and_a_later_or_missing_one_does_not() {
    let w = world().await;
    let with = |version, checked_at, valid_to| Check {
        valid_to,
        ..check(version, checked_at)
    };
    send(&w, &with("acl-1", 4000, None)).await;
    send(&w, &with("acl-2", 4100, Some(10_000))).await;
    assert_eq!(unix(read(&w).await.0[0].valid_to.unwrap()), w.base + 10_000);

    send(&w, &with("acl-3", 4200, Some(20_000))).await;
    send(&w, &with("acl-4", 4300, None)).await;
    let (items, gaps) = read(&w).await;
    assert_eq!(unix(items[0].valid_to.unwrap()), w.base + 10_000);
    assert_eq!(items[0].acl_version, "acl-4");
    assert!(gaps.is_empty());

    // An end before the time of the query makes the evidence invalid for this reader.
    send(&w, &with("acl-5", 4400, Some(2000))).await;
    let (items, gaps) = read(&w).await;
    assert!(items.is_empty());
    assert!(gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn an_earlier_expiry_takes_effect_and_a_later_or_missing_one_does_not() {
    let w = world().await;
    let with = |version, checked_at, expires_at| Check {
        expires_at,
        ..check(version, checked_at)
    };
    send(&w, &with("acl-1", 4000, None)).await;
    send(&w, &with("acl-2", 4100, Some(10_000))).await;
    assert_eq!(
        unix(read(&w).await.0[0].expires_at.unwrap()),
        w.base + 10_000
    );

    send(&w, &with("acl-3", 4200, Some(20_000))).await;
    send(&w, &with("acl-4", 4300, None)).await;
    assert_eq!(
        unix(read(&w).await.0[0].expires_at.unwrap()),
        w.base + 10_000
    );

    send(&w, &with("acl-5", 4400, Some(2000))).await;
    let (items, gaps) = read(&w).await;
    assert!(items.is_empty());
    // Past retention the evidence is gone. It is not reported as a permission gap.
    assert!(gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_conflicting_digest_records_no_check() {
    let w = world().await;
    send(&w, &check("acl-1", 0)).await;
    let other = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let result = write_evidence(
        &w.scope,
        &w.db.api,
        w.binding,
        &item(w.base, other, &check("acl-2", 4000)),
        1,
    )
    .await
    .unwrap();
    assert_eq!(result.outcome, WriteOutcome::Conflict);
    assert_eq!(count(&w, "acl_checks").await, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_written_just_now_is_found_by_a_query_at_the_same_second() {
    let w = world().await;
    send(&w, &check("acl-1", DB_NOW - 1)).await;
    // The query time is the database's own clock, cut to the second, as a client that reads the
    // time in whole seconds would send it.
    let now: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM date_trunc('second', now())))::bigint")
            .fetch_one(&w.db.owner)
            .await
            .unwrap();
    let window = Window {
        as_of: None,
        now: Timestamp::from_unix(now),
    };
    let repo = repo();
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(
        &w.scope,
        &mut conn,
        &Filter {
            repo: &repo,
            window: &window,
            objects: None,
            text: None,
            limit: 50,
        },
    )
    .await
    .unwrap();
    assert_eq!(found.items.len(), 1);
    drop(conn);
    w.db.finish().await;
}

#[tokio::test]
async fn a_check_dated_far_in_the_future_is_refused_and_writes_nothing() {
    let w = world().await;
    let six_hours = 6 * 3600;
    let error = try_send(&w, &check("acl-1", DB_NOW + six_hours))
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::Invalid(_)), "{error}");
    for table in ["evidence", "acl_checks", "outbox"] {
        assert_eq!(count(&w, table).await, 0, "{table}");
    }

    // The same item with the right time is accepted, and the evidence has no gap.
    assert_eq!(
        send(&w, &check("acl-1", DB_NOW - 10)).await,
        WriteOutcome::Created
    );
    let (items, gaps) = read(&w).await;
    assert_eq!(items.len(), 1);
    assert!(gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_future_recheck_cannot_hide_a_later_correct_one() {
    let w = world().await;
    send(&w, &check("acl-1", DB_NOW - 10)).await;
    assert!(matches!(
        try_send(&w, &check("acl-2", DB_NOW + 6 * 3600))
            .await
            .unwrap_err(),
        WriteError::Invalid(_)
    ));
    assert_eq!(count(&w, "acl_checks").await, 1);
    assert_eq!(
        send(&w, &check("acl-3", DB_NOW - 5)).await,
        WriteOutcome::Unchanged
    );
    let (items, gaps) = read(&w).await;
    assert_eq!(items[0].acl_version, "acl-3");
    assert!(gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_check_a_little_ahead_of_the_database_clock_is_accepted() {
    let w = world().await;
    assert_eq!(
        send(&w, &check("acl-1", DB_NOW + 30)).await,
        WriteOutcome::Created
    );
    assert_eq!(count(&w, "acl_checks").await, 1);
    w.db.finish().await;
}

/// Every `acl_checked_at` stored, in the checks and on the evidence rows, is at or before the database clock.
async fn nothing_is_dated_after_the_database_clock(w: &World) -> bool {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM acl_checks WHERE acl_checked_at > now()) \
             AND NOT EXISTS (SELECT 1 FROM evidence WHERE acl_checked_at > now())",
    )
    .fetch_one(&w.db.owner)
    .await
    .unwrap()
}

#[tokio::test]
async fn evidence_from_a_connector_with_a_fast_clock_is_visible_at_once() {
    let w = world().await;
    assert_eq!(
        send(&w, &check("acl-1", DB_NOW + 30)).await,
        WriteOutcome::Created
    );
    let (items, gaps) = read_now(&w).await;
    assert_eq!(items.len(), 1);
    assert!(gaps.is_empty(), "{gaps:?}");
    assert!(items[0].acl_checked_at <= OffsetDateTime::now_utc());
    assert!(nothing_is_dated_after_the_database_clock(&w).await);
    w.db.finish().await;
}

#[tokio::test]
async fn a_recheck_from_a_fast_clock_keeps_fresh_evidence_visible() {
    let w = world().await;
    send(&w, &check("acl-1", DB_NOW - 10)).await;
    assert_eq!(read_now(&w).await.0.len(), 1);
    assert_eq!(
        send(&w, &check("acl-2", DB_NOW + 30)).await,
        WriteOutcome::Unchanged
    );
    let (items, gaps) = read_now(&w).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].acl_version, "acl-2");
    assert!(gaps.is_empty(), "{gaps:?}");
    assert!(nothing_is_dated_after_the_database_clock(&w).await);
    w.db.finish().await;
}

#[tokio::test]
async fn a_check_just_past_the_skew_limit_is_still_refused() {
    let w = world().await;
    let error = try_send(&w, &check("acl-1", DB_NOW + 90))
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::Invalid(_)), "{error}");
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_past_its_validity_is_not_reported_as_a_permission_gap() {
    let w = world().await;
    // The check is older than the binding allows at NOW, and the evidence ended before NOW.
    send(
        &w,
        &Check {
            valid_to: Some(2000),
            ..check("acl-1", 0)
        },
    )
    .await;
    let (items, gaps) = read(&w).await;
    assert!(items.is_empty());
    assert!(gaps.is_empty());
    w.db.finish().await;
}
