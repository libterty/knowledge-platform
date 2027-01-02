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
            max_total_bytes: kb_graph_cli::DEFAULT_MAX_TOTAL_BYTES,
            max_tree_entries: kb_graph_cli::DEFAULT_MAX_TREE_ENTRIES,
            git_timeout: kb_graph_cli::DEFAULT_GIT_TIMEOUT,
            previous: None,
            cache: None,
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
        unread: Vec::new(),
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

/// Two contracts, the code that names one, and the JSON that is not a contract or cannot be read.
fn contract_repo() -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.write(
        "src/lib.rs",
        b"pub fn load() {\n    read(\"schemas/order.schema.json\");\n}\n",
    );
    fixture.write("schemas/order.schema.json", b"{\"$id\": \"urn:order\"}\n");
    fixture.write(
        "schemas/parent.schema.json",
        b"{\n  \"$ref\": \"order.schema.json\"\n}\n",
    );
    fixture.write("data/plain.json", b"{\"a\": 1}\n");
    fixture.write("data/broken.json", b"{\"a\": ");
    fixture.write("data/latin.json", &[b'{', 0xff, b'}']);
    let huge = format!("{{\"pad\": \"{}\"}}\n", "x".repeat(MAX_CONTENT_BYTES));
    fixture.write("data/huge.json", huge.as_bytes());
    // Named or written like a schema: these are gaps. The ones above are not.
    fixture.write("schemas/broken.schema.json", b"{\"a\": ");
    fixture.write("schemas/latin.schema.json", &[b'{', 0xff, b'}']);
    fixture.write("schemas/huge.schema.json", huge.as_bytes());
    fixture.write("data/hinted.json", b"{\"$id\": \"x\",\n");
    fixture.write("README.md", b"# docs\n");
    let sha = fixture.commit();
    (fixture, sha)
}

#[test]
fn contract_files_are_sent_as_file_items_with_their_references() {
    let (fixture, sha) = contract_repo();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let batches = read_batches(&summary.files);
    assert!(validator().is_valid(&batches[0].0), "schema");
    let items = &batches[0].1.items;
    let paths: Vec<&str> = items.iter().map(|i| i.object.native_id.as_str()).collect();
    assert_eq!(
        paths,
        [
            "schemas/order.schema.json",
            "schemas/parent.schema.json",
            "src/lib.rs"
        ]
    );
    assert!(
        items
            .iter()
            .all(|i| i.object.object_type.as_str() == "file")
    );
    let edges = |item: usize| -> Vec<String> {
        let claims = items[item].relations.as_ref().expect("relations");
        claims
            .iter()
            .filter(|c| c.relation_type.as_str() == "references")
            .map(|c| format!("{}:{} -> {}:{}", c.from.kind, c.from.id, c.to.kind, c.to.id))
            .collect()
    };
    assert_eq!(edges(0), Vec::<String>::new());
    assert_eq!(
        edges(1),
        ["file:schemas/parent.schema.json -> file:schemas/order.schema.json"]
    );
    assert_eq!(
        edges(2),
        ["symbol:src/lib.rs::load -> file:schemas/order.schema.json"]
    );
}

#[test]
fn json_that_is_not_a_contract_or_cannot_be_read_is_named_in_the_summary() {
    let (fixture, sha) = contract_repo();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    // Plain JSON is data: valid, invalid or too large, it is no gap and gets its own counts. JSON
    // that is named like a schema or shows a `$id` or `$schema` key is a gap when unreadable.
    assert_eq!(
        names(&summary.skipped.too_large),
        ["schemas/huge.schema.json"]
    );
    assert_eq!(
        names(&summary.skipped.not_utf8),
        ["schemas/latin.schema.json"]
    );
    assert_eq!(names(&summary.skipped.large_plain_json), ["data/huge.json"]);
    assert_eq!(
        names(&summary.skipped.invalid_plain_json),
        ["data/broken.json", "data/latin.json"]
    );
    assert_eq!(
        names(&summary.withheld),
        ["data/hinted.json", "schemas/broken.schema.json"]
    );
    assert_eq!(summary.skipped.other_language, 1);
    let errors: Vec<(&str, &str)> = summary
        .build
        .report
        .parse_errors
        .iter()
        .map(|e| (e.path.as_str(), e.reason.as_str()))
        .collect();
    assert_eq!(
        errors,
        [
            ("data/hinted.json", "invalid_json"),
            ("schemas/broken.schema.json", "invalid_json")
        ]
    );
    assert_eq!(
        summary.build.report.invalid_plain_json,
        ["data/broken.json"]
    );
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
fn a_script_the_reader_dropped_still_blocks_the_specifier_from_reaching_another_file() {
    let fixture = Fixture::new();
    // `./api` could be the large api.js (dropped) or api/index.ts: which one is unknown.
    fixture.write(
        "lib/api.js",
        "// x\n".repeat(MAX_CONTENT_BYTES / 4).as_bytes(),
    );
    fixture.write("lib/api/index.ts", b"export function f() {}\n");
    fixture.write("lib/use.ts", b"import { f } from './api';\nf();\n");
    let sha = fixture.commit();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    assert_eq!(names(&summary.skipped.too_large), ["lib/api.js"]);
    let text = String::from_utf8(
        summary
            .files
            .iter()
            .flat_map(|p| std::fs::read(p).expect("read"))
            .collect(),
    )
    .expect("utf8");
    assert!(text.contains("lib/use.ts"), "the importer is in the output");
    assert!(
        text.contains("\"to\":{\"kind\":\"name\",\"id\":\"./api\"}"),
        "{text}"
    );
    assert!(!text.contains("\"kind\":\"module\""), "{text}");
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

// ---- an untrusted repository's own config and objects must not run a program or escape ----

impl Fixture {
    /// Runs git with `bytes` on stdin and returns the trimmed stdout.
    fn git_stdin(&self, args: &[&str], bytes: &[u8]) -> String {
        use std::io::Write;
        let mut child = Command::new("git")
            .args(args)
            .current_dir(&self.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(ENV)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("git");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(bytes)
            .expect("write");
        let out = child.wait_with_output().expect("wait");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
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

    /// A commit with this tree and a `gpgsig` header, made with plumbing only.
    fn signed_commit(&self, tree: &str) -> String {
        let body = format!(
            "tree {tree}\nauthor t <t@example.invalid> 1767344400 +0000\n\
             committer t <t@example.invalid> 1767344400 +0000\n\
             gpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\nm\n"
        );
        self.git_stdin(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            body.as_bytes(),
        )
    }

    /// A commit whose tree holds exactly these entries, whatever their names (`--literally`).
    fn crafted_commit(&self, entries: &[(&str, &str)]) -> String {
        let mut tree = Vec::new();
        for (name, oid) in entries {
            tree.extend_from_slice(format!("100644 {name}\0").as_bytes());
            for pair in oid.as_bytes().chunks(2) {
                let hex = std::str::from_utf8(pair).expect("hex");
                tree.push(u8::from_str_radix(hex, 16).expect("hex"));
            }
        }
        let args = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
        let tree = self.git_stdin(&args, &tree);
        self.git_stdin(&["commit-tree", &tree, "-m", "m"], b"")
    }
}

#[test]
fn a_signed_commit_does_not_run_the_repositorys_gpg_program() {
    let (fixture, _) = Fixture::standard();
    let (script, marker) = fixture.tripwire();
    fixture.git(&["config", "log.showSignature", "true"]);
    fixture.git(&["config", "gpg.program", &script.display().to_string()]);
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    let sha = fixture.signed_commit(&tree);
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    assert!(!marker.exists(), "the repository's gpg.program ran");
    let item = &read_batches(&summary.files)[0].1.items[0];
    assert_eq!(item.valid_from, Timestamp::from_unix(1_767_344_400));
}

#[test]
fn a_partial_clone_is_refused_and_no_promisor_remote_program_runs() {
    let (fixture, sha) = Fixture::standard();
    let (script, marker) = fixture.tripwire();
    fixture.git(&["config", "core.repositoryformatversion", "1"]);
    fixture.git(&["config", "extensions.partialClone", "origin"]);
    fixture.git(&["config", "remote.origin.promisor", "true"]);
    let url = format!("ext::{}", script.display());
    fixture.git(&["config", "remote.origin.url", &url]);
    let err = run(&fixture.options(&sha, "out")).expect_err("partial clone");
    assert!(err.to_string().contains("partial clone"), "{err}");
    assert!(!marker.exists(), "a promisor remote program ran");
}

#[test]
fn a_promisor_pack_is_refused() {
    let (fixture, sha) = Fixture::standard();
    let pack = fixture.repo.join(".git/objects/pack");
    std::fs::create_dir_all(&pack).expect("mkdir");
    std::fs::write(pack.join("pack-x.promisor"), "").expect("promisor");
    let err = run(&fixture.options(&sha, "out")).expect_err("promisor");
    assert!(err.to_string().contains("partial clone"), "{err}");
}

#[test]
fn crafted_tree_paths_are_refused() {
    let (fixture, _) = Fixture::standard();
    let blob = fixture.git(&["rev-parse", "HEAD:src/lib.rs"]);
    let bad_paths = [
        "../evil.rs",
        "a//b.rs",
        "./a.rs",
        "src/../a.rs",
        ".git/x.rs",
        "src/.GIT/x.rs",
    ];
    for (n, bad) in bad_paths.iter().enumerate() {
        let sha = fixture.crafted_commit(&[("ok.rs", &blob), (bad, &blob)]);
        let err = run(&fixture.options(&sha, &format!("out-{n}"))).expect_err(bad);
        assert!(err.to_string().contains("path"), "{bad}: {err}");
    }
}

#[test]
fn duplicate_paths_fail_the_whole_run() {
    let (fixture, _) = Fixture::standard();
    let blob = fixture.git(&["rev-parse", "HEAD:src/lib.rs"]);
    let sha = fixture.crafted_commit(&[("lib.rs", &blob), ("lib.rs", &blob)]);
    let err = run(&fixture.options(&sha, "out")).expect_err("duplicate");
    assert!(err.to_string().contains("twice"), "{err}");
    assert!(!fixture.out("out").exists());
}

#[test]
fn a_git_file_that_redirects_to_another_repository_is_refused() {
    let (fixture, sha) = Fixture::standard();
    let shell = fixture.root.join("shell");
    std::fs::create_dir(&shell).expect("mkdir");
    let target = fixture.repo.join(".git");
    std::fs::write(
        shell.join(".git"),
        format!("gitdir: {}\n", target.display()),
    )
    .expect("file");
    let mut options = fixture.options(&sha, "out");
    options.repo = shell;
    let err = run(&options).expect_err("redirect");
    assert!(err.to_string().contains("outside"), "{err}");
}

#[test]
fn a_failed_run_leaves_no_temporary_directory_and_a_good_run_leaves_only_the_output() {
    let (fixture, sha) = Fixture::standard();
    let mut tiny = fixture.options(&sha, "bad");
    tiny.limits.max_bytes = 100;
    run(&tiny).expect_err("too small");
    run(&fixture.options(&sha, "good")).expect("run");
    let mut left: Vec<String> = std::fs::read_dir(&fixture.root)
        .expect("ls")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["good", "repo"]);
}

#[test]
fn the_output_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let (fixture, sha) = Fixture::standard();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(&fixture.out("out")), 0o700);
    assert_eq!(mode(&summary.files[0]), 0o600);
}

#[test]
fn a_file_that_gave_no_claims_is_not_sent_so_earlier_claims_are_kept() {
    let fixture = Fixture::new();
    fixture.write("good.rs", b"pub fn a() {}\n");
    fixture.write("broken.rs", b"fn (((\n");
    fixture.write("empty.rs", b"// nothing\n");
    let sha = fixture.commit();
    let summary = run(&fixture.options(&sha, "out")).expect("run");
    let items = &read_batches(&summary.files)[0].1.items;
    let sent: Vec<&str> = items.iter().map(|i| i.object.native_id.as_str()).collect();
    // A file without relations is sent with an empty set: it parsed, so no claim is right.
    assert_eq!(sent, ["empty.rs", "good.rs"]);
    assert_eq!(items[0].relations.as_deref(), Some(&[][..]));
    assert_eq!(summary.build.report.parse_errors.len(), 1);
    assert_eq!(summary.withheld, ["broken.rs"]);
}

#[test]
fn a_total_over_the_byte_cap_is_a_clear_error() {
    let (fixture, sha) = Fixture::standard();
    let mut options = fixture.options(&sha, "out");
    options.max_total_bytes = 10;
    let err = run(&options).expect_err("cap");
    assert!(err.to_string().contains("total"), "{err}");
    assert!(!fixture.out("out").exists());
}

#[test]
fn batch_limits_are_clamped_to_the_contract_and_zero_is_refused() {
    let (fixture, sha) = Fixture::standard();
    for (items, bytes) in [(0, 1000), (1, 0), (101, 1000), (1, 8 * 1024 * 1024 + 1)] {
        let mut options = fixture.options(&sha, "out");
        options.limits = BatchLimits {
            max_items: items,
            max_bytes: bytes,
        };
        let err = run(&options).expect_err("limits");
        assert!(err.to_string().contains("limit"), "{items} {bytes}: {err}");
    }
}

#[test]
fn a_locator_base_with_a_query_or_fragment_or_credentials_is_refused() {
    let (fixture, sha) = Fixture::standard();
    for base in [
        "https://h.example.invalid/blob?ref=x",
        "https://h.example.invalid/blob#x",
        "https://u:p@h.example.invalid/blob",
        "ftp://h.example.invalid/blob",
    ] {
        let mut options = fixture.options(&sha, "out");
        options.meta.locator_base = base.to_owned();
        let err = run(&options).expect_err(base);
        assert!(err.to_string().contains("locator"), "{base}: {err}");
    }
}

// ---- round 2: object store symlinks, tree bombs, time and size limits, git path, includes ----

impl Fixture {
    /// A tree object with these entries `(mode, name, oid)`, in the order given.
    fn tree_of(&self, entries: &[(&str, &str, &str)]) -> String {
        let mut tree = Vec::new();
        for (mode, name, oid) in entries {
            tree.extend_from_slice(format!("{mode} {name}\0").as_bytes());
            for pair in oid.as_bytes().chunks(2) {
                let hex = std::str::from_utf8(pair).expect("hex");
                tree.push(u8::from_str_radix(hex, 16).expect("hex"));
            }
        }
        let args = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
        self.git_stdin(&args, &tree)
    }

    /// A commit of `tree` with this committer time and message.
    fn commit_at(&self, tree: &str, time: &str, message: &str) -> String {
        let body = format!(
            "tree {tree}\nauthor t <t@example.invalid> {time} +0000\n\
             committer t <t@example.invalid> {time} +0000\n\n{message}\n"
        );
        let args = [
            "hash-object",
            "-t",
            "commit",
            "--literally",
            "-w",
            "--stdin",
        ];
        self.git_stdin(&args, body.as_bytes())
    }
}

fn is_refused_as_symlink(err: &kb_graph_cli::Error) -> bool {
    err.to_string().contains("symlink")
}

#[test]
fn an_objects_directory_that_is_a_symlink_is_refused() {
    let (fixture, sha) = Fixture::standard();
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::rename(fixture.repo.join(".git/objects"), &elsewhere).expect("move");
    std::os::unix::fs::symlink(&elsewhere, fixture.repo.join(".git/objects")).expect("link");
    let err = run(&fixture.options(&sha, "out")).expect_err("symlinked objects");
    assert!(is_refused_as_symlink(&err), "{err}");
}

#[test]
fn a_pack_file_that_is_a_symlink_is_refused() {
    let (fixture, sha) = Fixture::standard();
    fixture.git(&["repack", "-a", "-d", "-q"]);
    let pack_dir = fixture.repo.join(".git/objects/pack");
    let pack = std::fs::read_dir(&pack_dir)
        .expect("ls")
        .map(|e| e.expect("entry").path())
        .find(|p| p.extension().is_some_and(|x| x == "pack"))
        .expect("a pack");
    let copy = fixture.root.join("copy.pack");
    std::fs::rename(&pack, &copy).expect("move");
    std::os::unix::fs::symlink(&copy, &pack).expect("link");
    let err = run(&fixture.options(&sha, "out")).expect_err("symlinked pack");
    assert!(is_refused_as_symlink(&err), "{err}");
}

#[test]
fn a_config_file_that_is_a_symlink_is_refused() {
    let (fixture, sha) = Fixture::standard();
    let copy = fixture.root.join("config-copy");
    std::fs::rename(fixture.repo.join(".git/config"), &copy).expect("move");
    std::os::unix::fs::symlink(&copy, fixture.repo.join(".git/config")).expect("link");
    let err = run(&fixture.options(&sha, "out")).expect_err("symlinked config");
    assert!(is_refused_as_symlink(&err), "{err}");
}

#[test]
fn a_tree_that_shares_subtrees_is_cut_at_the_entry_cap_quickly() {
    let (fixture, _) = Fixture::standard();
    let blob = fixture.git(&["rev-parse", "HEAD:src/lib.rs"]);
    // Ten entries per level, all the same subtree, five levels: 100000 paths from six objects.
    let mut tree = fixture.tree_of(&[("100644", "a.rs", &blob)]);
    for _ in 0..5 {
        let names = ["d0", "d1", "d2", "d3", "d4", "d5", "d6", "d7", "d8", "d9"];
        let entries: Vec<(&str, &str, &str)> =
            names.iter().map(|n| ("40000", *n, tree.as_str())).collect();
        tree = fixture.tree_of(&entries);
    }
    let sha = fixture.commit_at(&tree, "1767344400", "bomb");
    let mut options = fixture.options(&sha, "out");
    options.max_tree_entries = 1000;
    let started = std::time::Instant::now();
    let err = run(&options).expect_err("bomb");
    assert!(err.to_string().contains("more than 1000 entries"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(!fixture.out("out").exists());
}

#[test]
fn a_commit_object_over_one_mebibyte_is_refused() {
    let (fixture, _) = Fixture::standard();
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    let sha = fixture.commit_at(&tree, "1767344400", &"x".repeat(1024 * 1024 + 10));
    let err = run(&fixture.options(&sha, "out")).expect_err("big commit");
    assert!(err.to_string().contains("over 1 MiB"), "{err}");
}

#[test]
fn a_committer_time_outside_the_timestamp_range_is_refused() {
    let (fixture, _) = Fixture::standard();
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    for time in ["253402300800", "-62167219201", "99999999999999"] {
        let sha = fixture.commit_at(&tree, time, "m");
        let err = run(&fixture.options(&sha, &format!("out{time}"))).expect_err(time);
        assert!(err.to_string().contains("out of range"), "{time}: {err}");
    }
    let sha = fixture.commit_at(&tree, "253402300799", "m");
    run(&fixture.options(&sha, "edge")).expect("the last valid second");
}

#[test]
fn git_is_taken_from_absolute_path_entries_only() {
    let (fixture, sha) = Fixture::standard();
    // A `git` in the directory being read, and `.` and an empty entry at the front of PATH.
    let (script, marker) = fixture.tripwire();
    std::fs::copy(&script, fixture.repo.join("git")).expect("plant");
    let path = std::env::var("PATH").expect("PATH");
    let out = fixture.out("out");
    let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .current_dir(&fixture.repo)
        .arg(".")
        .args(["--commit", &sha, "--binding", "b", "--provider", "git"])
        .args(["--instance", "i", "--acl-version", "a"])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .arg("--out")
        .arg(&out)
        .env("PATH", format!(".::relative/bin:{path}"))
        .output()
        .expect("kb-graph");
    assert!(result.status.success(), "{result:?}");
    assert!(!marker.exists(), "the planted git ran");
    let none = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .arg(&fixture.repo)
        .args(["--commit", &sha, "--binding", "b", "--provider", "git"])
        .args(["--instance", "i", "--acl-version", "a"])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .arg("--out")
        .arg(fixture.out("none"))
        .env("PATH", ".::relative/bin")
        .output()
        .expect("kb-graph");
    assert_eq!(none.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&none.stderr).contains("absolute"));
    assert!(!marker.exists());
}

#[test]
fn a_promisor_remote_set_through_an_include_is_refused() {
    let (fixture, sha) = Fixture::standard();
    let extra = fixture.root.join("extra.config");
    std::fs::write(&extra, "[remote \"origin\"]\n\tpromisor = true\n").expect("include");
    fixture.git(&["config", "include.path", &extra.display().to_string()]);
    let err = run(&fixture.options(&sha, "out")).expect_err("promisor");
    assert!(err.to_string().contains("partial clone"), "{err}");
}

#[test]
fn a_git_call_that_hangs_is_killed_at_the_time_limit() {
    let (fixture, sha) = Fixture::standard();
    let fifo = fixture.root.join("stuck.fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(made.success());
    // Set last: every later git call of this repository reads the include and blocks on it.
    fixture.git(&["config", "include.path", &fifo.display().to_string()]);
    let mut options = fixture.options(&sha, "out");
    options.git_timeout = std::time::Duration::from_secs(1);
    let started = std::time::Instant::now();
    let err = run(&options).expect_err("hang");
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}
