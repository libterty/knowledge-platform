//! `manifest.json` in the output directory (#138): the commit of the build and, only when the
//! build verified it, the commit it follows. Every repository here is made up.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use kb_contract::{NonEmpty, Sensitivity, Source, Timestamp};
use kb_graph_cli::{BatchLimits, CacheOptions, Meta, Options, Reason, run};
use serde_json::{Value, json};

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
];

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

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .envs(std::env::vars().filter(|(key, _)| !key.starts_with("GIT_")))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(ENV)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    /// A commit whose `src/lib.rs` holds `body`.
    fn commit(&self, body: &str) -> String {
        let path = self.repo.join("src/lib.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        self.git(&["add", "--all", "--force"]);
        self.git(&["commit", "-q", "-m", "m"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn options(&self, sha: &str, out: &str, previous: Option<&str>, cache: bool) -> Options {
        let name = |text| NonEmpty::parse(text).expect("non-empty");
        let now = Timestamp::parse("2026-01-04T08:00:00Z").expect("time");
        Options {
            repo: self.repo.clone(),
            commit: sha.to_owned(),
            out_dir: self.root.join(out),
            meta: Meta {
                binding: name("git-main"),
                source: Source {
                    provider: name("git"),
                    instance: name("git.example.invalid"),
                },
                locator_base: "https://git.example.invalid/org/repo/blob".to_owned(),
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
            previous: previous.map(str::to_owned),
            cache: cache.then(|| CacheOptions {
                dir: self.root.join("cache"),
                max_bytes: kb_graph_cli::DEFAULT_CACHE_MAX_BYTES,
            }),
        }
    }

    fn manifest(&self, out: &str) -> Value {
        let bytes = std::fs::read(self.root.join(out).join("manifest.json")).expect("manifest");
        serde_json::from_slice(&bytes).expect("json")
    }
}

#[test]
fn a_build_of_a_verified_descendant_names_its_previous_commit() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let second = fixture.commit("pub fn f() { let _a = 1; }\n");
    run(&fixture.options(&first, "seed", None, true)).expect("seed");
    run(&fixture.options(&second, "out", Some(&first), true)).expect("built");
    assert_eq!(
        fixture.manifest("out"),
        json!({"schema": "kb-graph-manifest/v1", "commit": second, "previous": first})
    );
}

#[test]
fn a_build_without_previous_names_only_its_commit() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    run(&fixture.options(&first, "out", None, true)).expect("built");
    assert_eq!(
        fixture.manifest("out"),
        json!({"schema": "kb-graph-manifest/v1", "commit": first})
    );
}

#[test]
fn a_previous_that_is_not_an_ancestor_is_not_recorded() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let abandoned = fixture.commit("pub fn f() { let _x = 1; }\n");
    fixture.git(&["reset", "-q", "--hard", &first]);
    let second = fixture.commit("pub fn f() { let _y = 2; }\n");
    run(&fixture.options(&second, "out", Some(&abandoned), true)).expect("built");
    assert_eq!(
        fixture.manifest("out"),
        json!({"schema": "kb-graph-manifest/v1", "commit": second})
    );
}

#[test]
fn a_previous_the_repository_does_not_have_is_not_recorded() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    run(&fixture.options(&first, "out", Some(&"1".repeat(40)), true)).expect("built");
    assert!(fixture.manifest("out").get("previous").is_none());
}

#[test]
fn a_shallow_repository_records_no_previous() {
    let fixture = Fixture::new();
    fixture.commit("pub fn f() {}\n");
    fixture.commit("pub fn f() { let _a = 1; }\n");
    let head = fixture.commit("pub fn f() { let _a = 2; }\n");
    let previous = fixture.git(&["rev-parse", "HEAD~1"]);
    let shallow = fixture.root.join("shallow");
    let url = format!("file://{}", fixture.repo.display());
    fixture.git(&[
        "-c",
        "protocol.file.allow=always",
        "clone",
        "-q",
        "--depth",
        "2",
        &url,
        shallow.to_str().unwrap(),
    ]);
    let mut options = fixture.options(&head, "out", Some(&previous), true);
    options.repo = shallow;
    run(&options).expect("built");
    assert!(fixture.manifest("out").get("previous").is_none());
}

#[test]
fn a_changed_manifest_file_is_a_full_build_but_the_ancestry_is_still_recorded() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    std::fs::write(fixture.repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let second = fixture.commit("pub fn f() {}\n");
    let built = run(&fixture.options(&second, "out", Some(&first), true)).expect("built");
    assert_eq!(built.update.reason.as_str(), "config_changed");
    assert_eq!(fixture.manifest("out")["previous"], first);
}

#[test]
fn a_verified_previous_is_recorded_without_a_cache_too() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let second = fixture.commit("pub fn f() { let _a = 1; }\n");
    let built = run(&fixture.options(&second, "out", Some(&first), false)).expect("built");
    assert_eq!(built.update.reason.as_str(), "no_cache");
    assert_eq!(fixture.manifest("out")["previous"], first);
}

#[test]
fn a_build_with_no_items_still_writes_the_manifest() {
    let fixture = Fixture::new();
    std::fs::write(fixture.repo.join("README.md"), "# docs\n").unwrap();
    fixture.git(&["add", "--all"]);
    fixture.git(&["commit", "-q", "-m", "m"]);
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let built = run(&fixture.options(&head, "out", None, false)).expect("built");
    assert_eq!(built.items, 0);
    assert!(built.files.is_empty());
    assert_eq!(fixture.manifest("out")["commit"], head);
}

#[test]
fn the_manifest_is_private_like_the_batches_and_sits_beside_them() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    run(&fixture.options(&first, "out", None, false)).expect("built");
    let path = fixture.root.join("out/manifest.json");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut names: Vec<String> = std::fs::read_dir(fixture.root.join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["batch-0001.json", "manifest.json"]);
}

#[test]
fn without_a_cache_the_summary_says_why_previous_is_not_in_the_manifest() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let abandoned = fixture.commit("pub fn f() { let _x = 1; }\n");
    fixture.git(&["reset", "-q", "--hard", &first]);
    let second = fixture.commit("pub fn f() { let _y = 2; }\n");

    // Not an ancestor, no cache: the reason is still `no_cache`, and the manifest has no previous.
    let built = run(&fixture.options(&second, "a", Some(&abandoned), false)).expect("built");
    assert_eq!(built.update.reason.as_str(), "no_cache");
    assert!(built.update.previous_recorded().is_none());
    assert_eq!(
        built.update.not_recorded_reason().map(Reason::as_str),
        Some("previous_not_ancestor")
    );

    // Missing.
    let built = run(&fixture.options(&second, "b", Some(&"1".repeat(40)), false)).expect("built");
    assert_eq!(
        built.update.not_recorded_reason().map(Reason::as_str),
        Some("previous_missing")
    );

    // No previous at all, and a verified one.
    let built = run(&fixture.options(&second, "c", None, false)).expect("built");
    assert_eq!(
        built.update.not_recorded_reason().map(Reason::as_str),
        Some("no_previous")
    );
    let built = run(&fixture.options(&second, "d", Some(&first), false)).expect("built");
    assert!(built.update.not_recorded_reason().is_none());
    assert_eq!(
        built.update.previous_recorded().map(|p| p.as_str()),
        Some(first.as_str())
    );
}

#[test]
fn a_shallow_repository_without_a_cache_says_so_in_the_summary() {
    let fixture = Fixture::new();
    fixture.commit("pub fn f() {}\n");
    fixture.commit("pub fn f() { let _a = 1; }\n");
    let head = fixture.commit("pub fn f() { let _a = 2; }\n");
    let previous = fixture.git(&["rev-parse", "HEAD~1"]);
    let shallow = fixture.root.join("shallow");
    let url = format!("file://{}", fixture.repo.display());
    fixture.git(&[
        "-c",
        "protocol.file.allow=always",
        "clone",
        "-q",
        "--depth",
        "2",
        &url,
        shallow.to_str().unwrap(),
    ]);
    let mut options = fixture.options(&head, "out", Some(&previous), false);
    options.repo = shallow;
    let built = run(&options).expect("built");
    assert_eq!(built.update.reason.as_str(), "no_cache");
    assert_eq!(
        built.update.not_recorded_reason().map(Reason::as_str),
        Some("shallow_repository")
    );
    assert!(fixture.manifest("out").get("previous").is_none());
}

#[test]
fn the_json_summary_says_whether_previous_went_into_the_manifest_and_why_not() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let second = fixture.commit("pub fn f() { let _a = 1; }\n");
    let summary = |previous: &str, out: &str| -> Value {
        let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
            .arg(&fixture.repo)
            .args(["--commit", &second, "--binding", "b", "--provider", "git"])
            .args(["--instance", "i", "--acl-version", "a"])
            .args(["--previous", previous])
            .args(["--locator-base", "https://git.example.invalid/r/blob"])
            .arg("--cache-dir")
            .arg(fixture.root.join("cache"))
            .arg("--out")
            .arg(fixture.root.join(out))
            .output()
            .expect("kb-graph");
        assert!(result.status.success(), "{result:?}");
        serde_json::from_slice(&result.stdout).expect("json")
    };
    let recorded = summary(&first, "ok");
    assert_eq!(recorded["update"]["previous_recorded"], true);
    assert_eq!(
        recorded["update"]["previous_not_recorded_reason"],
        Value::Null
    );
    let missing = summary(&"1".repeat(40), "missing");
    assert_eq!(missing["update"]["previous_recorded"], false);
    assert_eq!(
        missing["update"]["previous_not_recorded_reason"],
        "previous_missing"
    );
}

#[test]
fn a_previous_whose_tree_is_over_the_cap_is_still_recorded_when_it_is_an_ancestor() {
    let fixture = Fixture::new();
    let names: Vec<String> = (0..12).map(|n| format!("f{n}.txt")).collect();
    for name in &names {
        std::fs::write(fixture.repo.join(name), "x\n").unwrap();
    }
    let first = fixture.commit("pub fn f() {}\n");
    let mut remove = vec!["rm", "-q"];
    remove.extend(names.iter().map(String::as_str));
    fixture.git(&remove);
    let second = fixture.commit("pub fn f() { let _a = 1; }\n");
    let mut options = fixture.options(&second, "out", Some(&first), true);
    options.max_tree_entries = 6;
    let built = run(&options).expect("built");
    // Nothing is reused, because what changed cannot be listed, but the history was checked.
    assert_eq!(built.update.reason.as_str(), "previous_unreadable");
    assert_eq!(fixture.manifest("out")["previous"], first);
    assert!(built.update.not_recorded_reason().is_none());
}

#[test]
fn the_command_line_takes_previous_without_a_cache_and_records_it() {
    let fixture = Fixture::new();
    let first = fixture.commit("pub fn f() {}\n");
    let second = fixture.commit("pub fn f() { let _a = 1; }\n");
    let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .arg(&fixture.repo)
        .args(["--commit", &second, "--binding", "b", "--provider", "git"])
        .args(["--instance", "i", "--acl-version", "a"])
        .args(["--previous", &first])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .arg("--out")
        .arg(fixture.root.join("out"))
        .output()
        .expect("kb-graph");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fixture.manifest("out"),
        json!({"schema": "kb-graph-manifest/v1", "commit": second, "previous": first})
    );
    let summary: Value = serde_json::from_slice(&result.stdout).expect("json");
    assert_eq!(summary["update"]["reason"], "no_cache");
    assert_eq!(summary["update"]["previous_recorded"], true);
}
