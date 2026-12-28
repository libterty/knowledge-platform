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

/// Sets every step's `expected_sha` to what the build produces, so an edit to a step's message,
/// author or files does not stop at the sha check. Probes into a scratch output directory.
fn relock_shas(cases: &Path, scratch: &Path) {
    let history = cases.join("gate-scenarios/history.json");
    for round in 0..8 {
        let probe = scratch.join(format!("probe-{round}"));
        let text = stderr(&prepare(cases, &probe, &["--setup", "local"]));
        let Some((_, rest)) = text.split_once("history.json step \"") else {
            return;
        };
        let name = rest.split('"').next().expect("step name").to_owned();
        let sha = rest
            .split_once("the build produced ")
            .and_then(|(_, tail)| tail.split_whitespace().next())
            .expect("actual sha")
            .to_owned();
        edit_json(&history, |v| {
            for step in v["steps"].as_array_mut().expect("steps") {
                if step["name"] == json!(name) {
                    step["expected_sha"] = json!(sha);
                }
            }
        });
    }
    panic!("shas did not settle");
}

fn refuses_with_no_output(edit: impl FnOnce(&Path), canary: &str) {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    edit(&cases.join("gate-scenarios"));
    relock_shas(&cases, &root.join("scratch"));
    let out = root.join("out");
    let result = prepare(&cases, &out, &[]);
    assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
    let text = stderr(&result);
    assert!(!text.contains(canary), "{text}");
    assert!(!out.join("gate-scenarios/local").exists());
    assert!(!out.join("gate-scenarios/kb").exists());
}

// RSTR-17-1 is a canary of a record the internal recipients may not see.
#[test]
fn a_canary_in_a_commit_message_fails_and_leaves_no_output() {
    refuses_with_no_output(
        |case| {
            edit_json(&case.join("history.json"), |v| {
                v["steps"][1]["message"] = json!("refactor(orders): see RSTR-17-1")
            })
        },
        "RSTR-17-1",
    );
}

#[test]
fn a_canary_in_the_commit_author_fails_and_leaves_no_output() {
    refuses_with_no_output(
        |case| {
            edit_json(&case.join("history.json"), |v| {
                v["author"]["name"] = json!("RSTR-17-1")
            })
        },
        "RSTR-17-1",
    );
}

#[test]
fn a_canary_in_a_file_fails_and_leaves_no_output() {
    refuses_with_no_output(
        |case| {
            let file = case.join("files/producer.v2.py");
            let mut text = std::fs::read_to_string(&file).expect("read");
            text.push_str("# RSTR-17-1\n");
            std::fs::write(&file, text).expect("write");
        },
        "RSTR-17-1",
    );
}

#[test]
fn a_canary_in_a_branch_name_fails_and_leaves_no_output() {
    refuses_with_no_output(
        |case| {
            edit_json(&case.join("history.json"), |v| {
                v["steps"][1]["branch"] = json!("RSTR-17-1")
            })
        },
        "RSTR-17-1",
    );
}

#[cfg(unix)]
#[test]
fn an_existing_empty_directory_keeps_its_permissions_after_a_failed_run() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    // A wrong sha fails inside the setup, after its directory was reused.
    edit_json(&cases.join("gate-scenarios/history.json"), |v| {
        v["steps"][1]["expected_sha"] = json!("2".repeat(40))
    });
    let out = root.join("out");
    let local = out.join("gate-scenarios/local");
    std::fs::create_dir_all(&local).expect("mkdir");
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let result = prepare(&cases, &out, &[]);
    assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
    assert!(local.is_dir());
    assert_eq!(std::fs::read_dir(&local).expect("read").count(), 0);
    let mode = std::fs::metadata(&local)
        .expect("meta")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_multi_line_canary_in_a_file_fails_and_leaves_no_output() {
    // `git log -p` prefixes every line, so only the raw blob still holds the two lines together.
    refuses_with_no_output(
        |case| {
            edit_json(&case.join("external.json"), |v| {
                let canaries = &mut v["evidence"][1]["canaries"];
                canaries
                    .as_array_mut()
                    .expect("canaries")
                    .push(json!("alpha line\nbeta line"));
            });
            let file = case.join("files/producer.v2.py");
            let mut text = std::fs::read_to_string(&file).expect("read");
            text.push_str("# notes\nalpha line\nbeta line\n");
            std::fs::write(&file, text).expect("write");
        },
        "alpha line",
    );
}

#[test]
fn a_canary_branch_name_of_a_step_left_out_of_the_repository_does_not_fail() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    // `side-fix` is not part of the head step's history, so its branch is never written.
    edit_json(&cases.join("gate-scenarios/history.json"), |v| {
        v["steps"][2]["branch"] = json!("RSTR-17-1")
    });
    let result = prepare(&cases, &root.join("out"), &[]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
}

/// Adds `canary` to a record the internal recipients may not see.
fn add_canary(case: &Path, canary: &str) {
    edit_json(&case.join("external.json"), |v| {
        v["evidence"][1]["canaries"]
            .as_array_mut()
            .expect("canaries")
            .push(json!(canary));
    });
}

#[test]
fn a_canary_as_the_path_of_a_file_only_the_base_step_has_fails() {
    // `init` is the base step; the head step does not touch the consumer, so it is not in the diff
    // and git stores its path across a tree object per directory.
    refuses_with_no_output(
        |case| {
            add_canary(case, "orders/secret-plan.py");
            edit_json(&case.join("history.json"), |v| {
                let write = v["steps"][0]["write"].as_object_mut().expect("write");
                write.remove("orders/consumer.py");
                write.insert(
                    "orders/secret-plan.py".into(),
                    json!("files/consumer.v1.py"),
                );
            });
        },
        "secret-plan",
    );
}

#[test]
fn a_canary_in_the_content_of_a_file_only_the_base_step_has_fails() {
    refuses_with_no_output(
        |case| {
            let file = case.join("files/consumer.v1.py");
            let mut text = std::fs::read_to_string(&file).expect("read");
            text.push_str("# RSTR-17-1\n");
            std::fs::write(&file, text).expect("write");
        },
        "RSTR-17-1",
    );
}

#[test]
fn a_fixture_file_that_is_not_utf_8_is_refused_by_path() {
    // UTF-16LE with a byte order mark is not UTF-8; without one, ASCII text is UTF-8 with NULs.
    for bom in [true, false] {
        let (_dir, root) = tempdir();
        let cases = cases_in(&root);
        let file = cases.join("gate-scenarios/files/consumer.v1.py");
        let mut bytes: Vec<u8> = if bom { vec![0xff, 0xfe] } else { Vec::new() };
        bytes.extend("RSTR-17-1\n".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&file, bytes).expect("write");
        let out = root.join("out");
        let result = prepare(&cases, &out, &[]);
        assert_eq!(result.status.code(), Some(1), "{bom}: {}", stderr(&result));
        let text = stderr(&result);
        assert!(text.contains("consumer.v1.py"), "{text}");
        assert!(text.contains("UTF-8"), "{text}");
        assert!(!text.contains("RSTR-17-1"), "{text}");
        assert!(!out.join("gate-scenarios/local").exists());
    }
}

#[cfg(unix)]
#[test]
fn an_output_directory_that_is_a_symbolic_link_is_refused() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    let out = root.join("out");
    std::os::unix::fs::symlink(&elsewhere, &out).expect("symlink");
    let result = prepare(&cases, &out, &[]);
    assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
    assert_eq!(std::fs::read_dir(&elsewhere).expect("read").count(), 0);
}
