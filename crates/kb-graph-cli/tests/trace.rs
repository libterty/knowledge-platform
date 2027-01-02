//! `kb-graph trace` on synthetic repositories. Every file here is made up. The isolation tests
//! repeat the ones of tests/build.rs for this command: it must read a repository as safely as a
//! build does.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::PathBuf;
use std::process::{Command, Output};

use kb_graph::TraceConfig;
use kb_graph_cli::{TraceOptions, run_trace};
use serde_json::Value;

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
];

const LIB: &str = "mod a;\nmod b;\nmod c;\n";
const A: &str = "pub fn leaf() {\n    let x = 1;\n}\n";
const A_CHANGED: &str = "pub fn leaf() {\n    let x = 2;\n}\n";
const B: &str = "pub fn mid() {\n    crate::a::leaf();\n}\n";
const C: &str = "pub fn top() {\n    crate::b::mid();\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn covers() {\n        super::top();\n        crate::a::leaf();\n    }\n}\n";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canon");
        let repo = root.join("repo");
        std::fs::create_dir(&repo).expect("mkdir");
        let fixture = Self {
            _dir: dir,
            root,
            repo,
        };
        fixture.git(&["init", "-q", "--initial-branch=main"]);
        fixture
    }

    fn git_output(&self, args: &[&str]) -> Output {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(ENV)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        out
    }

    fn git(&self, args: &[&str]) -> String {
        String::from_utf8(self.git_output(args).stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    fn write(&self, path: &str, text: &str) {
        let full = self.repo.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(full, text).expect("write");
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.repo.join(path)).expect("rm");
    }

    fn commit(&self) -> String {
        self.git(&["add", "--all", "--force"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "m"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The chain lib -> a <- b <- c, and a README. Returns the commit.
    fn chain(&self, a: &str) -> String {
        self.write("src/lib.rs", LIB);
        self.write("src/a.rs", a);
        self.write("src/b.rs", B);
        self.write("src/c.rs", C);
        self.write("README.md", "# docs\n");
        self.commit()
    }

    /// A program the repository's config could name. It records that it ran.
    fn tripwire(&self) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let marker = self.root.join("TRIPPED");
        let script = self.root.join("tripwire.sh");
        let body = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display());
        std::fs::write(&script, body).expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (script, marker)
    }

    fn options(&self, base: &str, head: &str) -> TraceOptions {
        TraceOptions {
            repo: self.repo.clone(),
            base: base.to_owned(),
            head: head.to_owned(),
            config: TraceConfig::default(),
            max_total_bytes: kb_graph_cli::DEFAULT_MAX_TOTAL_BYTES,
            max_tree_entries: kb_graph_cli::DEFAULT_MAX_TREE_ENTRIES,
            git_timeout: kb_graph_cli::DEFAULT_GIT_TIMEOUT,
        }
    }

    fn binary(&self, base: &str, head: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kb-graph"));
        command
            .args(["trace"])
            .arg(&self.repo)
            .args(["--base", base, "--head", head]);
        command
    }
}

fn json(out: &Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).expect("one JSON document")
}

fn symbol<'a>(trace: &'a Value, id: &str) -> &'a Value {
    trace["changed_symbols"]
        .as_array()
        .expect("array")
        .iter()
        .find(|s| s["symbol"] == id)
        .unwrap_or_else(|| panic!("{id} not in {trace}"))
}

fn consumers(symbol: &Value, list: &str) -> Vec<String> {
    symbol[list]
        .as_array()
        .expect("array")
        .iter()
        .map(|h| {
            format!(
                "{} {} {}:{}",
                h["depth"], h["consumer"]["id"], h["path"], h["line_start"]
            )
            .replace('"', "")
        })
        .collect()
}

#[test]
fn the_command_prints_the_trace_of_a_change_between_two_commits() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    fixture.write("README.md", "# docs, changed\n");
    let head = fixture.commit();
    let out = fixture.binary(&base, &head).output().expect("kb-graph");
    let trace = json(&out);
    assert_eq!(trace["format"], "kb-graph-trace/v1");
    assert_eq!(
        (trace["base"].as_str(), trace["head"].as_str()),
        (Some(base.as_str()), Some(head.as_str()))
    );
    let leaf = symbol(&trace, "src/a.rs::leaf");
    assert_eq!(leaf["change"], "modified");
    assert_eq!(
        consumers(leaf, "consumers"),
        ["1 src/b.rs::mid src/b.rs:2", "2 src/c.rs::top src/c.rs:2"]
    );
    assert_eq!(leaf["consumers"][0]["revision"], head.as_str());
    assert_eq!(leaf["consumers"][0]["resolution"], "resolved");
    assert_eq!(
        consumers(leaf, "tests"),
        // Directly (line 9), and through top (line 8), three hops from leaf.
        [
            "1 src/c.rs::tests::covers src/c.rs:9",
            "3 src/c.rs::tests::covers src/c.rs:8"
        ]
    );
    // The README changed and is not Rust: the trace says it did not look.
    let gaps = trace["unanalyzed"].as_array().expect("array");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["path"], "README.md");
    assert!(out.stderr.is_empty());
}

#[test]
fn a_deleted_function_and_a_deleted_file_are_traced_in_the_base_commit() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", "pub fn kept() {}\n");
    fixture.remove("src/c.rs");
    fixture.write("src/lib.rs", "mod a;\nmod b;\n");
    let head = fixture.commit();
    let trace = json(&fixture.binary(&base, &head).output().expect("kb-graph"));
    let leaf = symbol(&trace, "src/a.rs::leaf");
    assert_eq!(
        (&leaf["change"], &leaf["traced_in"]),
        (&Value::from("removed"), &Value::from("base"))
    );
    assert_eq!(leaf["consumers"][0]["revision"], base.as_str());
    assert_eq!(symbol(&trace, "src/c.rs::top")["change"], "removed");
    assert_eq!(symbol(&trace, "src/a.rs::kept")["change"], "added");
}

#[test]
fn a_renamed_file_is_its_old_path_removed_and_its_new_path_added() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.git(&["mv", "src/a.rs", "src/a2.rs"]);
    fixture.write("src/lib.rs", "mod a2;\nmod b;\nmod c;\n");
    let head = fixture.commit();
    let trace = json(&fixture.binary(&base, &head).output().expect("kb-graph"));
    let old = symbol(&trace, "src/a.rs::leaf");
    assert_eq!(old["change"], "removed");
    assert_eq!(consumers(old, "consumers")[0], "1 src/b.rs::mid src/b.rs:2");
    assert_eq!(symbol(&trace, "src/a2.rs::leaf")["change"], "added");
}

#[test]
fn the_same_commit_twice_gives_an_empty_trace_and_the_same_bytes_every_time() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    let empty = json(&fixture.binary(&base, &base).output().expect("kb-graph"));
    assert_eq!(empty["changed_symbols"], serde_json::json!([]));
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let first = fixture.binary(&base, &head).output().expect("kb-graph");
    let second = fixture.binary(&base, &head).output().expect("kb-graph");
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn depth_and_hop_limits_are_options() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let mut command = fixture.binary(&base, &head);
    let trace = json(
        &command
            .args(["--max-depth", "1"])
            .output()
            .expect("kb-graph"),
    );
    let leaf = symbol(&trace, "src/a.rs::leaf");
    assert_eq!(consumers(leaf, "consumers"), ["1 src/b.rs::mid src/b.rs:2"]);
    assert_eq!(leaf["depth_limited"], true);
    let mut command = fixture.binary(&base, &head);
    let trace = json(
        &command
            .args(["--max-hops", "1"])
            .output()
            .expect("kb-graph"),
    );
    assert_eq!(symbol(&trace, "src/a.rs::leaf")["truncated"], true);
}

#[test]
fn a_name_or_an_abbreviation_is_not_a_commit_and_a_missing_commit_is_an_error() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    for bad in ["HEAD", "main", &base[..12]] {
        let out = fixture.binary(&base, bad).output().expect("kb-graph");
        assert_eq!(out.status.code(), Some(1), "{bad}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("full commit SHA"));
        assert!(out.stdout.is_empty());
    }
    let missing = "f".repeat(40);
    let out = fixture.binary(&base, &missing).output().expect("kb-graph");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not found"));
    let usage = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .args(["trace"])
        .arg(&fixture.repo)
        .args(["--base", &base])
        .output()
        .expect("kb-graph");
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn no_diff_driver_of_the_repository_runs() {
    let fixture = Fixture::new();
    let (script, marker) = fixture.tripwire();
    let base = fixture.chain(A);
    fixture.git(&["config", "diff.external", &script.display().to_string()]);
    fixture.git(&[
        "config",
        "diff.evil.textconv",
        &script.display().to_string(),
    ]);
    fixture.write(".gitattributes", "*.rs diff=evil\n");
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    json(&fixture.binary(&base, &head).output().expect("kb-graph"));
    assert!(!marker.exists(), "a program named by the repository ran");
}

#[test]
fn grafts_alternates_and_partial_clones_are_refused() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let (script, marker) = fixture.tripwire();
    fixture.git(&["config", "core.repositoryformatversion", "1"]);
    fixture.git(&["config", "extensions.partialClone", "origin"]);
    fixture.git(&["config", "remote.origin.promisor", "true"]);
    fixture.git(&[
        "config",
        "remote.origin.url",
        &format!("ext::{}", script.display()),
    ]);
    let err = run_trace(&fixture.options(&base, &head)).expect_err("partial clone");
    assert!(err.to_string().contains("partial clone"), "{err}");
    assert!(!marker.exists(), "a promisor remote program ran");
    fixture.git(&["config", "--unset", "extensions.partialClone"]);
    fixture.git(&["config", "--unset", "remote.origin.promisor"]);
    std::fs::write(fixture.repo.join(".git/info/grafts"), format!("{head}\n")).expect("grafts");
    let err = run_trace(&fixture.options(&base, &head)).expect_err("grafts");
    assert!(err.to_string().contains("grafts"), "{err}");
    std::fs::remove_file(fixture.repo.join(".git/info/grafts")).expect("rm");
    let info = fixture.repo.join(".git/objects/info");
    std::fs::create_dir_all(&info).expect("mkdir");
    std::fs::write(info.join("alternates"), "/elsewhere/objects\n").expect("alternates");
    let err = run_trace(&fixture.options(&base, &head)).expect_err("alternates");
    assert!(err.to_string().contains("alternate"), "{err}");
}

#[test]
fn a_symlinked_object_store_is_refused() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::rename(fixture.repo.join(".git/objects"), &elsewhere).expect("move");
    std::os::unix::fs::symlink(&elsewhere, fixture.repo.join(".git/objects")).expect("link");
    let err = run_trace(&fixture.options(&base, &base)).expect_err("symlinked objects");
    assert!(err.to_string().contains("symlink"), "{err}");
}

#[test]
fn the_callers_git_environment_and_relative_path_entries_are_ignored() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let decoy = Fixture::new();
    decoy.write("decoy.rs", "pub fn decoy() {}\n");
    decoy.commit();
    let (script, marker) = fixture.tripwire();
    std::fs::copy(&script, fixture.repo.join("git")).expect("plant");
    let path = std::env::var("PATH").expect("PATH");
    let out = fixture
        .binary(&base, &head)
        .current_dir(&fixture.repo)
        .env("GIT_DIR", decoy.repo.join(".git"))
        .env("GIT_WORK_TREE", &decoy.repo)
        .env("GIT_OBJECT_DIRECTORY", decoy.repo.join(".git/objects"))
        .env("PATH", format!(".::relative/bin:{path}"))
        .output()
        .expect("kb-graph");
    let trace = json(&out);
    assert!(!marker.exists(), "the planted git ran");
    assert_eq!(symbol(&trace, "src/a.rs::leaf")["change"], "modified");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("decoy"));
}

#[test]
fn a_replace_ref_does_not_change_what_is_traced() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let original = fixture.git(&["rev-parse", &format!("{head}:src/a.rs")]);
    let other = fixture.git(&["rev-parse", &format!("{base}:src/b.rs")]);
    fixture.git(&["replace", &original, &other]);
    let trace = run_trace(&fixture.options(&base, &head)).expect("trace");
    let names: Vec<&str> = trace
        .changed_symbols
        .iter()
        .map(|s| s.symbol.as_str())
        .collect();
    assert_eq!(names, ["src/a.rs::leaf"]);
}

#[test]
fn a_git_call_that_hangs_is_killed_at_the_time_limit() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    let fifo = fixture.root.join("stuck.fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success()
    );
    fixture.git(&["config", "include.path", &fifo.display().to_string()]);
    let mut options = fixture.options(&base, &base);
    options.git_timeout = std::time::Duration::from_secs(1);
    let started = std::time::Instant::now();
    let err = run_trace(&options).expect_err("hang");
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn the_source_cap_and_the_entry_cap_apply_to_both_commits() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.write("src/a.rs", A_CHANGED);
    let head = fixture.commit();
    let mut options = fixture.options(&base, &head);
    options.max_total_bytes = 10;
    let err = run_trace(&options).expect_err("byte cap");
    assert!(err.to_string().contains("limit"), "{err}");
    let mut options = fixture.options(&base, &head);
    options.max_tree_entries = 2;
    let err = run_trace(&options).expect_err("entry cap");
    assert!(err.to_string().contains("more than 2 entries"), "{err}");
}

#[test]
fn a_changed_rust_file_over_the_content_limit_is_a_gap_not_silence() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    let big = format!("// {}\npub fn leaf() {{}}\n", "x".repeat(600 * 1024));
    fixture.write("src/a.rs", &big);
    let head = fixture.commit();
    let trace = run_trace(&fixture.options(&base, &head)).expect("trace");
    let gap = trace
        .unanalyzed
        .iter()
        .find(|g| g.path == "src/a.rs")
        .expect("a gap for the big file");
    assert_eq!(gap.side, Some(kb_graph::Side::Head));
    // Unread is not deleted: the symbols of the file at base are not reported as removed.
    assert!(
        trace.changed_symbols.is_empty(),
        "{:?}",
        trace.changed_symbols
    );
}

#[test]
fn a_changed_symlink_and_an_oversized_depth_are_not_silent() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    std::os::unix::fs::symlink("a.rs", fixture.repo.join("src/link.rs")).expect("link");
    let head = fixture.commit();
    let trace = run_trace(&fixture.options(&base, &head)).expect("trace");
    let gap = trace.unanalyzed.iter().find(|g| g.path == "src/link.rs");
    assert!(gap.is_some(), "{:?}", trace.unanalyzed);
    let out = fixture
        .binary(&base, &head)
        .args(["--max-depth", "65"])
        .output()
        .expect("kb-graph");
    assert_eq!(out.status.code(), Some(2));
}

/// Every file under `dir` with its bytes, so a run can be shown to have written nothing.
fn snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), std::fs::read(&path).expect("read"));
            }
        }
    }
    files
}

fn symbol_ids(trace: &Value) -> Vec<String> {
    trace["changed_symbols"]
        .as_array()
        .expect("array")
        .iter()
        .map(|s| s["symbol"].as_str().expect("id").to_owned())
        .collect()
}

/// #7, criterion 3: two pull requests on one repository, traced at the same time, do not touch
/// each other. Each trace is what it is when run alone, names only its own head, and no run
/// writes anything: not into the repository, not beside it.
#[test]
fn two_pull_requests_traced_at_the_same_time_share_nothing() {
    let fixture = Fixture::new();
    let base = fixture.chain(A);
    fixture.git(&["checkout", "-q", "-b", "pr-one"]);
    fixture.write("src/a.rs", A_CHANGED);
    let one = fixture.commit();
    fixture.git(&["checkout", "-q", &base]);
    fixture.git(&["checkout", "-q", "-b", "pr-two"]);
    fixture.write(
        "src/b.rs",
        "pub fn mid() {\n    crate::a::leaf();\n    let y = 1;\n}\n",
    );
    fixture.write("src/only_two.rs", "pub fn extra() {}\n");
    let two = fixture.commit();

    let before = snapshot(&fixture.root);
    let alone_one = fixture.binary(&base, &one).output().expect("kb-graph");
    let alone_two = fixture.binary(&base, &two).output().expect("kb-graph");
    let children: Vec<_> = (0..4)
        .flat_map(|_| [&one, &two])
        .map(|head| {
            fixture
                .binary(&base, head)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn")
        })
        .collect();
    let outputs: Vec<Output> = children
        .into_iter()
        .map(|child| child.wait_with_output().expect("wait"))
        .collect();
    for pair in outputs.chunks(2) {
        assert_eq!(pair[0].stdout, alone_one.stdout);
        assert_eq!(pair[1].stdout, alone_two.stdout);
    }
    let (trace_one, trace_two) = (json(&alone_one), json(&alone_two));
    assert_eq!(trace_one["head"], one.as_str());
    assert_eq!(trace_two["head"], two.as_str());
    let (text_one, text_two) = (trace_one.to_string(), trace_two.to_string());
    assert!(!text_one.contains(&two) && !text_one.contains("only_two"));
    assert!(!text_two.contains(&one) && text_two.contains("only_two"));
    assert_ne!(symbol_ids(&trace_one), symbol_ids(&trace_two));
    assert!(outputs.iter().all(|out| out.stderr.is_empty()));
    assert!(before == snapshot(&fixture.root), "a trace wrote a file");
}

#[test]
fn a_changed_publisher_lists_its_subscribers_as_inferred_consumers() {
    let fixture = Fixture::new();
    fixture.write("src/lib.rs", "mod p;\nmod s;\n");
    fixture.write(
        "src/p.rs",
        "pub fn create() {\n    bus.publish(\"order.created\");\n}\n",
    );
    fixture.write(
        "src/s.rs",
        "pub fn on_created() {\n    bus.subscribe(\"order.created\", h);\n}\npub fn dynamic(n: &str) {\n    bus.subscribe(n, h);\n}\n",
    );
    let base = fixture.commit();
    fixture.write(
        "src/p.rs",
        "pub fn create() {\n    let x = 1;\n    bus.publish(\"order.created\");\n}\n",
    );
    let head = fixture.commit();
    let out = fixture.binary(&base, &head).output().expect("kb-graph");
    let trace = json(&out);
    let create = symbol(&trace, "src/p.rs::create");
    assert_eq!(
        consumers(create, "consumers"),
        ["1 src/s.rs::on_created src/s.rs:2"]
    );
    let hop = &create["consumers"][0];
    assert_eq!(hop["resolution"], "inferred");
    assert_eq!(hop["relation"], "subscribes");
    assert_eq!(hop["consumes"]["id"], "event:order.created");
    assert_eq!(create["possible"][0]["from"]["id"], "src/s.rs::dynamic");
    assert_eq!(create["possible"][0]["resolution"], "unknown");
    // Same bytes every time.
    let again = fixture.binary(&base, &head).output().expect("kb-graph");
    assert_eq!(out.stdout, again.stdout);
}

#[test]
fn a_changed_contract_file_lists_the_code_that_names_it() {
    let fixture = Fixture::new();
    fixture.write(
        "src/lib.rs",
        "pub fn load() {\n    read(\"schemas/order.schema.json\");\n}\n",
    );
    fixture.write(
        "schemas/order.schema.json",
        "{\n  \"type\": \"object\"\n}\n",
    );
    fixture.write(
        "schemas/parent.schema.json",
        "{\n  \"$ref\": \"order.schema.json\"\n}\n",
    );
    fixture.write("data/plain.json", "{\"a\": 1}\n");
    let base = fixture.commit();
    fixture.write("schemas/order.schema.json", "{\n  \"type\": \"array\"\n}\n");
    fixture.write("data/plain.json", "{\"a\": 2}\n");
    let head = fixture.commit();
    let out = fixture.binary(&base, &head).output().expect("kb-graph");
    let trace = json(&out);
    let contracts = trace["changed_contracts"].as_array().expect("array");
    assert_eq!(contracts.len(), 1, "{trace}");
    let order = &contracts[0];
    assert_eq!(order["path"], "schemas/order.schema.json");
    assert_eq!(order["contract"], "contract:schemas/order.schema.json");
    assert_eq!(
        consumers(order, "consumers"),
        [
            "1 contract:schemas/parent.schema.json schemas/parent.schema.json:2",
            "1 src/lib.rs::load src/lib.rs:2",
        ]
    );
    assert_eq!(order["consumers"][1]["resolution"], "inferred");
    assert_eq!(order["consumers"][1]["relation"], "references");
    // Plain JSON that changed is data we read: no gap.
    assert!(
        trace["unanalyzed"].as_array().expect("array").is_empty(),
        "{trace}"
    );
    let again = fixture.binary(&base, &head).output().expect("kb-graph");
    assert_eq!(out.stdout, again.stdout);
}

#[test]
fn a_contract_that_is_over_the_content_limit_is_a_gap() {
    let fixture = Fixture::new();
    fixture.write("src/lib.rs", "pub fn f() {}\n");
    fixture.write("schemas/a.schema.json", "{}\n");
    let base = fixture.commit();
    let big = format!("{{\"pad\": \"{}\"}}\n", "x".repeat(600 * 1024));
    fixture.write("schemas/a.schema.json", &big);
    let head = fixture.commit();
    let trace = json(&fixture.binary(&base, &head).output().expect("kb-graph"));
    let gaps = trace["unanalyzed"].as_array().expect("array");
    assert_eq!(gaps.len(), 1, "{trace}");
    assert_eq!(gaps[0]["path"], "schemas/a.schema.json");
}
