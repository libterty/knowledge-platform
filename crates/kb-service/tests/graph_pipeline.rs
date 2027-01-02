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
use axum::http::StatusCode;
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

const LIB: &str = "mod util;\npub fn run() { util::helper(); missing(); }\n";
const UTIL: &str = "pub fn helper() {}\n";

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
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        // An inherited GIT_DIR, GIT_WORK_TREE, GIT_INDEX_FILE or the like would point git away
        // from the fixture.
        for (name, _) in
            std::env::vars_os().filter(|(n, _)| n.to_string_lossy().starts_with("GIT_"))
        {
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
    };
    git(&["init", "-q", "--initial-branch=main"]);
    git(&["add", "--all"]);
    git(&["commit", "-q", "-m", "m"]);
    git(&["rev-parse", "HEAD"])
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
    };
    tokio::task::spawn_blocking(move || kb_graph_post::post_all(&options).unwrap())
        .await
        .unwrap()
}

async fn count(db: &TestDb, table: &str) -> i64 {
    let sql = match table {
        "evidence" => "SELECT count(*) FROM evidence",
        "claim_sets" => "SELECT count(*) FROM claim_sets",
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
            unchanged: 0
        }
    );
    let (evidence, sets) = (count(&db, "evidence").await, count(&db, "claim_sets").await);
    assert_eq!(evidence, 2);
    assert_eq!(sets, 2);

    // Posting the same directory again is answered unchanged and writes nothing.
    let again = post_dir(&out, &url, &token_file).await;
    assert_eq!(
        again,
        Report {
            batches: 1,
            items: 2,
            created: 0,
            unchanged: 2
        }
    );
    assert_eq!(count(&db, "evidence").await, evidence);
    assert_eq!(count(&db, "claim_sets").await, sets);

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
async fn a_token_the_service_does_not_know_is_refused_on_the_first_batch() {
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
    };
    let err = tokio::task::spawn_blocking(move || kb_graph_post::post_all(&options))
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("401 unauthorized"), "{err}");
    assert!(err.contains("0 of 1 batches were accepted"), "{err}");
    assert!(!err.contains("not-a-known-token"), "{err}");
    assert_eq!(count(&db, "evidence").await, 0);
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
