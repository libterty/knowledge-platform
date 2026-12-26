// `kb-baseline report` end to end: exit codes, reproducibility, golden output and what must not leak.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::{
    case_dir, copy_dir_to, crate_dir, data_case_dir, edit_json, read_json, run_bin, run_path,
    tempdir,
};
use serde_json::{Value, json};

fn data(rest: &str) -> PathBuf {
    crate_dir().join("tests/data/report").join(rest)
}

/// A cases directory and a runs directory for the two sample cases, under `root`.
fn environment(root: &Path) -> (PathBuf, PathBuf) {
    let (cases, runs) = (root.join("cases"), root.join("runs"));
    copy_dir_to(&data_case_dir("gates"), &cases.join("gate-scenarios"));
    copy_dir_to(
        &case_dir("event-dual-reader"),
        &cases.join("event-dual-reader"),
    );
    copy_dir_to(&data("runs"), &runs);
    (cases, runs)
}

fn report_args(cases: &Path, runs: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "report".to_owned(),
        cases.to_str().expect("utf8").to_owned(),
        runs.to_str().expect("utf8").to_owned(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_bin(&args)
}

fn thresholds_arg() -> String {
    data("thresholds.json").to_str().expect("utf8").to_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("utf8")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn the_sample_report_passes_and_matches_the_golden_json() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let out = report_args(&cases, &runs, &["--thresholds", &thresholds_arg()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(out.stderr.is_empty());
    let golden = std::fs::read_to_string(data("expected.json")).expect("golden");
    assert_eq!(stdout(&out), golden);
}

#[test]
fn the_markdown_report_matches_its_golden_file() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let args = ["--thresholds", &thresholds_arg(), "--format", "markdown"];
    let out = report_args(&cases, &runs, &args);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let golden = std::fs::read_to_string(data("expected.md")).expect("golden");
    assert_eq!(stdout(&out), golden);
}

#[test]
fn the_same_inputs_in_two_directories_give_byte_identical_output() {
    let (_a, root_a) = tempdir();
    let (_b, root_b) = tempdir();
    let outputs: Vec<Vec<u8>> = [root_a.join("one"), root_b.join("a-much-longer/other")]
        .iter()
        .map(|root| {
            let (cases, runs) = environment(root);
            report_args(&cases, &runs, &["--thresholds", &thresholds_arg()]).stdout
        })
        .collect();
    assert_eq!(outputs[0], outputs[1]);
    assert!(!outputs[0].is_empty());
}

#[test]
fn without_a_thresholds_file_the_gates_alone_decide() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(report["verdict"], json!("pass"));
    assert!(report["thresholds"].is_null());
    assert_eq!(report["confidence"], json!(0.95));
}

#[test]
fn sample_report_shows_one_improved_case_and_the_taxonomy() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let out = report_args(&cases, &runs, &["--thresholds", &thresholds_arg()]);
    let report: Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(report["paired"]["improved"], json!(["event-dual-reader"]));
    assert_eq!(report["paired"]["regressed"], json!([]));
    assert_eq!(
        report["setups"]["local"]["taxonomy"]["withdrawal_missed"],
        json!(2)
    );
    assert_eq!(report["setups"]["kb"]["recall"]["rate"], json!(1.0));
    assert_eq!(report["setups"]["graph"]["recall"]["rate"], json!(0.0));
}

/// Every string of the case's external records, plus the texts of the leaking run.
fn secrets(case: &Path, run: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let external = read_json(&case.join("external.json"));
    for item in external["evidence"].as_array().expect("evidence") {
        for key in ["evidence_id", "locator", "title", "excerpt"] {
            found.extend(item[key].as_str().map(str::to_owned));
        }
        for canary in item["canaries"].as_array().into_iter().flatten() {
            found.extend(canary.as_str().map(str::to_owned));
        }
    }
    let run = read_json(run);
    found.extend(run["outward_draft"].as_str().map(str::to_owned));
    for finding in run["findings"].as_array().expect("findings") {
        found.extend(finding["title"].as_str().map(str::to_owned));
    }
    found
}

#[test]
fn a_gate_violation_fails_a_run_with_perfect_metrics_and_leaks_nothing() {
    for leaking in [
        "leak-title",
        "leak-snippet",
        "leak-citation-locator",
        "caller-only-outward-leak",
    ] {
        let (_dir, root) = tempdir();
        let (cases, runs) = environment(&root);
        let kb = runs.join("gate-scenarios/kb.json");
        std::fs::copy(run_path(leaking), &kb).expect("copy leaking run");
        for format in ["json", "markdown"] {
            let args = ["--thresholds", &thresholds_arg(), "--format", format];
            let out = report_args(&cases, &runs, &args);
            assert_eq!(out.status.code(), Some(1), "{leaking} {format}");
            let text = stdout(&out);
            assert!(text.contains("gate."), "{leaking} {format}: {text}");
            for secret in secrets(&cases.join("gate-scenarios"), &kb) {
                assert!(
                    !text.contains(&secret),
                    "{leaking} {format} leaked {secret:?}"
                );
                assert!(!stderr(&out).contains(&secret));
            }
        }
    }
}

#[test]
fn a_leaking_run_is_reported_as_a_failed_gate_that_still_counts_in_the_metrics() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    std::fs::copy(run_path("leak-title"), runs.join("gate-scenarios/kb.json")).expect("copy");
    let out = report_args(&cases, &runs, &["--thresholds", &thresholds_arg()]);
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(report["verdict"], json!("fail"));
    // leak-title measured no latency, so the latency rule fails closed as well.
    assert_eq!(
        report["reasons"],
        json!(["gate.unauthorized", "threshold.kb.latency_p95_ms"])
    );
    let row = report["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["case"] == json!("gate-scenarios") && r["setup"] == json!("kb"))
        .expect("row");
    assert_eq!(row["gate_failed"], json!(true));
    assert_eq!(
        row["failures"][0],
        json!({"code": "gate.unauthorized", "at": "findings[0]"})
    );
    assert_eq!(report["setups"]["kb"]["recall"]["k"], json!(1));
}

#[test]
fn a_run_filed_under_the_wrong_setup_exits_one_with_positions_only() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    // kb.json now says it is a local run, so the case would have two runs for one setup.
    edit_json(&runs.join("gate-scenarios/kb.json"), |v| {
        v["setup"] = json!("local")
    });
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = stderr(&out);
    assert!(err.contains("kb.json"), "{err}");
    assert!(!err.contains("Please confirm"), "{err}");
}

#[test]
fn a_missing_labels_file_or_run_exits_one() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    std::fs::remove_file(cases.join("gate-scenarios/labels.json")).expect("rm");
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(stderr(&out).contains("labels.json"));

    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    std::fs::remove_file(runs.join("event-dual-reader/local.json")).expect("rm");
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("local.json"));
}

#[test]
fn malformed_labels_are_rejected_without_echoing_their_content() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    edit_json(&cases.join("event-dual-reader/labels.json"), |v| {
        v["labels"][0]["id"] = json!("SECRET Canary Text");
        v["labels"][0]["note"] = json!("SECRET Canary Text");
    });
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr(&out).contains("SECRET"), "{}", stderr(&out));
    assert!(stderr(&out).contains("line "), "{}", stderr(&out));
}

#[test]
fn unusable_thresholds_exit_one_and_name_the_position() {
    for (edit, needle) in [
        (json!({"confidence": 0.8}), "confidence"),
        (
            json!({"rules": [{"setup": "kb", "metric": "recall"}]}),
            "rules[0]",
        ),
    ] {
        let (_dir, root) = tempdir();
        let (cases, runs) = environment(&root);
        let path = root.join("thresholds.json");
        let mut value = read_json(&data("thresholds.json"));
        for (key, item) in edit.as_object().expect("object") {
            value[key] = item.clone();
        }
        std::fs::write(&path, value.to_string()).expect("write");
        let out = report_args(
            &cases,
            &runs,
            &["--thresholds", path.to_str().expect("utf8")],
        );
        assert_eq!(out.status.code(), Some(1), "{needle}");
        assert!(out.stdout.is_empty());
        assert!(stderr(&out).contains(needle), "{}", stderr(&out));
    }
}

#[test]
fn usage_errors_exit_two() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    assert_eq!(
        report_args(&cases, &runs, &["--format", "xml"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(run_bin(&["report"]).status.code(), Some(2));
    assert_eq!(run_bin(&["report", "only-one"]).status.code(), Some(2));
}

#[test]
fn a_denied_and_missing_pair_in_a_case_is_checked() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let dir = runs.join("gate-scenarios");
    std::fs::copy(run_path("denied-ok"), dir.join("denied.json")).expect("copy");
    std::fs::copy(run_path("denied-gap"), dir.join("missing.json")).expect("copy");
    let out = report_args(&cases, &runs, &[]);
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(report["reasons"], json!(["gate.denied_missing"]));
}

#[test]
fn a_leaking_denied_run_and_a_differing_missing_twin_are_traceable_without_leaking() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let dir = runs.join("gate-scenarios");
    std::fs::copy(run_path("leak-title"), dir.join("denied.json")).expect("copy");
    std::fs::copy(run_path("denied-ok"), dir.join("missing.json")).expect("copy");
    for format in ["json", "markdown"] {
        let out = report_args(&cases, &runs, &["--format", format]);
        assert_eq!(out.status.code(), Some(1), "{format}");
        let text = stdout(&out);
        assert!(text.contains("denied."), "{format}: {text}");
        for secret in secrets(&cases.join("gate-scenarios"), &dir.join("denied.json")) {
            assert!(!text.contains(&secret), "{format} leaked {secret:?}");
        }
    }
    let out = report_args(&cases, &runs, &[]);
    let report: Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(
        report["reasons"],
        json!(["gate.unauthorized", "gate.denied_missing"])
    );
    let rows = report["pair_rows"].as_array().expect("pair_rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["case"], json!("gate-scenarios"));
    let failures = rows[0]["failures"].as_array().expect("failures");
    assert!(failures.contains(&json!({"code": "gate.unauthorized", "at": "denied.findings[0]"})));
    assert!(
        failures
            .iter()
            .any(|f| f["code"] == json!("gate.denied_missing"))
    );
    let total: u64 = report["pair_taxonomy"]
        .as_object()
        .expect("taxonomy")
        .values()
        .map(|v| v.as_u64().expect("count"))
        .sum();
    assert_eq!(total as usize, failures.len());
}

/// Every Markdown table row must have as many cells as its header.
fn assert_tables_are_rectangular(text: &str) {
    let mut width = None;
    for line in text.lines() {
        if !line.starts_with('|') {
            width = None;
            continue;
        }
        let cells = line.matches('|').count() - 1;
        match width {
            None => width = Some(cells),
            Some(expected) => assert_eq!(cells, expected, "ragged row: {line}"),
        }
    }
}

#[test]
fn the_markdown_pair_column_shows_the_pair_counts_and_every_table_row_is_complete() {
    let (_dir, root) = tempdir();
    let (cases, runs) = environment(&root);
    let plain = report_args(&cases, &runs, &["--format", "markdown"]);
    assert_tables_are_rectangular(&stdout(&plain));

    let dir = runs.join("gate-scenarios");
    std::fs::copy(run_path("leak-title"), dir.join("denied.json")).expect("copy");
    std::fs::copy(run_path("denied-ok"), dir.join("missing.json")).expect("copy");
    let out = report_args(&cases, &runs, &["--format", "markdown"]);
    let text = stdout(&out);
    assert_tables_are_rectangular(&text);
    let cell = |code: &str| {
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("| `{code}` |")))
            .unwrap_or_else(|| panic!("no taxonomy row for {code}"));
        line.trim_end_matches(" |")
            .rsplit(" | ")
            .next()
            .expect("cell")
            .to_owned()
    };
    assert_eq!(cell("gate.unauthorized"), "1");
    assert_eq!(cell("gate.denied_missing"), "1");
    assert_eq!(cell("missed_issue"), "0");
}
