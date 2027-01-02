//! `kb-graph --previous` and `--cache-dir` on synthetic repositories (#7, criterion 1 through Git):
//! a build that reuses parse work must write the same bytes as a cold build of the same commit,
//! and it must say when it fell back to a full build and why. Every file here is made up.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kb_contract::{NonEmpty, Sensitivity, Source, Timestamp};
use kb_graph_cli::{BatchLimits, CacheOptions, Meta, Mode, Options, Summary, run};
use serde_json::Value;

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
];

const LIB_1: &str = "mod a;\nmod b;\nmod old;\npub fn run() { a::f(); b::g(); old::h(); }\n";
const A_1: &str = "pub fn f() {}\n";
const B_1: &str = "pub fn g() { bus.publish(\"reused\"); }\n";
const OLD_1: &str = "pub fn h() {}\n";
const LIB_2: &str = "mod a;\nmod c;\nmod d;\npub fn run() { a::f(); c::g(); d::k(); }\n";
const A_2: &str = "pub fn f() { crate::d::k(); bus.publish(\"x\"); }\n";
const D_2: &str = "pub fn k() { bus.subscribe(\"x\", h); }\n";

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
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "protocol.file.allow=always",
            ])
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

    fn commit(&self) -> String {
        self.git(&["add", "--all", "--force"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "m"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The first commit of the scenario: lib, a, b and old.
    fn first() -> (Self, String) {
        let fixture = Self::new();
        fixture.write("src/lib.rs", LIB_1);
        fixture.write("src/a.rs", A_1);
        fixture.write("src/b.rs", B_1);
        fixture.write("src/old.rs", OLD_1);
        fixture.write("Cargo.toml", "[package]\nname = \"x\"\n");
        fixture.write("README.md", "# docs\n");
        let sha = fixture.commit();
        (fixture, sha)
    }

    /// A rename (b to c, same bytes), a delete (old), a modification (lib, a) and an add (d).
    fn second(&self) -> String {
        self.git(&["mv", "src/b.rs", "src/c.rs"]);
        self.git(&["rm", "-q", "src/old.rs"]);
        self.write("src/lib.rs", LIB_2);
        self.write("src/a.rs", A_2);
        self.write("src/d.rs", D_2);
        self.commit()
    }

    fn options(&self, sha: &str, out: &str) -> Options {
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
            previous: None,
            cache: None,
        }
    }

    fn cached(&self, sha: &str, out: &str, previous: Option<&str>) -> Options {
        Options {
            previous: previous.map(str::to_owned),
            cache: Some(CacheOptions {
                dir: self.root.join("cache"),
                max_bytes: kb_graph_cli::DEFAULT_CACHE_MAX_BYTES,
            }),
            ..self.options(sha, out)
        }
    }

    /// The one partition of the cache (`cache/<sha256 of the binding>/`).
    fn partition(&self) -> PathBuf {
        let dirs: Vec<PathBuf> = std::fs::read_dir(self.root.join("cache"))
            .expect("cache dir")
            .map(|entry| entry.expect("entry").path())
            .collect();
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        dirs[0].clone()
    }

    fn cache_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.partition())
            .expect("partition")
            .map(|entry| entry.expect("entry").path())
            .collect();
        files.sort();
        files
    }
}

fn bytes_of(summary: &Summary) -> Vec<Vec<u8>> {
    summary
        .files
        .iter()
        .map(|path| std::fs::read(path).expect("read"))
        .collect()
}

fn strings(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
}

fn reason(summary: &Summary) -> &'static str {
    summary.update.reason.as_str()
}

#[test]
fn a_warm_incremental_build_writes_the_bytes_of_a_cold_build() {
    let (fixture, first) = Fixture::first();
    let second = fixture.second();

    let seeded = run(&fixture.cached(&first, "one", None)).expect("first build");
    assert_eq!(seeded.update.mode, Mode::Full);
    assert_eq!(reason(&seeded), "no_previous");
    assert_eq!(seeded.build.report.parsed, 4);
    let stats = seeded.cache.clone().expect("cache stats");
    assert_eq!((stats.hits, stats.stored), (0, 4));

    let warm = run(&fixture.cached(&second, "warm", Some(&first))).expect("warm");
    let cold = run(&fixture.options(&second, "cold")).expect("cold");

    assert_eq!(warm.update.mode, Mode::Incremental);
    assert_eq!(reason(&warm), "previous_is_ancestor");
    assert_eq!(bytes_of(&warm), bytes_of(&cold));
    assert_eq!(warm.claims, cold.claims);
    // The event edges are in the bytes that were compared.
    let text = String::from_utf8(bytes_of(&warm).concat()).expect("utf8");
    // src/c.rs is a cache hit (b.rs with the same bytes): its event edge came from a stored parse.
    for wanted in [
        "\"publishes\"",
        "\"subscribes\"",
        "\"event:x\"",
        "\"event:reused\"",
        "src/c.rs::g",
    ] {
        assert!(text.contains(wanted), "{wanted} is not in the output");
    }
    // c.rs has the bytes b.rs had: the only file whose parse is reused.
    let stats = warm.cache.clone().expect("cache stats");
    assert_eq!((stats.hits, stats.misses, stats.ignored), (1, 3, 0));
    assert_eq!(warm.build.report.parsed, 3);
    assert_eq!(cold.build.report.parsed, 4);
    assert!(cold.cache.is_none());
}

/// A Rust publisher and a TypeScript subscriber of one literal event, and TypeScript that
/// imports TypeScript, JavaScript and TSX.
const MIXED_1: [(&str, &str); 6] = [
    (
        "src/lib.rs",
        "pub fn pay(bus: Bus) {\n    bus.publish(\"order.paid\");\n}\n",
    ),
    (
        "web/ui.ts",
        "import { render } from './render';\nexport function boot(bus: Bus) {\n  bus.on('order.paid', render);\n  render();\n}\n",
    ),
    ("web/render.ts", "export function render() {}\n"),
    ("web/view.tsx", "export const View = () => <b />;\n"),
    ("web/old.js", "export function gone() {}\n"),
    ("package.json", "{\"name\": \"x\"}\n"),
];

#[test]
fn a_warm_build_over_rust_and_typescript_writes_the_bytes_of_a_cold_build() {
    let fixture = Fixture::new();
    for (path, text) in MIXED_1 {
        fixture.write(path, text);
    }
    let first = fixture.commit();
    // A rename with the same bytes, a modification, a delete and an add, across languages.
    fixture.git(&["mv", "web/render.ts", "web/draw.ts"]);
    fixture.git(&["rm", "-q", "web/old.js"]);
    fixture.write(
        "web/ui.ts",
        "import { render } from './draw';\nexport function boot(bus: Bus) {\n  bus.on('order.paid', render);\n  render();\n  bus.emit('ui.ready');\n}\n",
    );
    fixture.write("web/extra.mjs", "export function extra() {}\n");
    let second = fixture.commit();

    let seeded = run(&fixture.cached(&first, "one", None)).expect("first build");
    assert_eq!(seeded.build.report.parsed, 6);
    let warm = run(&fixture.cached(&second, "warm", Some(&first))).expect("warm");
    let cold = run(&fixture.options(&second, "cold")).expect("cold");

    assert_eq!(warm.update.mode, Mode::Incremental);
    assert_eq!(bytes_of(&warm), bytes_of(&cold));
    assert_eq!(warm.claims, cold.claims);
    let text = String::from_utf8(bytes_of(&warm).concat()).expect("utf8");
    for wanted in [
        "\"event:order.paid\"",
        "\"event:ui.ready\"",
        "web/draw.ts::render",
        "tree-sitter/typescript@0.23.2:use_alias",
        "tree-sitter/javascript@0.25.0:define",
        "tree-sitter/rust@0.24.2:event_literal",
    ] {
        assert!(text.contains(wanted), "{wanted} is not in the output");
    }
    // draw.ts has the bytes render.ts had; lib.rs, view.tsx and package.json did not change.
    let stats = warm.cache.clone().expect("cache stats");
    assert_eq!((stats.hits, stats.misses), (4, 2));
    assert_eq!(warm.build.report.parsed, 2);
    assert_eq!(cold.build.report.parsed, 6);
}

#[test]
fn a_warm_build_with_contracts_writes_the_bytes_of_a_cold_build_and_reuses_their_parse() {
    let (fixture, _) = Fixture::first();
    fixture.write("schemas/order.schema.json", "{\"$id\": \"urn:order\"}\n");
    fixture.write(
        "schemas/parent.schema.json",
        "{\n  \"$ref\": \"order.schema.json\"\n}\n",
    );
    fixture.write("data/plain.json", "{\"a\": 1}\n");
    let first = fixture.commit();
    // Only the Rust file changes, and it now names the contract: the claim is new although the
    // contract's parse is a hit, because linking runs again over the whole tree.
    fixture.write(
        "src/a.rs",
        "pub fn f() { read(\"schemas/order.schema.json\"); }\n",
    );
    let second = fixture.commit();

    let seeded = run(&fixture.cached(&first, "one", None)).expect("seed");
    assert_eq!(seeded.build.report.parsed, 7);
    let warm = run(&fixture.cached(&second, "warm", Some(&first))).expect("warm");
    let cold = run(&fixture.options(&second, "cold")).expect("cold");
    assert_eq!(warm.update.mode, Mode::Incremental);
    assert_eq!(bytes_of(&warm), bytes_of(&cold));
    let text = String::from_utf8(bytes_of(&warm).concat()).expect("utf8");
    for wanted in ["\"references\"", "schemas/order.schema.json"] {
        assert!(text.contains(wanted), "{wanted} is not in the output");
    }
    // Every file but `src/a.rs` is a hit, the three JSON files among them.
    let stats = warm.cache.clone().expect("cache stats");
    assert_eq!(
        (stats.hits, stats.misses, stats.ignored),
        (6, 1, 0),
        "{stats:?}"
    );
    assert_eq!(warm.build.report.parsed, 1);
    let changes = warm.update.changes.clone().expect("changes");
    assert_eq!(strings(&changes.modified), ["src/a.rs"]);
    assert_eq!(changes.other_files_changed, 0);
}

#[test]
fn a_changed_contract_is_listed_with_the_changed_files() {
    let (fixture, _) = Fixture::first();
    fixture.write("schemas/order.schema.json", "{\"$id\": \"urn:order\"}\n");
    let first = fixture.commit();
    fixture.write("schemas/order.schema.json", "{\"$id\": \"urn:orders\"}\n");
    let second = fixture.commit();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    let warm = run(&fixture.cached(&second, "warm", Some(&first))).expect("warm");
    let changes = warm.update.changes.clone().expect("changes");
    assert_eq!(strings(&changes.modified), ["schemas/order.schema.json"]);
    assert_eq!(warm.update.mode, Mode::Incremental);
}

#[test]
fn the_summary_names_modified_added_deleted_and_renamed_files() {
    let (fixture, first) = Fixture::first();
    let second = fixture.second();
    run(&fixture.cached(&first, "one", None)).expect("first build");
    let warm = run(&fixture.cached(&second, "warm", Some(&first))).expect("warm");
    let changes = warm.update.changes.clone().expect("changes");
    assert_eq!(strings(&changes.added), ["src/d.rs"]);
    assert_eq!(strings(&changes.modified), ["src/a.rs", "src/lib.rs"]);
    assert_eq!(strings(&changes.deleted), ["src/old.rs"]);
    assert_eq!(changes.renamed.len(), 1);
    assert_eq!(changes.renamed[0].from, "src/b.rs");
    assert_eq!(changes.renamed[0].to, "src/c.rs");
    assert!(changes.config_changed.is_empty());
    assert_eq!(changes.other_files_changed, 0);
    // The deleted file has no item at the new commit: a deletion is the absence of evidence at
    // that revision, and the ingest contract has no tombstone to send.
    let paths: Vec<String> = warm
        .files
        .iter()
        .flat_map(|path| {
            let value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            value["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["object"]["native_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(!paths.iter().any(|p| p == "src/old.rs" || p == "src/b.rs"));
}

#[test]
fn building_the_same_commit_again_reuses_every_parse() {
    let (fixture, first) = Fixture::first();
    let seeded = run(&fixture.cached(&first, "one", None)).expect("seed");
    let again = run(&fixture.cached(&first, "two", Some(&first))).expect("again");
    assert_eq!(again.update.mode, Mode::Incremental);
    let stats = again.cache.clone().expect("stats");
    assert_eq!((stats.hits, stats.misses, stats.stored), (4, 0, 0));
    assert_eq!(again.build.report.parsed, 0);
    assert_eq!(bytes_of(&again), bytes_of(&seeded));
    let changes = again.update.changes.clone().expect("changes");
    assert!(changes.added.is_empty() && changes.modified.is_empty() && changes.deleted.is_empty());
}

#[test]
fn a_previous_commit_that_is_not_an_ancestor_is_a_full_rebuild() {
    let (fixture, first) = Fixture::first();
    // A commit that was force-pushed away: still in the object store, no longer in the history.
    fixture.write("src/a.rs", "pub fn f() { let _x = 1; }\n");
    let abandoned = fixture.commit();
    fixture.git(&["reset", "-q", "--hard", &first]);
    let second = fixture.second();

    run(&fixture.cached(&abandoned, "seed", None)).expect("seed");
    let rebuilt = run(&fixture.cached(&second, "warm", Some(&abandoned))).expect("rebuilt");
    let cold = run(&fixture.options(&second, "cold")).expect("cold");
    assert_eq!(rebuilt.update.mode, Mode::Full);
    assert_eq!(reason(&rebuilt), "previous_not_ancestor");
    assert_eq!(bytes_of(&rebuilt), bytes_of(&cold));
    // Nothing was read from the cache, so every Rust file was parsed.
    assert_eq!(rebuilt.build.report.parsed, 4);
    assert_eq!(rebuilt.cache.clone().expect("stats").hits, 0);
}

#[test]
fn a_previous_commit_the_repository_does_not_have_is_a_full_rebuild() {
    let (fixture, first) = Fixture::first();
    let missing = "1".repeat(40);
    let built = run(&fixture.cached(&first, "out", Some(&missing))).expect("built");
    assert_eq!(built.update.mode, Mode::Full);
    assert_eq!(reason(&built), "previous_missing");
    assert!(built.update.changes.is_none());
}

#[test]
fn a_previous_that_is_not_a_full_sha_is_an_error() {
    let (fixture, first) = Fixture::first();
    for bad in ["main", "abc123", &first[..12]] {
        let err = run(&fixture.cached(&first, "out", Some(bad))).expect_err("refused");
        assert!(err.to_string().contains("previous"), "{err}");
    }
    assert!(!fixture.root.join("out").exists());
}

#[test]
fn a_shallow_repository_is_a_full_rebuild() {
    let (fixture, _first) = Fixture::first();
    fixture.write("src/a.rs", "pub fn f() { let _a = 1; }\n");
    fixture.commit();
    fixture.write("src/a.rs", "pub fn f() { let _a = 2; }\n");
    let head = fixture.commit();
    let previous = fixture.git(&["rev-parse", "HEAD~1"]);
    let shallow = fixture.root.join("shallow");
    let url = format!("file://{}", fixture.repo.display());
    fixture.git(&[
        "clone",
        "-q",
        "--depth",
        "2",
        &url,
        shallow.to_str().unwrap(),
    ]);
    let mut options = fixture.cached(&head, "out", Some(&previous));
    options.repo = shallow;
    let built = run(&options).expect("built");
    assert_eq!(built.update.mode, Mode::Full);
    assert_eq!(reason(&built), "shallow_repository");
}

#[test]
fn a_changed_manifest_or_toolchain_file_is_a_full_rebuild() {
    for path in [
        "Cargo.toml",
        "crates/x/Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "rust-toolchain",
        "crates/x/build.rs",
        ".cargo/config.toml",
    ] {
        let (fixture, first) = Fixture::first();
        run(&fixture.cached(&first, "one", None)).expect("seed");
        fixture.write(path, "# changed\n");
        let second = fixture.commit();
        let built = run(&fixture.cached(&second, "warm", Some(&first))).expect(path);
        let cold = run(&fixture.options(&second, "cold")).expect("cold");
        assert_eq!(built.update.mode, Mode::Full, "{path}");
        assert_eq!(reason(&built), "config_changed", "{path}");
        assert_eq!(
            strings(
                &built
                    .update
                    .changes
                    .clone()
                    .expect("changes")
                    .config_changed
            ),
            [path]
        );
        assert_eq!(bytes_of(&built), bytes_of(&cold), "{path}");
        assert_eq!(built.cache.clone().expect("stats").hits, 0, "{path}");
    }
}

#[test]
fn a_change_to_a_file_that_is_not_config_stays_incremental() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    fixture.write("README.md", "# more docs\n");
    fixture.write("docs/notes.txt", "notes\n");
    let second = fixture.commit();
    let built = run(&fixture.cached(&second, "warm", Some(&first))).expect("built");
    assert_eq!(built.update.mode, Mode::Incremental);
    let changes = built.update.changes.clone().expect("changes");
    assert_eq!(changes.other_files_changed, 2);
    assert_eq!(built.build.report.parsed, 0);
}

#[test]
fn a_corrupt_cache_entry_is_ignored_and_parsed_again() {
    let (fixture, first) = Fixture::first();
    let seeded = run(&fixture.cached(&first, "one", None)).expect("seed");
    let files = fixture.cache_files();
    assert_eq!(files.len(), 4);
    std::fs::write(&files[0], b"not an entry").unwrap();
    let text = std::fs::read(&files[1]).unwrap();
    std::fs::write(&files[1], &text[..text.len() / 2]).unwrap();
    // A valid entry moved to another key's name is refused as well.
    std::fs::copy(&files[2], &files[3]).unwrap();

    let again = run(&fixture.cached(&first, "two", Some(&first))).expect("again");
    let stats = again.cache.clone().expect("stats");
    assert_eq!((stats.hits, stats.ignored), (1, 3));
    assert_eq!(again.build.report.parsed, 3);
    assert_eq!(bytes_of(&again), bytes_of(&seeded));
    // The damaged entries were rewritten, so the next run reuses everything.
    let third = run(&fixture.cached(&first, "three", Some(&first))).expect("third");
    assert_eq!(third.cache.clone().expect("stats").hits, 4);
}

#[test]
fn an_entry_that_is_a_symlink_is_not_followed() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    let files = fixture.cache_files();
    let valid = std::fs::read(&files[0]).unwrap();
    let elsewhere = fixture.root.join("elsewhere.json");
    std::fs::write(&elsewhere, &valid).unwrap();
    std::fs::remove_file(&files[0]).unwrap();
    symlink(&elsewhere, &files[0]).unwrap();

    let again = run(&fixture.cached(&first, "two", Some(&first))).expect("again");
    let stats = again.cache.clone().expect("stats");
    // The link was removed before the build looked at it, and never read through.
    assert_eq!((stats.hits, stats.misses + stats.ignored), (3, 1));
    // The link was replaced by a real file; the file it pointed to is untouched.
    assert!(
        !std::fs::symlink_metadata(&files[0])
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&elsewhere).unwrap(), valid);
}

#[test]
fn a_cache_directory_that_is_a_symlink_is_refused() {
    let (fixture, first) = Fixture::first();
    let real = fixture.root.join("real-cache");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&real, fixture.root.join("cache")).unwrap();
    let err = run(&fixture.cached(&first, "out", None)).expect_err("refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
    assert!(!fixture.root.join("out").exists());
}

#[test]
fn a_cache_directory_others_can_read_or_a_file_is_refused() {
    let (fixture, first) = Fixture::first();
    let cache = fixture.root.join("cache");
    std::fs::create_dir(&cache).unwrap();
    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = run(&fixture.cached(&first, "out", None)).expect_err("refused");
    assert!(err.to_string().contains("700"), "{err}");

    std::fs::remove_dir(&cache).unwrap();
    std::fs::write(&cache, b"x").unwrap();
    let err = run(&fixture.cached(&first, "out", None)).expect_err("refused");
    assert!(err.to_string().contains("not a directory"), "{err}");
}

#[test]
fn the_cache_is_private_to_the_user_and_leaves_no_temporary_files() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    let cache = fixture.root.join("cache");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&cache), 0o700);
    assert_eq!(mode(&fixture.partition()), 0o700);
    let files = fixture.cache_files();
    assert_eq!(files.len(), 4);
    for file in files {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".json") && !name.starts_with('.'), "{name}");
    }
}

#[test]
fn the_size_cap_evicts_the_oldest_entries() {
    let (fixture, first) = Fixture::first();
    let seeded = run(&fixture.cached(&first, "one", None)).expect("seed");
    let total: u64 = fixture
        .cache_files()
        .iter()
        .map(|f| std::fs::metadata(f).unwrap().len())
        .sum();
    let mut options = fixture.cached(&first, "two", None);
    options.cache.as_mut().unwrap().max_bytes = total / 2;
    let capped = run(&options).expect("capped");
    let stats = capped.cache.clone().expect("stats");
    assert!(stats.evicted > 0, "{stats:?}");
    let left: u64 = fixture
        .cache_files()
        .iter()
        .map(|f| std::fs::metadata(f).unwrap().len())
        .sum();
    assert!(left <= total / 2, "{left} > {}", total / 2);
    assert_eq!(bytes_of(&capped), bytes_of(&seeded));
}

#[test]
fn without_a_cache_directory_nothing_is_written_beside_the_output() {
    let (fixture, first) = Fixture::first();
    let built = run(&fixture.options(&first, "out")).expect("built");
    assert!(built.cache.is_none());
    assert_eq!(reason(&built), "no_previous");
    assert!(built.update.changes.is_none());
    assert!(!fixture.root.join("cache").exists());
}

#[test]
fn the_command_prints_the_update_and_cache_summary() {
    let (fixture, first) = Fixture::first();
    let second = fixture.second();
    let cli = |sha: &str, out: &str, previous: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kb-graph"));
        command
            .arg(&fixture.repo)
            .args(["--commit", sha, "--binding", "b", "--provider", "git"])
            .args(["--instance", "i", "--acl-version", "a"])
            .args(["--locator-base", "https://git.example.invalid/r/blob"])
            .args(["--now", "2026-01-04T08:00:00Z"])
            .arg("--cache-dir")
            .arg(fixture.root.join("cache"))
            .arg("--out")
            .arg(fixture.root.join(out));
        if let Some(previous) = previous {
            command.args(["--previous", previous]);
        }
        let result = command.output().expect("kb-graph");
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        serde_json::from_slice::<Value>(&result.stdout).expect("json")
    };
    let seeded = cli(&first, "one", None);
    assert_eq!(seeded["update"]["mode"], "full");
    assert_eq!(seeded["update"]["reason"], "no_previous");
    assert_eq!(seeded["cache"]["stored"], 4);
    let warm = cli(&second, "two", Some(&first));
    assert_eq!(warm["update"]["mode"], "incremental");
    assert_eq!(warm["update"]["previous"], first);
    assert_eq!(warm["update"]["changes"]["deleted"][0], "src/old.rs");
    assert_eq!(warm["update"]["changes"]["renamed"][0]["from"], "src/b.rs");
    assert_eq!(warm["update"]["changes"]["renamed"][0]["to"], "src/c.rs");
    assert_eq!(warm["cache"]["hits"], 1);
    assert_eq!(warm["build"]["parsed"], 3);
    assert_eq!(warm["build"]["reused"], 1);
}

/// A file whose facts are far larger than its source: every call records the scope it is in.
fn amplifying_source(depth: usize, calls: usize) -> String {
    let mut text = String::new();
    for n in 0..depth {
        text.push_str(&format!("mod m{n} {{\n"));
    }
    text.push_str("fn deep() {\n");
    for _ in 0..calls {
        text.push_str("f();\n");
    }
    text.push_str("}\n");
    for _ in 0..depth {
        text.push_str("}\n");
    }
    text
}

fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum()
}

#[test]
fn an_entry_over_an_eighth_of_the_cap_is_not_stored() {
    let fixture = Fixture::new();
    fixture.write("src/lib.rs", "mod big;\nfn a() {}\n");
    fixture.write("src/big.rs", &amplifying_source(60, 300));
    let sha = fixture.commit();
    let mut options = fixture.cached(&sha, "out", None);
    options.cache.as_mut().unwrap().max_bytes = 64 * 1024;
    let built = run(&options).expect("built");
    let stats = built.cache.clone().expect("stats");
    assert!(stats.store_failed >= 1, "{stats:?}");
    assert!(dir_bytes(&fixture.partition()) <= 64 * 1024);
    // What the cache could not keep does not change the output.
    let cold = run(&fixture.options(&sha, "cold")).expect("cold");
    assert_eq!(bytes_of(&built), bytes_of(&cold));
}

#[test]
fn the_cap_holds_while_writing_not_only_at_the_end() {
    let fixture = Fixture::new();
    let mut lib = String::new();
    for n in 0..30 {
        lib.push_str(&format!("mod f{n};\n"));
        fixture.write(
            &format!("src/f{n}.rs"),
            &format!("pub fn g{n}() {{ let _x = {n}; }}\n"),
        );
    }
    fixture.write("src/lib.rs", &lib);
    let sha = fixture.commit();
    run(&fixture.cached(&sha, "seed", None)).expect("seed");
    let total = dir_bytes(&fixture.partition());
    std::fs::remove_dir_all(fixture.root.join("cache")).unwrap();
    // Room for about half of them, and an eighth of that is still more than one entry.
    let cap = total / 2;
    let mut options = fixture.cached(&sha, "out", None);
    options.cache.as_mut().unwrap().max_bytes = cap;
    let built = run(&options).expect("built");
    let stats = built.cache.clone().expect("stats");
    assert!(stats.stored >= 1 && stats.store_failed >= 1, "{stats:?}");
    // Refused at the write, not deleted afterwards.
    assert_eq!(stats.evicted, 0, "{stats:?}");
    assert_eq!(stats.stored + stats.store_failed, 31);
    assert!(dir_bytes(&fixture.partition()) <= cap);
}

#[test]
fn a_cache_written_under_one_binding_is_not_hit_under_another() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("binding A");
    let mut other = fixture.cached(&first, "two", Some(&first));
    other.meta.binding = NonEmpty::parse("git-other").expect("binding");
    let built = run(&other).expect("binding B");
    let stats = built.cache.clone().expect("stats");
    assert_eq!((stats.hits, stats.misses), (0, 4), "{stats:?}");
    assert_eq!(built.build.report.parsed, 4);
    let partitions = std::fs::read_dir(fixture.root.join("cache"))
        .unwrap()
        .count();
    assert_eq!(partitions, 2);
    // Each binding still hits its own.
    let again = run(&fixture.cached(&first, "three", Some(&first))).expect("binding A again");
    assert_eq!(again.cache.clone().expect("stats").hits, 4);
}

#[test]
fn the_same_binding_name_in_another_repository_gets_its_own_partition() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("repo A");
    let mut other = fixture.cached(&first, "two", Some(&first));
    other.meta.locator_base = "https://git.example.invalid/org/other/blob".to_owned();
    let stats = run(&other).expect("repo B").cache.expect("stats");
    assert_eq!((stats.hits, stats.misses), (0, 4), "{stats:?}");
    let mut instance = fixture.cached(&first, "three", Some(&first));
    instance.meta.source.instance = NonEmpty::parse("git.other.invalid").expect("instance");
    let stats = run(&instance).expect("instance B").cache.expect("stats");
    assert_eq!((stats.hits, stats.misses), (0, 4), "{stats:?}");
}

#[test]
fn a_cache_directory_inside_the_repository_or_the_output_is_refused() {
    let (fixture, first) = Fixture::first();
    for (cache, out) in [
        (fixture.repo.join(".kb-cache"), "out"),
        (fixture.repo.join("a/b/c"), "out"),
        (fixture.root.join("out/cache"), "out"),
        (fixture.root.join("out"), "out"),
    ] {
        let mut options = fixture.cached(&first, out, None);
        options.cache.as_mut().unwrap().dir = cache.clone();
        let err = run(&options).expect_err("refused");
        assert!(
            err.to_string().contains("inside"),
            "{}: {err}",
            cache.display()
        );
        assert!(!cache.exists(), "{}", cache.display());
    }
    // A sibling whose name only starts the same is fine.
    let mut options = fixture.cached(&first, "out", None);
    options.cache.as_mut().unwrap().dir = fixture.root.join("repo-cache");
    run(&options).expect("outside");
}

#[test]
fn an_entry_that_is_a_fifo_does_not_hang_the_run() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    let files = fixture.cache_files();
    std::fs::remove_file(&files[0]).unwrap();
    let made = Command::new("mkfifo")
        .arg(&files[0])
        .status()
        .expect("mkfifo");
    assert!(made.success());
    let again = run(&fixture.cached(&first, "two", Some(&first))).expect("again");
    let stats = again.cache.clone().expect("stats");
    assert_eq!((stats.hits, stats.ignored), (3, 1), "{stats:?}");
}

#[test]
fn only_our_own_stale_temporary_files_are_removed() {
    let (fixture, first) = Fixture::first();
    run(&fixture.cached(&first, "one", None)).expect("seed");
    let partition = fixture.partition();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    let make = |name: &str| {
        let path = partition.join(name);
        let file = std::fs::File::create(&path).unwrap();
        file.set_modified(old).unwrap();
        path
    };
    let unrelated = make(".tmp-somebody-elses");
    let notes = make("notes.json");
    let dead = make(".kb-graph-tmp-dead");
    run(&fixture.cached(&first, "two", Some(&first))).expect("again");
    assert!(unrelated.exists() && notes.exists());
    assert!(!dead.exists());
}

#[test]
fn a_config_path_that_becomes_a_symlink_or_changes_only_its_mode_is_a_full_rebuild() {
    for path in [
        "src/build.rs",
        ".cargo/config.toml",
        "Cargo.toml",
        "rust-toolchain",
    ] {
        for how in ["symlink", "mode"] {
            let (fixture, first) = Fixture::first();
            fixture.write(path, "# x\n");
            let first = if how == "mode" {
                fixture.commit()
            } else {
                let _ = first;
                fixture.commit()
            };
            run(&fixture.cached(&first, "one", None)).expect("seed");
            if how == "symlink" {
                std::fs::remove_file(fixture.repo.join(path)).unwrap();
                symlink("elsewhere", fixture.repo.join(path)).unwrap();
            } else {
                let mut mode = std::fs::metadata(fixture.repo.join(path))
                    .unwrap()
                    .permissions();
                mode.set_mode(0o755);
                std::fs::set_permissions(fixture.repo.join(path), mode).unwrap();
            }
            fixture.git(&["add", "--all", "--force"]);
            fixture.git(&["commit", "-q", "-m", "m"]);
            let second = fixture.git(&["rev-parse", "HEAD"]);
            let built = run(&fixture.cached(&second, "two", Some(&first))).expect(path);
            let changes = built.update.changes.clone().expect("changes");
            assert_eq!(built.update.mode, Mode::Full, "{path} {how}");
            assert_eq!(reason(&built), "config_changed", "{path} {how}");
            assert_eq!(strings(&changes.config_changed), [path], "{path} {how}");
        }
    }
}

#[test]
fn a_config_file_is_not_also_counted_as_another_changed_file() {
    let (fixture, first) = Fixture::first();
    fixture.write("Cargo.toml", "[package]\nname = \"y\"\n");
    fixture.write("docs/notes.txt", "n\n");
    let second = fixture.commit();
    let built = run(&fixture.cached(&second, "out", Some(&first))).expect("built");
    let changes = built.update.changes.clone().expect("changes");
    assert_eq!(strings(&changes.config_changed), ["Cargo.toml"]);
    assert_eq!(changes.other_files_changed, 1);
}

#[test]
fn previous_without_a_cache_directory_is_not_called_incremental() {
    let (fixture, first) = Fixture::first();
    let mut options = fixture.options(&first, "out");
    options.previous = Some(first.clone());
    let built = run(&options).expect("built");
    assert_eq!(built.update.mode, Mode::Full);
    assert_eq!(reason(&built), "no_cache");
    // The command line accepts it too (#143): the ancestry is still checked and recorded.
    let result = Command::new(env!("CARGO_BIN_EXE_kb-graph"))
        .arg(&fixture.repo)
        .args(["--commit", &first, "--binding", "b", "--provider", "git"])
        .args([
            "--instance",
            "i",
            "--acl-version",
            "a",
            "--previous",
            &first,
        ])
        .args(["--locator-base", "https://git.example.invalid/r/blob"])
        .arg("--out")
        .arg(fixture.root.join("out2"))
        .output()
        .expect("kb-graph");
    assert!(result.status.success(), "{result:?}");
    let summary: Value = serde_json::from_slice(&result.stdout).expect("json");
    assert_eq!(summary["update"]["reason"], "no_cache");
    assert_eq!(summary["update"]["mode"], "full");
}

/// Names and bytes of every file under `dir`, to show a run left a directory as it was.
fn listing(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

/// #7, criterion 3: what a pull request head leaves in a cache must not be in the partition of the
/// default branch. The partition is the binding, so a pull request build under a binding of its own
/// (or a cache directory of its own) writes nothing into the partition of the main build.
#[test]
fn a_pull_request_build_under_its_own_binding_or_cache_leaves_the_main_partition_alone() {
    let (fixture, main) = Fixture::first();
    run(&fixture.cached(&main, "main-out", None)).expect("main build");
    let main_partition = fixture.partition();
    let before = listing(&main_partition);
    let head = fixture.second();
    let partitions = |dir: &str| std::fs::read_dir(fixture.root.join(dir)).unwrap().count();

    // Own binding, shared cache directory: a second partition appears, the first is untouched.
    let mut pr = fixture.cached(&head, "pr-out", Some(&main));
    pr.meta.binding = NonEmpty::parse("git-pr-7").expect("binding");
    let stats = run(&pr).expect("pr build").cache.expect("stats");
    assert_eq!(stats.hits, 0, "{stats:?}");
    assert!(stats.stored > 0, "{stats:?}");
    assert_eq!(listing(&main_partition), before);
    assert_eq!(partitions("cache"), 2);

    // Own cache directory: the main cache directory is not opened at all.
    let mut alone = fixture.cached(&head, "pr-out-2", None);
    alone.cache = Some(CacheOptions {
        dir: fixture.root.join("pr-cache"),
        max_bytes: kb_graph_cli::DEFAULT_CACHE_MAX_BYTES,
    });
    run(&alone).expect("pr build, own cache");
    assert_eq!(listing(&main_partition), before);
    assert_eq!(partitions("cache"), 2);
    assert_eq!(partitions("pr-cache"), 1);
}
