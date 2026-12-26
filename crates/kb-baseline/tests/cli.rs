// Spawns the built binary. Tests use synthetic fixtures only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{case_dir, copy_case, edit_json, read_json, run_bin, tempdir};
use serde_json::{Value, json};

const CASE: &str = "event-dual-reader";

fn expected(step: &str) -> String {
    let history = read_json(&case_dir(CASE).join("history.json"));
    let steps = history["steps"].as_array().expect("steps");
    let found = steps.iter().find(|s| s["name"] == step).expect("step");
    found["expected_sha"].as_str().expect("sha").to_owned()
}

#[test]
fn version_exits_zero() {
    let out = run_bin(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("kb-baseline "));
}

#[test]
fn unknown_flag_exits_two_with_empty_stdout() {
    let out = run_bin(&["--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!out.stderr.is_empty());
}

#[test]
fn build_succeeds_and_prints_the_shas() {
    let (_dir, root) = tempdir();
    let case = case_dir(CASE);
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["head"], json!(expected("head")));
    assert_eq!(report["steps"]["later-fix"], json!(expected("later-fix")));
    assert!(root.join("out/repo/.git").is_dir());
}

#[test]
fn up_to_leaves_later_steps_out() {
    let (_dir, root) = tempdir();
    let case = case_dir(CASE);
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
        "--up-to",
        "2026-01-05T00:00:00Z",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert!(report["steps"].get("later-fix").is_none());
    assert!(report["steps"].get("head").is_some());
}

#[test]
fn bad_up_to_is_a_usage_error() {
    let (_dir, root) = tempdir();
    let case = case_dir(CASE);
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
        "--up-to",
        "2026-01-05",
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!root.join("out").exists());
}

#[test]
fn invalid_fixture_exits_one_with_location_and_reason_only() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    edit_json(&case.join("case.json"), |v| {
        v["schema"] = json!("kb-baseline.case/v2")
    });
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.starts_with(case.join("case.json").to_str().expect("utf8")),
        "{stderr}"
    );
    assert!(stderr.contains("major version"), "{stderr}");
    assert!(!root.join("out").exists());
}

#[test]
fn missing_case_directory_exits_one() {
    let (_dir, root) = tempdir();
    let out = run_bin(&[
        "build",
        root.join("nope").to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

#[test]
fn wrong_expected_sha_exits_one() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    edit_json(&case.join("history.json"), |v| {
        v["steps"][1]["expected_sha"] = json!("2".repeat(40))
    });
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        root.join("out").to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("expected_sha"));
}

#[test]
fn non_empty_output_directory_exits_one_and_is_left_alone() {
    let (_dir, root) = tempdir();
    let out_dir = root.join("out");
    std::fs::create_dir(&out_dir).expect("mkdir");
    std::fs::write(out_dir.join("keep.txt"), "x").expect("write");
    let case = case_dir(CASE);
    let out = run_bin(&[
        "build",
        case.to_str().expect("utf8"),
        out_dir.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(out_dir.join("keep.txt")).expect("read"),
        "x"
    );
}
