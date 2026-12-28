// `kb-baseline prepare` end to end: exit codes, output layout and reproducibility.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::path::Path;
use std::process::Output;

use common::{copy_dir_to, data_case_dir, edit_json, run_bin, tempdir};
use serde_json::{Value, json};

fn cases_in(root: &Path) -> std::path::PathBuf {
    let cases = root.join("cases");
    copy_dir_to(&data_case_dir("gates"), &cases.join("gate-scenarios"));
    cases
}

fn prepare(cases: &Path, out: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    args.extend_from_slice(extra);
    run_bin(&args)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn writes_one_directory_per_case_and_setup_and_reports_them() {
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let result = prepare(&cases_in(&root), &out, &[]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    for setup in ["local", "kb"] {
        let dir = out.join("gate-scenarios").join(setup);
        for file in [
            "input.json",
            "diff.patch",
            "run.template.json",
            "repo/.git/HEAD",
        ] {
            assert!(dir.join(file).exists(), "{setup}/{file}");
        }
        // The git sandbox is not part of the output.
        assert!(!dir.join(".sandbox").exists());
    }
    let report: Value = serde_json::from_slice(&result.stdout).expect("json");
    assert_eq!(report["cases"], json!(["gate-scenarios"]));
    assert_eq!(report["setups"], json!(["local", "kb"]));
}

#[test]
fn one_setup_can_be_asked_for() {
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let result = prepare(&cases_in(&root), &out, &["--setup", "kb"]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert!(out.join("gate-scenarios/kb/input.json").exists());
    assert!(!out.join("gate-scenarios/local").exists());
}

#[test]
fn the_graph_setup_is_refused_as_a_usage_error() {
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let result = prepare(&cases_in(&root), &out, &["--setup", "graph"]);
    assert_eq!(result.status.code(), Some(2));
    assert!(!out.exists());
}

#[test]
fn text_outputs_are_identical_from_two_output_directories() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let (a, b) = (root.join("a"), root.join("b"));
    assert_eq!(prepare(&cases, &a, &[]).status.code(), Some(0));
    assert_eq!(prepare(&cases, &b, &[]).status.code(), Some(0));
    for setup in ["local", "kb"] {
        for file in ["input.json", "diff.patch", "run.template.json"] {
            let path = format!("gate-scenarios/{setup}/{file}");
            assert_eq!(
                std::fs::read(a.join(&path)).expect("read"),
                std::fs::read(b.join(&path)).expect("read"),
                "{path}"
            );
        }
    }
}

#[test]
fn a_non_empty_setup_directory_is_refused_and_left_alone() {
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let taken = out.join("gate-scenarios/kb");
    std::fs::create_dir_all(&taken).expect("mkdir");
    std::fs::write(taken.join("keep.txt"), "mine").expect("write");
    let result = prepare(&cases_in(&root), &out, &[]);
    assert_eq!(result.status.code(), Some(1));
    assert!(stderr(&result).contains("must not exist or must be empty"));
    assert_eq!(
        std::fs::read_to_string(taken.join("keep.txt")).expect("read"),
        "mine"
    );
    // Nothing was written for the other setup either.
    assert!(!out.join("gate-scenarios/local").exists());
}

#[test]
fn an_invalid_case_stops_the_command_without_output() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    edit_json(&cases.join("gate-scenarios/case.json"), |v| {
        v["head"] = json!("nope")
    });
    let out = root.join("out");
    let result = prepare(&cases, &out, &[]);
    assert_eq!(result.status.code(), Some(1));
    assert!(!out.exists());
}

#[test]
fn a_directory_named_differently_from_its_case_id_is_refused() {
    let (_dir, root) = tempdir();
    let cases = root.join("cases");
    copy_dir_to(&data_case_dir("gates"), &cases.join("other-name"));
    let result = prepare(&cases, &root.join("out"), &[]);
    assert_eq!(result.status.code(), Some(1));
    assert!(stderr(&result).contains("the directory name is not the case id"));
}
