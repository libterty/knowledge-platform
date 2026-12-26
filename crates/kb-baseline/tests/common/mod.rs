// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use std::process::{Command, Output};

pub const BIN: &str = env!("CARGO_BIN_EXE_kb-baseline");

pub fn run_bin(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("spawn binary")
}

use std::path::{Path, PathBuf};

use serde_json::Value;

pub fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

pub fn case_dir(name: &str) -> PathBuf {
    crate_dir().join("fixtures/cases").join(name)
}

pub fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).expect("read json");
    serde_json::from_str(&text).expect("parse json")
}

/// Runs git against `repo` with no inherited GIT_* variables and no system or global config.
pub fn git(repo: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8")
}

/// Copies a case directory so a test can change its files.
pub fn copy_case(name: &str, to: &Path) {
    copy_dir(&case_dir(name), to);
}

pub fn copy_dir_to(from: &Path, to: &Path) {
    copy_dir(from, to);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// A canonical temporary directory (on macOS `/var` is a link to `/private/var`).
pub fn tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().canonicalize().expect("canonicalize");
    (dir, path)
}

/// Rewrites a JSON file of a copied case.
pub fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value = read_json(path);
    edit(&mut value);
    std::fs::write(path, value.to_string()).expect("write json");
}

/// A case under `tests/data/cases` (test-only cases, kept out of the baseline corpus).
pub fn data_case_dir(name: &str) -> PathBuf {
    crate_dir().join("tests/data/cases").join(name)
}

/// A run file under `tests/data/runs`.
pub fn run_path(name: &str) -> PathBuf {
    crate_dir().join(format!("tests/data/runs/{name}.json"))
}

pub fn load_gates() -> kb_baseline::case::LoadedCase {
    kb_baseline::case::LoadedCase::load(&data_case_dir("gates")).expect("gates case loads")
}

pub fn run(name: &str) -> kb_baseline::review_output::ReviewOutput {
    let text = std::fs::read_to_string(run_path(name)).expect("read run");
    kb_baseline::review_output::ReviewOutput::parse(&text).expect("run parses")
}
