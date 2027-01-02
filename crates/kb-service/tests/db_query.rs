#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;
use common::TestDb;
use kb_contract::{NonEmpty, Object, RepoRef, Timestamp};
use kb_service::TenantScope;
use kb_service::db::query::{
    Filter, GAP_PERMISSION_UNVERIFIED, Window, apply_recheck, excerpt, find, recheck,
};
use kb_service::db::search::index_evidence;

const NOW: &str = "2026-01-10T00:00:00Z";

fn ts(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn ne(text: &str) -> NonEmpty {
    NonEmpty::parse(text).unwrap()
}

fn repo(instance: &str, id: &str) -> RepoRef {
    RepoRef {
        org: ne("example-org"),
        provider_instance: ne(instance),
        repository: ne(id),
    }
}

fn object(native_id: &str) -> Object {
    Object {
        object_type: ne("issue"),
        native_id: ne(native_id),
        revision: ne("3"),
        fragment: None,
    }
}

fn at_now() -> Window {
    Window {
        as_of: None,
        now: ts(NOW),
        max_ingest_seq: None,
    }
}

/// An evidence row with the defaults of the foundations example: valid from January 3, recorded on
/// January 4, permission checked a minute before NOW.
struct Ev {
    native_id: &'static str,
    recorded_at: &'static str,
    valid_from: &'static str,
    valid_to: Option<&'static str>,
    acl_checked_at: &'static str,
    expires_at: Option<&'static str>,
    body: &'static str,
}

fn ev(native_id: &'static str) -> Ev {
    Ev {
        native_id,
        recorded_at: "2026-01-04T09:00:00Z",
        valid_from: "2026-01-03T00:00:00Z",
        valid_to: None,
        acl_checked_at: "2026-01-09T23:59:00Z",
        expires_at: None,
        body: "",
    }
}

async fn put(db: &TestDb, repository: i64, binding: i64, e: &Ev) -> String {
    let id: String = sqlx::query_scalar(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, locator, content_digest, body, retrieved_at, recorded_at, valid_from, valid_to, sensitivity, \
         acl_version, acl_checked_at, policy_epoch, retention_policy, expires_at) \
         VALUES ('ev-' || md5($1 || $2::text) || md5($2::text || $1), $2, $3, 'tracker', \
         'tracker-east.example.invalid', 'issue', $1, '3', \
         'https://tracker.example.invalid/x', 'sha256:' || repeat('b', 64), $4, now(), $5::timestamptz, \
         $6::timestamptz, $7::timestamptz, 'internal', 'acl-1', $8::timestamptz, 1, 'standard', $9::timestamptz) \
         RETURNING evidence_id",
    )
    .bind(e.native_id)
    .bind(repository)
    .bind(binding)
    .bind(e.body)
    .bind(e.recorded_at)
    .bind(e.valid_from)
    .bind(e.valid_to)
    .bind(e.acl_checked_at)
    .bind(e.expires_at)
    .fetch_one(&db.owner)
    .await
    .unwrap();
    db.first_acl_check(&id).await;
    id
}

struct World {
    db: TestDb,
    repository: i64,
    binding: i64,
}

/// tenant-a, repo-17, one binding that allows permission checks to be 300 seconds old.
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
            300,
        )
        .await;
    World {
        db,
        repository,
        binding,
    }
}

async fn ids(
    w: &World,
    scope: &TenantScope,
    filter: &Filter<'_>,
) -> (Vec<String>, Vec<&'static str>) {
    let mut conn = w.db.api.acquire().await.unwrap();
    let result = find(scope, &mut conn, filter).await.unwrap();
    (
        result.items.into_iter().map(|row| row.native_id).collect(),
        result.gaps,
    )
}

fn filter<'a>(
    repo: &'a RepoRef,
    window: &'a Window,
    objects: Option<&'a [Object]>,
    text: Option<&'a str>,
) -> Filter<'a> {
    Filter {
        repo,
        window,
        objects,
        text,
        purpose: "review",
        limit: 50,
        code_revision: None,
    }
}

#[tokio::test]
async fn two_tenants_with_the_same_repository_name_see_only_their_own() {
    let w = world().await;
    let other_repo =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-17")
            .await;
    let other_binding =
        w.db.binding(
            other_repo,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            300,
        )
        .await;
    put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    put(&w.db, other_repo, other_binding, &ev("b-1")).await;

    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let a = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &window, None, None),
    )
    .await;
    let b = ids(
        &w,
        &TenantScope::for_tests("tenant-b"),
        &filter(&r, &window, None, None),
    )
    .await;
    let c = ids(
        &w,
        &TenantScope::for_tests("tenant-c"),
        &filter(&r, &window, None, None),
    )
    .await;
    assert_eq!(a.0, ["a-1"]);
    assert_eq!(b.0, ["b-1"]);
    assert!(c.0.is_empty() && c.1.is_empty());
    // Asking for the other tenant's object by name finds nothing either.
    let wanted = [object("b-1")];
    assert!(
        ids(
            &w,
            &TenantScope::for_tests("tenant-a"),
            &filter(&r, &window, Some(&wanted), None)
        )
        .await
        .0
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn two_provider_instances_with_the_same_repository_id_do_not_mix() {
    let w = world().await;
    let other_repo =
        w.db.repository(
            "tenant-a",
            "example-org",
            "scm-two.example.invalid",
            "repo-17",
        )
        .await;
    let other_binding =
        w.db.binding(
            other_repo,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            300,
        )
        .await;
    put(&w.db, w.repository, w.binding, &ev("one")).await;
    put(&w.db, other_repo, other_binding, &ev("two")).await;

    let scope = TenantScope::for_tests("tenant-a");
    let window = at_now();
    let first = repo("scm.example.invalid", "repo-17");
    let second = repo("scm-two.example.invalid", "repo-17");
    assert_eq!(
        ids(&w, &scope, &filter(&first, &window, None, None))
            .await
            .0,
        ["one"]
    );
    assert_eq!(
        ids(&w, &scope, &filter(&second, &window, None, None))
            .await
            .0,
        ["two"]
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_replay_does_not_see_what_was_recorded_after_its_cutoff() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            valid_to: Some("2026-01-10T00:00:00Z"),
            ..ev("42")
        },
    )
    .await;
    let scope = TenantScope::for_tests("tenant-a");
    let r = repo("scm.example.invalid", "repo-17");
    let as_of = |text: &str| Window {
        as_of: Some(ts(text)),
        now: ts(NOW),
        max_ingest_seq: None,
    };

    // Valid from January 3 but recorded on January 4 at 09:00: invisible on January 3.
    let before_recorded = as_of("2026-01-03T23:59:59Z");
    assert!(
        ids(&w, &scope, &filter(&r, &before_recorded, None, None))
            .await
            .0
            .is_empty()
    );
    let after_recorded = as_of("2026-01-04T09:00:00Z");
    assert_eq!(
        ids(&w, &scope, &filter(&r, &after_recorded, None, None))
            .await
            .0,
        ["42"]
    );
    // valid_to is exclusive: at that second the fact no longer holds.
    let last_valid = as_of("2026-01-09T23:59:59Z");
    assert_eq!(
        ids(&w, &scope, &filter(&r, &last_valid, None, None))
            .await
            .0,
        ["42"]
    );
    let ended = as_of("2026-01-10T00:00:00Z");
    assert!(
        ids(&w, &scope, &filter(&r, &ended, None, None))
            .await
            .0
            .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_valid_only_in_the_future_is_not_returned_now() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            valid_from: "2026-02-01T00:00:00Z",
            ..ev("later")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    assert!(
        ids(
            &w,
            &TenantScope::for_tests("tenant-a"),
            &filter(&r, &at_now(), None, None)
        )
        .await
        .0
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn an_old_permission_check_excludes_the_evidence_and_reports_a_gap() {
    let w = world().await;
    // Binding limit is 300 seconds; NOW is 2026-01-10T00:00:00Z.
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-09T23:55:00Z",
            ..ev("exactly-300")
        },
    )
    .await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-09T23:54:59Z",
            ..ev("301")
        },
    )
    .await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-10T00:00:01Z",
            ..ev("future")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &at_now(), None, None),
    )
    .await;
    assert_eq!(found, ["exactly-300"]);
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);
    w.db.finish().await;
}

#[tokio::test]
async fn stale_permissions_still_apply_to_a_historical_replay() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-04T09:00:00Z",
            ..ev("old-check")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = Window {
        as_of: Some(ts("2026-01-04T10:00:00Z")),
        now: ts(NOW),
        max_ingest_seq: None,
    };
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &window, None, None),
    )
    .await;
    assert!(found.is_empty());
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);
    w.db.finish().await;
}

#[tokio::test]
async fn fresh_evidence_reports_no_gap_and_expired_evidence_is_dropped_quietly() {
    let w = world().await;
    put(&w.db, w.repository, w.binding, &ev("fresh")).await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            expires_at: Some("2026-01-09T00:00:00Z"),
            ..ev("expired")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &at_now(), None, None),
    )
    .await;
    assert_eq!(found, ["fresh"]);
    assert!(gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn full_text_search_finds_indexed_evidence_only() {
    let w = world().await;
    let indexed = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "Export must keep Unicode names 訂單",
            ..ev("indexed")
        },
    )
    .await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "Export but nobody indexed it",
            ..ev("not-indexed")
        },
    )
    .await;
    let scope = TenantScope::for_tests("tenant-a");
    let mut worker = w.db.worker.begin().await.unwrap();
    assert!(index_evidence(&scope, &mut worker, &indexed).await.unwrap());
    assert!(
        !index_evidence(&TenantScope::for_tests("tenant-b"), &mut worker, &indexed)
            .await
            .unwrap()
    );
    worker.commit().await.unwrap();

    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    assert_eq!(
        ids(&w, &scope, &filter(&r, &window, None, Some("export")))
            .await
            .0,
        ["indexed"]
    );
    assert_eq!(
        ids(&w, &scope, &filter(&r, &window, None, Some("訂單")))
            .await
            .0,
        ["indexed"]
    );
    assert!(
        ids(&w, &scope, &filter(&r, &window, None, Some("absent")))
            .await
            .0
            .is_empty()
    );
    let wanted = [object("indexed")];
    assert_eq!(
        ids(
            &w,
            &scope,
            &filter(&r, &window, Some(&wanted), Some("export"))
        )
        .await
        .0,
        ["indexed"]
    );
    let other = [object("not-indexed")];
    assert!(
        ids(
            &w,
            &scope,
            &filter(&r, &window, Some(&other), Some("export"))
        )
        .await
        .0
        .is_empty()
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_hostile_search_string_is_data_and_the_table_survives() {
    let w = world().await;
    let id = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "plain text",
            ..ev("one")
        },
    )
    .await;
    let scope = TenantScope::for_tests("tenant-a");
    let mut tx = w.db.worker.begin().await.unwrap();
    index_evidence(&scope, &mut tx, &id).await.unwrap();
    tx.commit().await.unwrap();
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    for text in [
        "'; DROP TABLE evidence; --",
        "\" OR 1=1 --",
        "a & | ! ( <->",
        "",
    ] {
        let (found, gaps) = ids(&w, &scope, &filter(&r, &window, None, Some(text))).await;
        assert!(found.is_empty() && gaps.is_empty(), "{text:?}");
    }
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM evidence")
        .fetch_one(&w.db.owner)
        .await
        .unwrap();
    assert_eq!(remaining, 1);
    w.db.finish().await;
}

#[tokio::test]
async fn the_limit_caps_the_result_and_the_newest_come_first() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            recorded_at: "2026-01-04T09:00:00Z",
            ..ev("older")
        },
    )
    .await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            recorded_at: "2026-01-05T09:00:00Z",
            ..ev("newer")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let capped = Filter {
        limit: 1,
        ..filter(&r, &window, None, None)
    };
    assert_eq!(
        ids(&w, &TenantScope::for_tests("tenant-a"), &capped)
            .await
            .0,
        ["newer"]
    );
    w.db.finish().await;
}

/// One stale evidence row whose body holds `secret-word`, one fresh row without it, both indexed.
async fn world_with_a_stale_secret() -> World {
    let w = world().await;
    let stale = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-09T20:00:00Z",
            body: "the secret-word is here",
            ..ev("stale-one")
        },
    )
    .await;
    let fresh = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "ordinary text",
            ..ev("fresh-one")
        },
    )
    .await;
    let scope = TenantScope::for_tests("tenant-a");
    let mut worker = w.db.worker.begin().await.unwrap();
    index_evidence(&scope, &mut worker, &stale).await.unwrap();
    index_evidence(&scope, &mut worker, &fresh).await.unwrap();
    worker.commit().await.unwrap();
    w
}

#[tokio::test]
async fn the_gap_does_not_depend_on_what_the_caller_asks_for() {
    let w = world_with_a_stale_secret().await;
    let scope = TenantScope::for_tests("tenant-a");
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let stale_object = [object("stale-one")];
    let fresh_object = [object("fresh-one")];
    let no_object = [object("no-such-object")];
    let nothing: [Object; 0] = [];

    let asks: Vec<(&str, Filter<'_>)> = vec![
        ("no condition", filter(&r, &window, None, None)),
        (
            "text that is in the stale body",
            filter(&r, &window, None, Some("secret-word")),
        ),
        (
            "text that is nowhere",
            filter(&r, &window, None, Some("no-such-word")),
        ),
        (
            "text of the fresh row",
            filter(&r, &window, None, Some("ordinary")),
        ),
        (
            "the stale object",
            filter(&r, &window, Some(&stale_object), None),
        ),
        (
            "the fresh object",
            filter(&r, &window, Some(&fresh_object), None),
        ),
        (
            "an object that does not exist",
            filter(&r, &window, Some(&no_object), None),
        ),
        (
            "no objects at all",
            filter(&r, &window, Some(&nothing), None),
        ),
        (
            "stale object and its text",
            filter(&r, &window, Some(&stale_object), Some("secret-word")),
        ),
    ];
    for (name, f) in &asks {
        let (_, gaps) = ids(&w, &scope, f).await;
        assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED], "{name}");
    }

    // The same two questions that probe the stale body give the same answer in full.
    let probe = ids(&w, &scope, &filter(&r, &window, None, Some("secret-word"))).await;
    let miss = ids(&w, &scope, &filter(&r, &window, None, Some("no-such-word"))).await;
    assert_eq!(probe, miss);
    let probe = ids(&w, &scope, &filter(&r, &window, Some(&stale_object), None)).await;
    let miss = ids(&w, &scope, &filter(&r, &window, Some(&no_object), None)).await;
    assert_eq!(probe, miss);

    // Nor on the replay time: a cutoff before anything was recorded gives the same gap.
    let early = Window {
        as_of: Some(ts("2025-01-01T00:00:00Z")),
        now: ts(NOW),
        max_ingest_seq: None,
    };
    let (found, gaps) = ids(&w, &scope, &filter(&r, &early, None, None)).await;
    assert!(found.is_empty());
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_stale_row_in_another_repository_or_tenant_is_no_gap_here() {
    let w = world().await;
    put(&w.db, w.repository, w.binding, &ev("fresh-here")).await;
    let other_repo =
        w.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    let other_binding =
        w.db.binding(
            other_repo,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            300,
        )
        .await;
    let other_tenant =
        w.db.repository("tenant-b", "example-org", "scm.example.invalid", "repo-17")
            .await;
    let other_tenant_binding =
        w.db.binding(
            other_tenant,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            300,
        )
        .await;
    let stale = Ev {
        acl_checked_at: "2026-01-01T00:00:00Z",
        ..ev("stale-elsewhere")
    };
    put(&w.db, other_repo, other_binding, &stale).await;
    put(&w.db, other_tenant, other_tenant_binding, &stale).await;

    let scope = TenantScope::for_tests("tenant-a");
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(&w, &scope, &filter(&r, &at_now(), None, None)).await;
    assert_eq!(found, ["fresh-here"]);
    assert!(gaps.is_empty());
    // And the stale row is reported for the repository that holds it.
    let elsewhere = repo("scm.example.invalid", "repo-18");
    let (_, gaps) = ids(&w, &scope, &filter(&elsewhere, &at_now(), None, None)).await;
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_with_no_permission_state_is_invisible_and_no_gap() {
    let w = world().await;
    let id = put(&w.db, w.repository, w.binding, &ev("unchecked")).await;
    let r = repo("scm.example.invalid", "repo-17");
    let scope = TenantScope::for_tests("tenant-a");
    assert_eq!(
        ids(&w, &scope, &filter(&r, &at_now(), None, None)).await.0,
        ["unchecked"]
    );
    sqlx::query("DELETE FROM acl_state WHERE evidence_id = $1")
        .bind(&id)
        .execute(&w.db.owner)
        .await
        .unwrap();
    let (found, gaps) = ids(&w, &scope, &filter(&r, &at_now(), None, None)).await;
    assert!(found.is_empty() && gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn stale_evidence_that_is_not_yet_valid_is_not_a_gap() {
    let w = world().await;
    // Valid only from February: it can never be visible at NOW, so its old check hides nothing.
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            valid_from: "2026-02-01T00:00:00Z",
            acl_checked_at: "2026-01-01T00:00:00Z",
            ..ev("later-and-stale")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &at_now(), None, None),
    )
    .await;
    assert!(found.is_empty());
    assert!(gaps.is_empty(), "{gaps:?}");
    w.db.finish().await;
}

#[tokio::test]
async fn stale_evidence_that_is_already_valid_is_still_a_gap() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-01T00:00:00Z",
            ..ev("valid-and-stale")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &at_now(), None, None),
    )
    .await;
    assert!(found.is_empty());
    assert_eq!(gaps, [GAP_PERMISSION_UNVERIFIED]);
    w.db.finish().await;
}

#[tokio::test]
async fn a_stale_row_past_its_retention_is_not_a_gap() {
    let w = world().await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-01T00:00:00Z",
            expires_at: Some("2026-01-09T00:00:00Z"),
            ..ev("gone")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let (found, gaps) = ids(
        &w,
        &TenantScope::for_tests("tenant-a"),
        &filter(&r, &at_now(), None, None),
    )
    .await;
    assert!(found.is_empty() && gaps.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn find_returns_the_binding_and_source_the_response_needs() {
    let w = world().await;
    sqlx::query(
        "UPDATE source_bindings SET external_model = true, model_regions = '{region-a,region-b}'",
    )
    .execute(&w.db.owner)
    .await
    .unwrap();
    put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(
        &TenantScope::for_tests("tenant-a"),
        &mut conn,
        &filter(&r, &window, None, None),
    )
    .await
    .unwrap();
    drop(conn);
    let row = found.items.first().unwrap();
    assert_eq!(row.binding_key, "tracker-east");
    assert_eq!(row.source_provider, "tracker");
    assert_eq!(row.source_instance, "tracker-east.example.invalid");
    assert!(row.external_model);
    assert_eq!(row.model_regions, ["region-a", "region-b"]);
    w.db.finish().await;
}

#[tokio::test]
async fn evidence_of_another_purpose_is_invisible_and_leaves_no_gap() {
    let w = world().await;
    put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    // A stale row of a binding with another purpose must not show up as a gap either.
    let other =
        w.db.binding(
            w.repository,
            "onboarding-docs",
            ("docs", "docs.example.invalid"),
            300,
        )
        .await;
    sqlx::query("UPDATE source_bindings SET purposes = '{onboarding}' WHERE binding_id = $1")
        .bind(other)
        .execute(&w.db.owner)
        .await
        .unwrap();
    put(
        &w.db,
        w.repository,
        other,
        &Ev {
            acl_checked_at: "2026-01-01T00:00:00Z",
            ..ev("b-1")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let scope = TenantScope::for_tests("tenant-a");
    let review = filter(&r, &window, None, None);
    assert_eq!(
        ids(&w, &scope, &review).await,
        (vec!["a-1".to_owned()], vec![])
    );
    let onboarding = Filter {
        purpose: "onboarding",
        ..review
    };
    assert_eq!(
        ids(&w, &scope, &onboarding).await,
        (vec![], vec![GAP_PERMISSION_UNVERIFIED])
    );
    let nobody = Filter {
        purpose: "marketing",
        ..review
    };
    assert_eq!(ids(&w, &scope, &nobody).await, (vec![], vec![]));
    w.db.finish().await;
}

#[tokio::test]
async fn recheck_drops_what_turned_stale_after_the_first_read() {
    let w = world().await;
    let id = put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    let r = repo("scm.example.invalid", "repo-17");
    let scope = TenantScope::for_tests("tenant-a");
    let kept = |now: &'static str| {
        let (r, scope, w, id) = (&r, &scope, &w, id.clone());
        async move {
            let window = Window {
                as_of: None,
                now: ts(now),
                max_ingest_seq: None,
            };
            let mut conn = w.db.api.acquire().await.unwrap();
            recheck(scope, &mut conn, r, &window, "review", &[id])
                .await
                .unwrap()
        }
    };
    // Checked a minute before NOW, maximum age 300 seconds: fresh at NOW, stale 10 minutes later.
    assert_eq!(kept(NOW).await.len(), 1);
    assert!(kept("2026-01-10T00:10:00Z").await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn recheck_is_scoped_to_the_tenant_the_repository_and_the_purpose() {
    let w = world().await;
    let id = put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let ask = |tenant: &str, repo: &RepoRef, purpose: &'static str| {
        let scope = TenantScope::for_tests(tenant);
        let id = id.clone();
        let window = &window;
        let pool = &w.db.api;
        let repo = repo.clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            recheck(&scope, &mut conn, &repo, window, purpose, &[id])
                .await
                .unwrap()
        }
    };
    assert_eq!(ask("tenant-a", &r, "review").await.len(), 1);
    assert!(ask("tenant-b", &r, "review").await.is_empty());
    assert!(
        ask(
            "tenant-a",
            &repo("scm.example.invalid", "repo-18"),
            "review"
        )
        .await
        .is_empty()
    );
    assert!(ask("tenant-a", &r, "onboarding").await.is_empty());
    w.db.finish().await;
}

#[tokio::test]
async fn a_binding_with_several_purposes_is_visible_to_each_and_to_no_other() {
    let w = world().await;
    sqlx::query("UPDATE source_bindings SET purposes = '{review,onboarding}'")
        .execute(&w.db.owner)
        .await
        .unwrap();
    put(&w.db, w.repository, w.binding, &ev("a-1")).await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            acl_checked_at: "2026-01-01T00:00:00Z",
            ..ev("stale")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let scope = TenantScope::for_tests("tenant-a");
    for purpose in ["review", "onboarding"] {
        let f = Filter {
            purpose,
            ..filter(&r, &window, None, None)
        };
        assert_eq!(
            ids(&w, &scope, &f).await,
            (vec!["a-1".to_owned()], vec![GAP_PERMISSION_UNVERIFIED]),
            "{purpose}"
        );
    }
    let other = Filter {
        purpose: "marketing",
        ..filter(&r, &window, None, None)
    };
    assert_eq!(ids(&w, &scope, &other).await, (vec![], vec![]));
    let mut conn = w.db.api.acquire().await.unwrap();
    let kept = recheck(
        &scope,
        &mut conn,
        &r,
        &window,
        "onboarding",
        &[ids_of(&w).await],
    )
    .await
    .unwrap();
    assert_eq!(kept.len(), 1);
    drop(conn);
    w.db.finish().await;
}

async fn ids_of(w: &World) -> String {
    sqlx::query_scalar("SELECT evidence_id FROM evidence WHERE native_id = 'a-1'")
        .fetch_one(&w.db.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn recipient_settings_tightened_after_the_first_read_apply_at_sharing() {
    use kb_contract::Recipient;
    use kb_service::share::{ShareContext, share};
    let w = world().await;
    sqlx::query("UPDATE source_bindings SET external_model = true, model_regions = '{region-a}'")
        .execute(&w.db.owner)
        .await
        .unwrap();
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "secret text",
            ..ev("a-1")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let scope = TenantScope::for_tests("tenant-a");
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(&scope, &mut conn, &filter(&r, &window, None, None))
        .await
        .unwrap();
    assert!(found.items.first().unwrap().external_model);
    // The owner closes the binding to external models between the two reads.
    sqlx::query("UPDATE source_bindings SET external_model = false")
        .execute(&w.db.owner)
        .await
        .unwrap();
    let ids: Vec<String> = found
        .items
        .iter()
        .map(|row| row.evidence_id.clone())
        .collect();
    let checked = recheck(&scope, &mut conn, &r, &window, "review", &ids)
        .await
        .unwrap();
    drop(conn);
    let rows = apply_recheck(found.items, checked);
    assert_eq!(rows.len(), 1);
    assert!(!rows.first().unwrap().external_model);
    let model = Recipient {
        recipient_type: ne("model"),
        provider: None,
        region: Some(ne("region-a")),
    };
    let shared = share(
        rows,
        &ShareContext {
            tenant: "tenant-a",
            repo: &r,
            recipients: &[model],
            max_excerpt_chars: None,
            reason: "recent",
        },
    );
    let item = shared.items.first().unwrap();
    assert_eq!(item.excerpt, None);
    assert_eq!(
        item.excerpt_withheld.as_ref().map(|w| w.as_str()),
        Some("recipient")
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_sensitivity_tightened_after_the_first_read_withholds_the_excerpt() {
    use kb_contract::Recipient;
    use kb_service::share::{ShareContext, share};
    let w = world().await;
    let id = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "secret text",
            ..ev("a-1")
        },
    )
    .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let scope = TenantScope::for_tests("tenant-a");
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(&scope, &mut conn, &filter(&r, &window, None, None))
        .await
        .unwrap();
    assert_eq!(found.items.first().unwrap().sensitivity, "internal");
    // A later permission check marks the evidence restricted, between the two reads.
    sqlx::query(
        "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity) \
         SELECT evidence_id, repository_id, 'acl-2', acl_checked_at, 'restricted' FROM evidence WHERE evidence_id = $1",
    )
    .bind(&id)
    .execute(&w.db.owner)
    .await
    .unwrap();
    let ids = vec![id];
    let checked = recheck(&scope, &mut conn, &r, &window, "review", &ids)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(checked.first().unwrap().sensitivity, "restricted");
    let rows = apply_recheck(found.items, checked);
    let person = Recipient {
        recipient_type: ne("person"),
        provider: None,
        region: None,
    };
    let shared = share(
        rows,
        &ShareContext {
            tenant: "tenant-a",
            repo: &r,
            recipients: &[person],
            max_excerpt_chars: None,
            reason: "recent",
        },
    );
    let item = shared.items.first().unwrap();
    assert_eq!(item.excerpt, None);
    assert_eq!(
        item.excerpt_withheld.as_ref().map(|w| w.as_str()),
        Some("sensitivity")
    );
    assert!(shared.incomplete);
    w.db.finish().await;
}

#[tokio::test]
async fn a_find_carries_no_body_and_an_excerpt_is_cut_in_the_database() {
    let w = world().await;
    let huge: &'static str = Box::leak("word ".repeat(400_000).into_boxed_str()); // 2 MB
    let id = put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: huge,
            ..ev("big")
        },
    )
    .await;
    put(
        &w.db,
        w.repository,
        w.binding,
        &Ev {
            body: "",
            ..ev("empty")
        },
    )
    .await;
    sqlx::query(
        "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, source_instance, \
         object_type, native_id, revision, locator, content_digest, retrieved_at, recorded_at, valid_from, sensitivity, \
         acl_version, acl_checked_at, policy_epoch, retention_policy) \
         SELECT 'ev-' || repeat('9', 64), repository_id, binding_id, source_provider, source_instance, object_type, 'null-body', \
         revision, locator, content_digest, retrieved_at, recorded_at, valid_from, sensitivity, acl_version, acl_checked_at, \
         policy_epoch, retention_policy FROM evidence WHERE native_id = 'big'",
    )
    .execute(&w.db.owner)
    .await
    .unwrap();
    w.db.first_acl_check(&format!("ev-{}", "9".repeat(64)))
        .await;
    let r = repo("scm.example.invalid", "repo-17");
    let window = at_now();
    let scope = TenantScope::for_tests("tenant-a");
    let mut conn = w.db.api.acquire().await.unwrap();
    let found = find(&scope, &mut conn, &filter(&r, &window, None, None))
        .await
        .unwrap();
    assert_eq!(found.items.len(), 3);
    assert!(
        found.items.iter().all(|row| row.body.is_none()),
        "no body travels with the metadata"
    );
    let has: std::collections::BTreeMap<&str, bool> = found
        .items
        .iter()
        .map(|row| (row.native_id.as_str(), row.has_body))
        .collect();
    assert!(has["big"]);
    assert!(!has["empty"]);
    assert!(!has["null-body"]);
    // The database cuts the excerpt: at most the characters asked for, on character boundaries.
    let cut = excerpt(&scope, &mut conn, &id, 800).await.unwrap().unwrap();
    assert_eq!(cut.chars().count(), 800);
    assert!(huge.starts_with(&cut));
    assert_eq!(
        excerpt(&scope, &mut conn, &id, 3).await.unwrap().as_deref(),
        Some("wor")
    );
    // Another tenant gets nothing, even by ID.
    let other = TenantScope::for_tests("tenant-b");
    assert_eq!(excerpt(&other, &mut conn, &id, 800).await.unwrap(), None);
    drop(conn);
    w.db.finish().await;
}
