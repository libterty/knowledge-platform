// Builds a synthetic repository with git commands and runs kb-graph against it. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use jsonschema::{Registry, Validator};
use kb_contract::schema_tag::decode;
use kb_contract::{
    CodeRevision, IngestRequest, MAX_CONTENT_BYTES, NonEmpty, Sensitivity, Source, Timestamp,
};
use kb_graph_cli::{BatchLimits, Meta, Options, run};
use serde_json::Value;

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
];
const COMMITTED_AT: &str = "2026-01-02T09:00:00Z";

const LIB: &str = "mod util;\npub fn run() { util::helper(); missing(); }\n";
const UTIL: &str = "pub fn helper() {}\n";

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

    fn write(&self, path: &str, bytes: &[u8]) {
        let full = self.repo.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(full, bytes).expect("write");
    }

    /// Commits everything written so far and returns the SHA.
    fn commit(&self) -> String {
        self.git(&["add", "--all", "--force"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "m"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn standard() -> (Self, String) {
        let fixture = Self::new();
        fixture.write("src/lib.rs", LIB.as_bytes());
        fixture.write("src/util.rs", UTIL.as_bytes());
        fixture.write("README.md", b"# docs\n");
        let sha = fixture.commit();
        (fixture, sha)
    }

    fn out(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn options(&self, sha: &str, out: &str) -> Options {
        Options {
            repo: self.repo.clone(),
            commit: sha.to_owned(),
            out_dir: self.out(out),
            meta: meta(),
            limits: BatchLimits::default(),
        }
    }
}

fn meta() -> Meta {
    let name = |text| NonEmpty::parse(text).expect("non-empty");
    let now = Timestamp::parse("2026-01-04T08:00:00Z").expect("time");
    Meta {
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
    }
}

fn contracts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/v1")
}

fn validator() -> Validator {
    let mut registry = Registry::new();
    for entry in std::fs::read_dir(contracts_dir()).expect("contracts") {
        let path = entry.expect("entry").path();
        if path.to_string_lossy().ends_with(".schema.json") {
            let schema: Value =
                serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("schema json");
            let id = schema["$id"].as_str().expect("$id").to_owned();
            registry = registry.add(&id, schema).expect("add");
        }
    }
    let registry = registry.prepare().expect("registry");
    let schema: Value = serde_json::from_slice(
        &std::fs::read(contracts_dir().join("ingest-request.schema.json")).expect("read"),
    )
    .expect("json");
    jsonschema::options()
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&schema)
        .expect("compiles")
}

fn read_batches(files: &[PathBuf]) -> Vec<(Value, IngestRequest)> {
    files
        .iter()
        .map(|path| {
            let value: Value =
                serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json");
            let request = decode::<IngestRequest>(&value).expect("contract");
            (value, request)
        })
        .collect()
}

fn names(paths: &[String]) -> Vec<&str> {
    paths.iter().map(String::as_str).collect()
}

#[test]
fn batches_validate_and_claims_equal_the_in_memory_build() {
    let (fixture, sha) = Fixture::standard();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let batches = read_batches(&summary.files);
    let schema = validator();
    assert_eq!(batches.len(), 1);
    assert!(schema.is_valid(&batches[0].0), "schema");

    let tree = kb_graph::Tree {
        revision: CodeRevision::parse(&sha).expect("sha"),
        files: vec![
            kb_graph::SourceFile {
                path: "src/lib.rs".into(),
                bytes: LIB.as_bytes().to_vec(),
            },
            kb_graph::SourceFile {
                path: "src/util.rs".into(),
                bytes: UTIL.as_bytes().to_vec(),
            },
        ],
    };
    let expected = kb_graph::build(&tree, &kb_graph::Config::default(), &mut Default::default());
    let items = &batches[0].1.items;
    let paths: Vec<&str> = items.iter().map(|i| i.object.native_id.as_str()).collect();
    assert_eq!(paths, ["src/lib.rs", "src/util.rs"]);
    for item in items {
        let want = expected.claims.get(item.object.native_id.as_str());
        assert_eq!(item.relations.as_ref(), want, "{}", item.object.native_id);
        assert_eq!(item.object.revision.as_str(), sha);
        assert_eq!(
            item.valid_from,
            Timestamp::parse(COMMITTED_AT).expect("time")
        );
    }
    assert!(summary.claims > 0);
    assert!(
        items[0]
            .relations
            .as_ref()
            .is_some_and(|r| r.iter().any(|c| c.relation_type.as_str() == "calls"))
    );
    let locator = items[0].locator.as_str();
    assert_eq!(
        locator,
        format!("https://git.example.invalid/org/repo/blob/{sha}/src/lib.rs")
    );
    assert!(items[0].content_digest.as_str().starts_with("sha256:"));
    assert_eq!(summary.skipped.other_language, 1);
}

#[test]
fn the_same_commit_gives_byte_identical_files() {
    let (fixture, sha) = Fixture::standard();
    let first = run(&fixture.options(&sha, "one")).expect("first");
    let second = run(&fixture.options(&sha, "two")).expect("second");
    assert_eq!(
        std::fs::read(&first.files[0]).expect("read"),
        std::fs::read(&second.files[0]).expect("read")
    );
}

#[test]
fn symlinks_and_submodules_are_skipped_and_reported() {
    let (fixture, _) = Fixture::standard();
    std::os::unix::fs::symlink("util.rs", fixture.repo.join("src/link.rs")).expect("symlink");
    fixture.git(&["add", "--all", "--force"]);
    let fake = "1".repeat(40);
    fixture.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{fake},vendor/sub"),
    ]);
    fixture.git(&["commit", "-q", "-m", "m"]);
    let sha = fixture.git(&["rev-parse", "HEAD"]);
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    assert_eq!(names(&summary.skipped.symlinks), ["src/link.rs"]);
    assert_eq!(names(&summary.skipped.submodules), ["vendor/sub"]);
    let items = &read_batches(&summary.files)[0].1.items;
    assert_eq!(items.len(), 2);
}

#[test]
fn large_and_non_utf8_rust_files_are_skipped_and_reported() {
    let (fixture, _) = Fixture::standard();
    fixture.write("big.rs", "// x\n".repeat(MAX_CONTENT_BYTES / 4).as_bytes());
    fixture.write("bin.rs", b"fn a() {}\n\xff\xfe");
    let sha = fixture.commit();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    assert_eq!(names(&summary.skipped.too_large), ["big.rs"]);
    assert_eq!(names(&summary.skipped.not_utf8), ["bin.rs"]);
    assert_eq!(summary.items, 2);
}

#[test]
fn a_missing_commit_is_a_clear_error_and_writes_nothing() {
    let (fixture, _) = Fixture::standard();
    let err = run(&fixture.options(&"a".repeat(40), "out")).expect_err("missing");
    let text = err.to_string();
    assert!(text.contains("not found"), "{text}");
    assert!(!fixture.out("out").exists());
}

#[test]
fn a_name_or_an_abbreviation_is_not_a_commit_sha() {
    let (fixture, sha) = Fixture::standard();
    for bad in ["HEAD", "main", &sha[..12], &sha.to_uppercase()] {
        let err = run(&fixture.options(bad, "out")).expect_err(bad);
        assert!(err.to_string().contains("full commit SHA"), "{bad}: {err}");
    }
}

#[test]
fn a_blob_sha_is_not_a_commit() {
    let (fixture, _) = Fixture::standard();
    let blob = fixture.git(&["rev-parse", "HEAD:src/lib.rs"]);
    let err = run(&fixture.options(&blob, "out")).expect_err("blob");
    assert!(err.to_string().contains("not found"), "{err}");
}

#[test]
fn grafts_are_refused() {
    let (fixture, sha) = Fixture::standard();
    std::fs::create_dir_all(fixture.repo.join(".git/info")).expect("mkdir");
    std::fs::write(fixture.repo.join(".git/info/grafts"), format!("{sha}\n")).expect("grafts");
    let err = run(&fixture.options(&sha, "out")).expect_err("grafts");
    assert!(err.to_string().contains("grafts"), "{err}");
}

#[test]
fn alternates_are_refused() {
    let (fixture, sha) = Fixture::standard();
    let info = fixture.repo.join(".git/objects/info");
    std::fs::create_dir_all(&info).expect("mkdir");
    std::fs::write(info.join("alternates"), "/elsewhere/objects\n").expect("alternates");
    let err = run(&fixture.options(&sha, "out")).expect_err("alternates");
    assert!(err.to_string().contains("alternate"), "{err}");
}

#[test]
fn a_non_empty_output_directory_is_refused() {
    let (fixture, sha) = Fixture::standard();
    std::fs::create_dir(fixture.out("out")).expect("mkdir");
    std::fs::write(fixture.out("out/old.json"), "{}").expect("write");
    let err = run(&fixture.options(&sha, "out")).expect_err("not empty");
    assert!(err.to_string().contains("not empty"), "{err}");
}

#[test]
fn a_replace_ref_does_not_change_what_is_read() {
    let (fixture, _) = Fixture::standard();
    let original = fixture.git(&["rev-parse", "HEAD:src/util.rs"]);
    let forged = Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(&fixture.repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(b"pub fn forged() {}\n")?;
            child.wait_with_output()
        })
        .expect("hash-object");
    let forged = String::from_utf8(forged.stdout)
        .expect("utf8")
        .trim()
        .to_owned();
    fixture.git(&["replace", &original, &forged]);
    let sha = fixture.git(&["rev-parse", "HEAD"]);
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let items = &read_batches(&summary.files)[0].1.items;
    let util = items
        .iter()
        .find(|i| i.object.native_id.as_str() == "src/util.rs")
        .expect("util");
    assert_eq!(util.content, UTIL);
}

#[test]
fn the_callers_git_environment_is_ignored() {
    let (fixture, sha) = Fixture::standard();
    // Another repository the caller's variables point at. Running git as told would read it.
    let decoy = Fixture::new();
    decoy.write("decoy.rs", b"pub fn decoy() {}\n");
    decoy.commit();
    let out = fixture.out("out");
    let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .arg(&fixture.repo)
        .args(["--commit", &sha, "--binding", "b", "--provider", "git"])
        .args(["--instance", "i", "--acl-version", "a"])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .args(["--now", "2026-01-04T08:00:00Z", "--out"])
        .arg(&out)
        .env("GIT_DIR", decoy.repo.join(".git"))
        .env("GIT_WORK_TREE", &decoy.repo)
        .env("GIT_OBJECT_DIRECTORY", decoy.repo.join(".git/objects"))
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            decoy.repo.join(".git/objects"),
        )
        .output()
        .expect("kb-graph");
    assert!(result.status.success(), "{result:?}");
    let summary: Value = serde_json::from_slice(&result.stdout).expect("summary json");
    assert_eq!(summary["items"], 2);
    assert_eq!(summary["revision"], sha);
    let written = std::fs::read_to_string(out.join("batch-0001.json")).expect("batch");
    assert!(written.contains("src/lib.rs"));
    assert!(!written.contains("decoy"));
}

#[test]
fn the_command_fails_with_exit_one_and_a_message_for_a_missing_commit() {
    let (fixture, _) = Fixture::standard();
    let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .arg(&fixture.repo)
        .args([
            "--commit",
            &"b".repeat(40),
            "--binding",
            "b",
            "--provider",
            "git",
        ])
        .args(["--instance", "i", "--acl-version", "a"])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .arg("--out")
        .arg(fixture.out("out"))
        .output()
        .expect("kb-graph");
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("not found"));
}

#[test]
fn batches_split_at_the_item_limit_and_keep_the_order() {
    let fixture = Fixture::new();
    for n in 0..5 {
        fixture.write(
            &format!("f{n}.rs"),
            format!("pub fn f{n}() {{}}\n").as_bytes(),
        );
    }
    let sha = fixture.commit();
    let mut options = fixture.options(&sha, "out");
    options.limits.max_items = 2;
    let summary = run(&options).expect("run");
    let sizes: Vec<usize> = read_batches(&summary.files)
        .iter()
        .map(|(_, b)| b.items.len())
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
    let schema = validator();
    for (value, _) in read_batches(&summary.files) {
        assert!(schema.is_valid(&value));
    }
}

#[test]
fn batches_split_at_the_byte_limit_and_one_oversized_item_is_an_error() {
    let fixture = Fixture::new();
    for n in 0..4 {
        fixture.write(
            &format!("f{n}.rs"),
            format!("pub fn f{n}() {{}}\n").as_bytes(),
        );
    }
    let sha = fixture.commit();
    let one = std::fs::read(run(&fixture.options(&sha, "probe")).expect("probe").files[0].clone())
        .expect("read")
        .len();
    let mut options = fixture.options(&sha, "out");
    // Room for about two items per request, never four.
    options.limits.max_bytes = one / 2 + 200;
    let summary = run(&options).expect("run");
    let batches = read_batches(&summary.files);
    assert!(batches.len() > 1, "{}", batches.len());
    for (_, batch) in &batches {
        let size = serde_json::to_vec(batch).expect("json").len();
        assert!(size <= options.limits.max_bytes, "{size}");
    }
    let total: usize = batches.iter().map(|(_, b)| b.items.len()).sum();
    assert_eq!(total, 4);

    let mut tiny = fixture.options(&sha, "tiny");
    tiny.limits.max_bytes = 100;
    let err = run(&tiny).expect_err("too small");
    assert!(
        err.to_string().contains("over the batch size limit"),
        "{err}"
    );
}

#[test]
fn a_commit_without_rust_files_writes_no_batch() {
    let fixture = Fixture::new();
    fixture.write("README.md", b"# x\n");
    let sha = fixture.commit();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    assert!(summary.files.is_empty());
    assert_eq!(summary.items, 0);
}

#[test]
fn a_path_with_special_characters_is_encoded_in_the_locator() {
    let fixture = Fixture::new();
    fixture.write("src/a b#c?.rs", b"pub fn a() {}\n");
    let sha = fixture.commit();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let item = &read_batches(&summary.files)[0].1.items[0];
    assert!(
        item.locator.as_str().ends_with("/src/a%20b%23c%3F.rs"),
        "{}",
        item.locator
    );
    assert_eq!(item.object.native_id.as_str(), "src/a b#c?.rs");
}
