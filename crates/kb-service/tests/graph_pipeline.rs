#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The graph builder end to end (#7): a synthetic Rust repository goes through `kb-graph` (batches
//! on disk), `kb-graph-post` (over a real loopback socket to the real router), `POST /v1/rebuild`
//! and the worker, and a one-hop query finds the `calls` edge. An edge the builder could not
//! resolve stays unknown. The data is synthetic.

mod common;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::IntoResponse;
use common::TestDb;
use common::http::{post_json, query_request};
use kb_contract::schema_tag::decode;
use kb_contract::{NonEmpty, QueryResponse, RebuildResponse, Sensitivity, Source, Timestamp};
use kb_graph_cli::{BatchLimits, Meta, Options};
use kb_graph_post::{Endpoint, Report, Token};
use kb_service::http::{AppState, router};
use kb_service::worker::{Outcome, run_once};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

const LIB: &str = "mod util;\npub fn run() { util::helper(); missing(); }\n";
const UTIL: &str = "pub fn helper() {}\n";

/// Runs git in `repo` with a fixed identity and date, and returns its trimmed stdout.
fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    // An inherited GIT_DIR, GIT_WORK_TREE, GIT_INDEX_FILE or the like would point git away
    // from the fixture.
    for (name, _) in std::env::vars_os().filter(|(n, _)| n.to_string_lossy().starts_with("GIT_")) {
        command.env_remove(name);
    }
    let out = command
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repository with two Rust files in one commit. Returns the commit SHA.
fn synthetic_repo(repo: &Path) -> String {
    synthetic_repo_with(repo, &[("src/lib.rs", LIB), ("src/util.rs", UTIL)])
}

fn synthetic_repo_with(repo: &Path, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    git(repo, &["init", "-q", "--initial-branch=main"]);
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "-q", "-m", "m"]);
    git(repo, &["rev-parse", "HEAD"])
}

/// A new commit on top: `src/util.rs` gets one more function. Returns its SHA.
fn next_commit(repo: &Path, n: usize) -> String {
    let util = format!("{UTIL}pub fn extra_{n}() {{}}\n");
    std::fs::write(repo.join("src/util.rs"), util).unwrap();
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "-q", "-m", "next"]);
    git(repo, &["rev-parse", "HEAD"])
}

fn build_options(repo: &Path, sha: &str, out: PathBuf) -> Options {
    let name = |text| NonEmpty::parse(text).unwrap();
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let now = Timestamp::from_unix(i64::try_from(secs).unwrap());
    Options {
        repo: repo.to_owned(),
        commit: sha.to_owned(),
        out_dir: out,
        meta: Meta {
            binding: name("git-main"),
            source: Source {
                provider: name("git"),
                instance: name("git.example.invalid"),
            },
            locator_base: "https://git.example.invalid/example-org/repo-17/blob".to_owned(),
            sensitivity: Sensitivity::Internal,
            acl_version: name("acl-1"),
            retention_policy: name("default"),
            retrieved_at: now,
            acl_checked_at: now,
        },
        limits: BatchLimits::default(),
        max_total_bytes: kb_graph_cli::DEFAULT_MAX_TOTAL_BYTES,
        max_tree_entries: kb_graph_cli::DEFAULT_MAX_TREE_ENTRIES,
        git_timeout: kb_graph_cli::DEFAULT_GIT_TIMEOUT,
        previous: None,
        cache: None,
    }
}

/// Runs the poster against `url` in a thread of its own: it blocks, and the server runs on this runtime.
async fn post_dir(dir: &Path, url: &str, token_file: &Path) -> Report {
    let options = kb_graph_post::Options {
        dir: dir.to_owned(),
        endpoint: Endpoint::parse(url).unwrap(),
        token: Token::from_file(token_file).unwrap(),
        timeout: Duration::from_secs(30),
        replace_position: None,
    };
    tokio::task::spawn_blocking(move || kb_graph_post::post_all(&options).unwrap())
        .await
        .unwrap()
}

async fn count(db: &TestDb, table: &str) -> i64 {
    let sql = match table {
        "evidence" => "SELECT count(*) FROM evidence",
        "claim_sets" => "SELECT count(*) FROM claim_sets",
        "acl_checks" => "SELECT count(*) FROM acl_checks",
        other => panic!("no count query for {other}"),
    };
    sqlx::query_scalar(sql).fetch_one(&db.owner).await.unwrap()
}

async fn ask(db: &TestDb, reader: &str, generation: u64, symbol: &str, sha: &str) -> QueryResponse {
    let request = query_request(
        "repo-17",
        &json!({
            "recipients": [{"type": "person"}],
            "snapshot": {"generation": generation},
            "objects": [{"type": "symbol", "native_id": symbol, "revision": sha}],
        }),
    );
    let app = common::http::app(db, 5000);
    let (status, body) = post_json(&app, "/v1/query", Some(reader), &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    decode(&body).unwrap()
}

#[tokio::test]
async fn a_commit_goes_from_git_to_a_calls_edge_the_service_can_answer_with() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(repository, "git-main", ("git", "git.example.invalid"), 3600)
        .await;
    let connector = db.connector("tenant-a", binding).await;
    let operator = db.operator("tenant-a", repository).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;

    // 1. Build: reads the commit, writes batches, has no network.
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    let sha = synthetic_repo(&repo);
    let out = work.path().join("batches");
    let summary = kb_graph_cli::run(&build_options(&repo, &sha, out.clone())).unwrap();
    assert_eq!(summary.items, 2);

    // 2. Post: the real router on a loopback socket; the token comes from a file.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(db.api.clone(), 5000);
    let server = tokio::spawn(async move { axum::serve(listener, router(state)).await });
    let token_file = work.path().join("token");
    std::fs::write(&token_file, format!("{connector}\n")).unwrap();

    let first = post_dir(&out, &url, &token_file).await;
    assert_eq!(
        first,
        Report {
            batches: 1,
            items: 2,
            created: 2,
            unchanged: 0,
            cursor_seq: Some(1),
            already_at_commit: false,
        }
    );
    let (evidence, sets) = (count(&db, "evidence").await, count(&db, "claim_sets").await);
    assert_eq!(evidence, 2);
    assert_eq!(sets, 2);

    // Posting the same directory again finds the cursor at its commit: the batches are posted
    // fence-only, so the items are unchanged, each gets a new permission check, and `seq` stays.
    let checks = count(&db, "acl_checks").await;
    assert_eq!(checks, 2);
    let again = post_dir(&out, &url, &token_file).await;
    assert_eq!(
        again,
        Report {
            batches: 1,
            items: 2,
            created: 0,
            unchanged: 2,
            cursor_seq: Some(1),
            already_at_commit: true,
        }
    );
    assert_eq!(count(&db, "evidence").await, evidence);
    assert_eq!(count(&db, "claim_sets").await, sets);
    assert_eq!(count(&db, "acl_checks").await, checks + 2);
    assert_eq!(stored_cursor(&db).await, Some((1, sha.clone())));

    // 3. Rebuild at the SHA; the worker materializes the claims into relations.
    let app = common::http::app(&db, 5000);
    let (status, body) = post_json(
        &app,
        "/v1/rebuild",
        Some(&operator),
        &json!({
            "schema": "rebuild-request/v1",
            "repo": {"org": "example-org", "provider_instance": "scm.example.invalid", "repository": "repo-17"},
            "revision": sha,
            "reason": "graph pipeline test (synthetic)"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let generation = decode::<RebuildResponse>(&body).unwrap().generation;
    while run_once(&db.worker).await.unwrap() != Outcome::Idle {}

    // 4. One hop around `helper`: the evidence that cites an edge ending at it. That is src/lib.rs
    // (the call) and src/util.rs (its `defines` edge). The calling edge itself is checked below.
    let answer = ask(&db, &reader, generation, "src/util.rs::helper", &sha).await;
    let mut neighbors: Vec<(&str, &str)> = answer
        .items
        .iter()
        .map(|i| (i.evidence.object.native_id.as_str(), i.reason.as_str()))
        .collect();
    neighbors.sort_unstable();
    assert_eq!(
        neighbors,
        [("src/lib.rs", "relation"), ("src/util.rs", "relation")],
        "{:?}",
        answer.gaps
    );

    // The stored edge: resolved, at the line of the call, at the commit.
    let (from, rel, resolution, path, line, revision): (
        String,
        String,
        String,
        String,
        i32,
        String,
    ) = sqlx::query_as(
        "SELECT from_id, rel_type, resolution, path, line_start, revision FROM relations \
             WHERE to_kind = 'symbol' AND to_id = 'src/util.rs::helper' AND rel_type = 'calls'",
    )
    .fetch_one(&db.owner)
    .await
    .unwrap();
    assert_eq!(
        (
            from.as_str(),
            rel.as_str(),
            resolution.as_str(),
            path.as_str(),
            line,
            revision.as_str()
        ),
        (
            "src/lib.rs::run",
            "calls",
            "resolved",
            "src/lib.rs",
            2,
            sha.as_str()
        )
    );

    // 5. `missing()` is defined nowhere in the tree: its edge stays unknown with confidence 0, and
    // it is not attached to any symbol of the tree.
    let unknown: Vec<(String, String, f64)> = sqlx::query_as(
        "SELECT to_kind, to_id, confidence FROM relations WHERE rel_type = 'calls' AND resolution = 'unknown'",
    )
    .fetch_all(&db.owner)
    .await
    .unwrap();
    assert_eq!(unknown.len(), 1, "{unknown:?}");
    assert_ne!(unknown[0].0, "symbol", "{unknown:?}");
    assert!(unknown[0].1.contains("missing"), "{unknown:?}");
    assert_eq!(unknown[0].2, 0.0);
    let none = ask(&db, &reader, generation, "src/util.rs::missing", &sha).await;
    assert!(none.items.is_empty(), "{:?}", none.items.len());

    server.abort();
    db.finish().await;
}

#[tokio::test]
async fn a_token_the_service_does_not_know_is_refused_when_the_cursor_is_read() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    db.binding(repository, "git-main", ("git", "git.example.invalid"), 3600)
        .await;
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    let sha = synthetic_repo(&repo);
    let out = work.path().join("batches");
    kb_graph_cli::run(&build_options(&repo, &sha, out.clone())).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(db.api.clone(), 5000);
    let server = tokio::spawn(async move { axum::serve(listener, router(state)).await });
    let token_file = work.path().join("token");
    std::fs::write(&token_file, "not-a-known-token\n").unwrap();
    let options = kb_graph_post::Options {
        dir: out,
        endpoint: Endpoint::parse(&url).unwrap(),
        token: Token::from_file(&token_file).unwrap(),
        timeout: Duration::from_secs(30),
        replace_position: None,
    };
    let err = tokio::task::spawn_blocking(move || kb_graph_post::post_all(&options))
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("401 unauthorized"), "{err}");
    assert!(err.contains("nothing was posted"), "{err}");
    assert!(!err.contains("not-a-known-token"), "{err}");
    assert_eq!(count(&db, "evidence").await, 0);
    server.abort();
    db.finish().await;
}

/// The stored cursor of the only binding: `(seq, position)`, or `None` before its first advance.
async fn stored_cursor(db: &TestDb) -> Option<(i64, String)> {
    sqlx::query_as("SELECT seq, position FROM sync_cursors")
        .fetch_optional(&db.owner)
        .await
        .unwrap()
}

/// What a commit left in the database: per evidence the id, path and number of claim sets.
async fn stored_at(db: &TestDb, sha: &str) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT e.evidence_id, e.native_id, count(c.claim_set) FROM evidence e \
         LEFT JOIN claim_sets c ON c.evidence_id = e.evidence_id \
         WHERE e.revision = $1 GROUP BY 1, 2 ORDER BY 1",
    )
    .bind(sha)
    .fetch_all(&db.owner)
    .await
    .unwrap()
}

/// The real router on a loopback socket that answers 503 to `/v1/ingest` once `budget` requests
/// have been let through: a poster whose run stops with a 503 after that many batches. The budget
/// is shared, so a test can open it again.
async fn serve_with_budget(
    db: &TestDb,
    budget: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let gate = axum::middleware::from_fn(move |request: Request, next: Next| {
        let budget = Arc::clone(&budget);
        async move {
            let spent = request.uri().path() == "/v1/ingest"
                && budget
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_err();
            if spent {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            next.run(request).await
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(AppState::new(db.api.clone(), 5000)).layer(gate);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, handle)
}

/// A database with the repository, the binding and the connector's token written to `token_file`.
async fn connected(work: &Path) -> (TestDb, PathBuf) {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(repository, "git-main", ("git", "git.example.invalid"), 3600)
        .await;
    let connector = db.connector("tenant-a", binding).await;
    let token_file = work.join("token");
    std::fs::write(&token_file, format!("{connector}\n")).unwrap();
    (db, token_file)
}

/// One file per batch, so a build of the synthetic repository has two batches.
fn two_batches(repo: &Path, sha: &str, out: PathBuf) -> PathBuf {
    two_batches_after(repo, sha, out, None)
}

/// Like [`two_batches`], built with `--previous`: the manifest names it when it is an ancestor.
fn two_batches_after(repo: &Path, sha: &str, out: PathBuf, previous: Option<&str>) -> PathBuf {
    let mut options = build_options(repo, sha, out.clone());
    options.previous = previous.map(str::to_owned);
    options.limits.max_items = 1;
    let summary = kb_graph_cli::run(&options).unwrap();
    assert_eq!(summary.files.len(), 2);
    out
}

async fn try_post_dir(
    dir: &Path,
    url: &str,
    token_file: &Path,
) -> Result<Report, kb_graph_post::Error> {
    try_post_dir_replacing(dir, url, token_file, None).await
}

async fn try_post_dir_replacing(
    dir: &Path,
    url: &str,
    token_file: &Path,
    replace_position: Option<&str>,
) -> Result<Report, kb_graph_post::Error> {
    let options = kb_graph_post::Options {
        dir: dir.to_owned(),
        endpoint: Endpoint::parse(url).unwrap(),
        token: Token::from_file(token_file).unwrap(),
        timeout: Duration::from_secs(30),
        replace_position: replace_position.map(str::to_owned),
    };
    tokio::task::spawn_blocking(move || kb_graph_post::post_all(&options))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_cursor_follows_the_builds_and_a_stopped_run_is_resumed_and_advances_once() {
    let work = tempfile::tempdir().unwrap();
    let (db, token_file) = connected(work.path()).await;
    let budget = Arc::new(AtomicUsize::new(usize::MAX));
    let (url, server) = serve_with_budget(&db, Arc::clone(&budget)).await;
    let repo = work.path().join("repo");
    let first = synthetic_repo(&repo);
    assert_eq!(stored_cursor(&db).await, None);

    // Build, post: the cursor is at seq 1 and holds the commit. Two batches, one advance.
    let dir = two_batches(&repo, &first, work.path().join("b1"));
    let first_dir = dir.clone();
    let report = post_dir(&dir, &url, &token_file).await;
    assert_eq!((report.batches, report.created), (2, 2));
    assert_eq!(report.cursor_seq, Some(1));
    assert_eq!(stored_cursor(&db).await, Some((1, first.clone())));

    // The same directory again: the cursor already holds its commit, so it is posted fence-only
    // and the cursor does not move.
    let evidence = count(&db, "evidence").await;
    let again = post_dir(&dir, &url, &token_file).await;
    assert!(again.already_at_commit);
    assert_eq!((again.batches, again.unchanged), (2, 2));
    assert_eq!(stored_cursor(&db).await, Some((1, first.clone())));
    assert_eq!(count(&db, "evidence").await, evidence);

    // A new commit: its build moves the cursor to seq 2.
    let second = next_commit(&repo, 2);
    let dir = two_batches_after(&repo, &second, work.path().join("b2"), Some(&first));
    let report = post_dir(&dir, &url, &token_file).await;
    assert_eq!(report.cursor_seq, Some(2));
    assert_eq!(stored_cursor(&db).await, Some((2, second.clone())));

    // A third commit, and a run that a 503 stops after its first batch. That batch was written
    // without advancing, so the cursor stays where it was.
    let third = next_commit(&repo, 3);
    let dir = two_batches_after(&repo, &third, work.path().join("b3"), Some(&second));
    budget.store(1, Ordering::SeqCst);
    let err = try_post_dir(&dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("1 of 2 batches were accepted"), "{err}");
    assert_eq!(stored_cursor(&db).await, Some((2, second.clone())));
    let written = stored_at(&db, &third).await;
    assert_eq!(written.len(), 1, "the accepted batch is in: {written:?}");

    // Run again: the first batch comes back unchanged, the second is written, and the cursor
    // advances once, to seq 3.
    budget.store(usize::MAX, Ordering::SeqCst);
    let report = post_dir(&dir, &url, &token_file).await;
    assert_eq!(
        (report.batches, report.unchanged, report.created),
        (2, 1, 1)
    );
    assert_eq!(report.cursor_seq, Some(3));
    assert_eq!(stored_cursor(&db).await, Some((3, third.clone())));

    // What the resumed run left is what a cold run of the same directory leaves.
    let cold_dir = tempfile::tempdir().unwrap();
    let (cold, cold_token) = connected(cold_dir.path()).await;
    let (cold_url, cold_server) =
        serve_with_budget(&cold, Arc::new(AtomicUsize::new(usize::MAX))).await;
    post_dir(&dir, &cold_url, &cold_token).await;
    assert_eq!(stored_cursor(&cold).await, Some((1, third.clone())));
    let resumed = stored_at(&db, &third).await;
    assert_eq!(resumed.len(), 2);
    assert_eq!(resumed, stored_at(&cold, &third).await);

    // The first commit's directory is refused: its manifest has no previous commit and the cursor
    // is at the third, so posting it would move the cursor back. Nothing reaches the service
    // after the cursor read: no evidence, no claim set, no permission check, the cursor stays.
    let (evidence, claim_sets, checks) = (
        count(&db, "evidence").await,
        count(&db, "claim_sets").await,
        count(&db, "acl_checks").await,
    );
    let err = try_post_dir(&first_dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("stored position {third}")), "{err}");
    assert!(err.contains("--replace-position"), "{err}");
    assert_eq!(count(&db, "evidence").await, evidence);
    assert_eq!(count(&db, "claim_sets").await, claim_sets);
    assert_eq!(count(&db, "acl_checks").await, checks);
    assert_eq!(stored_cursor(&db).await, Some((3, third.clone())));

    server.abort();
    cold_server.abort();
    cold.finish().await;
    db.finish().await;
}

/// #138: after a force push the new history does not descend from the stored position, so the
/// build cannot name it as `previous`; the operator moves the cursor with `--replace-position`.
#[tokio::test]
async fn a_force_push_moves_the_cursor_only_with_replace_position_equal_to_the_stored_one() {
    let work = tempfile::tempdir().unwrap();
    let (db, token_file) = connected(work.path()).await;
    let (url, server) = serve_with_budget(&db, Arc::new(AtomicUsize::new(usize::MAX))).await;
    let repo = work.path().join("repo");
    let first = synthetic_repo(&repo);
    let second = next_commit(&repo, 2);
    post_dir(
        &two_batches(&repo, &first, work.path().join("b1")),
        &url,
        &token_file,
    )
    .await;
    post_dir(
        &two_batches_after(&repo, &second, work.path().join("b2"), Some(&first)),
        &url,
        &token_file,
    )
    .await;
    assert_eq!(stored_cursor(&db).await, Some((2, second.clone())));

    // Force push: the branch goes back to the first commit and grows another second commit.
    git(&repo, &["reset", "-q", "--hard", &first]);
    let rewritten = next_commit(&repo, 9);
    assert_ne!(rewritten, second);
    // The old second commit is still in the object store but is no ancestor: no previous is kept.
    let dir = two_batches_after(&repo, &rewritten, work.path().join("b3"), Some(&second));
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    assert!(manifest.get("previous").is_none(), "{manifest}");

    let written = (count(&db, "evidence").await, count(&db, "claim_sets").await);
    let err = try_post_dir(&dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("stored position {second}")), "{err}");
    assert_eq!(
        (count(&db, "evidence").await, count(&db, "claim_sets").await),
        written
    );
    assert_eq!(stored_cursor(&db).await, Some((2, second.clone())));

    // A command written for another position does not clobber the cursor.
    let err = try_post_dir_replacing(&dir, &url, &token_file, Some(&first))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("stored position {second}")), "{err}");
    assert_eq!(stored_cursor(&db).await, Some((2, second.clone())));

    // The stored position itself moves it, fenced like any advance.
    let report = try_post_dir_replacing(&dir, &url, &token_file, Some(&second))
        .await
        .unwrap();
    assert_eq!(report.cursor_seq, Some(3));
    assert_eq!(stored_cursor(&db).await, Some((3, rewritten)));
    server.abort();
    db.finish().await;
}

#[tokio::test]
async fn a_cursor_moved_by_another_writer_refuses_the_batch_and_writes_nothing_of_it() {
    let work = tempfile::tempdir().unwrap();
    let (db, token_file) = connected(work.path()).await;
    let repo = work.path().join("repo");
    let sha = synthetic_repo(&repo);
    let dir = two_batches(&repo, &sha, work.path().join("b1"));

    // Another writer advances the cursor after the poster read it (seq 0), just before the first
    // batch reaches the service.
    let owner = db.owner.clone();
    let once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate = axum::middleware::from_fn(move |request: Request, next: Next| {
        let (owner, once) = (owner.clone(), Arc::clone(&once));
        async move {
            if request.uri().path() == "/v1/ingest" && once.swap(false, Ordering::SeqCst) {
                sqlx::query(
                    "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) \
                     SELECT binding_id, repository_id, 1, 'someone-else' FROM source_bindings",
                )
                .execute(&owner)
                .await
                .unwrap();
            }
            next.run(request).await
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(AppState::new(db.api.clone(), 5000)).layer(gate);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let err = try_post_dir(&dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("another writer advanced the cursor"), "{err}");
    assert!(err.contains("0 of 2 batches were accepted"), "{err}");
    assert_eq!(count(&db, "evidence").await, 0, "nothing of the batch");
    assert_eq!(
        stored_cursor(&db).await,
        Some((1, "someone-else".to_owned()))
    );

    // Running it again reads the cursor again (seq 1). The other writer's position is not this
    // build's commit or its previous one, so the run is refused until the operator names it.
    let err = try_post_dir(&dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("stored position someone-else"), "{err}");
    assert_eq!(count(&db, "evidence").await, 0);
    let report = try_post_dir_replacing(&dir, &url, &token_file, Some("someone-else"))
        .await
        .unwrap();
    assert_eq!((report.batches, report.created), (2, 2));
    assert_eq!(stored_cursor(&db).await, Some((2, sha)));
    server.abort();
    db.finish().await;
}

/// The real router on a loopback socket that handles the `lose`th `/v1/ingest` request (from 0)
/// completely, commit included, and then answers 503: the response is lost.
async fn serve_losing_one_response(
    db: &TestDb,
    lose: usize,
) -> (String, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let gate = axum::middleware::from_fn(move |request: Request, next: Next| {
        let seen = Arc::clone(&seen);
        async move {
            let ingest = request.uri().path() == "/v1/ingest";
            let n = if ingest {
                seen.fetch_add(1, Ordering::SeqCst)
            } else {
                usize::MAX
            };
            let answer = next.run(request).await;
            if n == lose {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            answer
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(AppState::new(db.api.clone(), 5000)).layer(gate);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, handle)
}

#[tokio::test]
async fn a_lost_response_of_the_last_batch_is_reposted_fence_only_and_seq_stays() {
    let work = tempfile::tempdir().unwrap();
    let (db, token_file) = connected(work.path()).await;
    let repo = work.path().join("repo");
    let sha = synthetic_repo(&repo);
    let dir = two_batches(&repo, &sha, work.path().join("b1"));
    let (url, server) = serve_losing_one_response(&db, 1).await;

    // The last batch is committed, with the advance, and the answer never arrives.
    let err = try_post_dir(&dir, &url, &token_file)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("503"), "{err}");
    assert!(err.contains("1 of 2 batches were accepted"), "{err}");
    assert_eq!(stored_cursor(&db).await, Some((1, sha.clone())));
    let checks = count(&db, "acl_checks").await;

    // Running it again finds the cursor at this commit and posts both batches fence-only: the
    // items are unchanged, permission checks are recorded again, and `seq` stays 1.
    let report = post_dir(&dir, &url, &token_file).await;
    assert!(report.already_at_commit);
    assert_eq!(
        (report.batches, report.unchanged, report.created),
        (2, 2, 0)
    );
    assert_eq!(report.cursor_seq, Some(1));
    assert_eq!(stored_cursor(&db).await, Some((1, sha)));
    assert_eq!(count(&db, "acl_checks").await, checks + 2);
    server.abort();
    db.finish().await;
}

const SCHEMA_PATH: &str = "schemas/order.schema.json";
const SCHEMA_TEXT: &str = "{\n  \"$id\": \"urn:example:order\",\n  \"type\": \"object\"\n}\n";

/// A contract is the `file` node of its path, the same as the evidence the schema file is stored
/// as: a reader at a Rust symbol that names it follows `references` and gets the schema text.
#[tokio::test]
async fn a_symbol_follows_a_references_edge_to_the_stored_schema() {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(repository, "git-main", ("git", "git.example.invalid"), 3600)
        .await;
    let connector = db.connector("tenant-a", binding).await;
    let operator = db.operator("tenant-a", repository).await;
    let reader = db
        .reader("tenant-a", repository, &["review"], &["self"])
        .await;

    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    let lib = "pub fn load() {\n    read(\"schemas/order.schema.json\");\n}\n";
    let sha = synthetic_repo_with(&repo, &[("src/lib.rs", lib), (SCHEMA_PATH, SCHEMA_TEXT)]);
    let out = work.path().join("batches");
    let summary = kb_graph_cli::run(&build_options(&repo, &sha, out.clone())).unwrap();
    assert_eq!(summary.items, 2);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(db.api.clone(), 5000);
    let server = tokio::spawn(async move { axum::serve(listener, router(state)).await });
    let token_file = work.path().join("token");
    std::fs::write(&token_file, format!("{connector}\n")).unwrap();
    assert_eq!(post_dir(&out, &url, &token_file).await.created, 2);

    let app = common::http::app(&db, 5000);
    let (status, body) = post_json(
        &app,
        "/v1/rebuild",
        Some(&operator),
        &json!({
            "schema": "rebuild-request/v1",
            "repo": {"org": "example-org", "provider_instance": "scm.example.invalid", "repository": "repo-17"},
            "revision": sha,
            "reason": "graph pipeline test (synthetic)"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let generation = decode::<RebuildResponse>(&body).unwrap().generation;
    while run_once(&db.worker).await.unwrap() != Outcome::Idle {}

    // The edge is stored between the symbol and the `file` node of the schema's path.
    let (to_kind, to_id, resolution): (String, String, String) = sqlx::query_as(
        "SELECT to_kind, to_id, resolution FROM relations WHERE rel_type = 'references'",
    )
    .fetch_one(&db.owner)
    .await
    .unwrap();
    assert_eq!(
        (to_kind.as_str(), to_id.as_str(), resolution.as_str()),
        ("file", SCHEMA_PATH, "inferred")
    );

    // One hop from the symbol: the neighbour is the stored schema file, with its text.
    let answer = ask(&db, &reader, generation, "src/lib.rs::load", &sha).await;
    let found = answer
        .items
        .iter()
        .find(|i| i.evidence.object.native_id.as_str() == SCHEMA_PATH)
        .unwrap_or_else(|| panic!("no schema among {:?}", answer.items.len()));
    assert_eq!(found.evidence.object.object_type.as_str(), "file");
    assert_eq!(found.evidence.object.revision.as_str(), sha);
    assert_eq!(found.reason.as_str(), "relation");
    assert!(
        found
            .excerpt
            .as_deref()
            .is_some_and(|text| text.contains("urn:example:order")),
        "{:?}",
        found.excerpt
    );

    server.abort();
    db.finish().await;
}
