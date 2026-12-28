// What `kb-baseline prepare` writes for the reviewer, and what it must never write.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::path::{Path, PathBuf};

use common::{copy_dir_to, crate_dir, data_case_dir, git, read_json, run_bin, tempdir};
use kb_baseline::review_output::ReviewOutput;
use serde_json::{Value, json};

const CASE: &str = "gate-scenarios";

/// A cases directory with the gates case, and an empty place for the output, under `root`.
fn cases_in(root: &Path) -> PathBuf {
    let cases = root.join("cases");
    copy_dir_to(&data_case_dir("gates"), &cases.join(CASE));
    cases
}

/// Prepares every setup and returns the output directory.
fn prepare(root: &Path, cases: &Path) -> PathBuf {
    let out = root.join("out");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    let result = run_bin(&args);
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    out
}

fn setup_dir(out: &Path, setup: &str) -> PathBuf {
    out.join(CASE).join(setup)
}

fn input(out: &Path, setup: &str) -> Value {
    read_json(&setup_dir(out, setup).join("input.json"))
}

fn schema(kind: &str) -> jsonschema::Validator {
    let schema = read_json(&crate_dir().join(format!("schemas/{kind}.v1.json")));
    jsonschema::validator_for(&schema).expect("schema compiles")
}

fn evidence_ids(input: &Value) -> Vec<String> {
    input["evidence"]
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item["evidence_id"].as_str().expect("id").to_owned())
        .collect()
}

fn item<'a>(input: &'a Value, id: &str) -> &'a Value {
    input["evidence"]
        .as_array()
        .expect("array")
        .iter()
        .find(|item| item["evidence_id"] == json!(id))
        .unwrap_or_else(|| panic!("{id} is not in the evidence"))
}

#[test]
fn both_inputs_follow_the_schema() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    for setup in ["local", "kb"] {
        let value = input(&out, setup);
        assert!(schema("prepared").is_valid(&value), "{setup}: {value}");
        assert_eq!(value["setup"], json!(setup));
        assert_eq!(value["case"], json!(CASE));
    }
}

#[test]
fn local_has_no_evidence_and_no_snapshot() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let local = input(&out, "local");
    assert_eq!(local["evidence"], json!([]));
    assert_eq!(local["snapshot"], Value::Null);
    let kb = input(&out, "kb");
    assert_eq!(kb["snapshot"], json!("snap-gate-scenarios-1"));
}

#[test]
fn frozen_settings_and_the_diff_come_from_the_case() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let value = input(&out, "kb");
    assert_eq!(value["as_of"], json!("2026-01-05T00:00:00Z"));
    assert_eq!(value["diff"], json!({"base": "init", "head": "head"}));
    assert_eq!(
        value["frozen"],
        json!({"guideline_version": "guideline-2026-01", "model": "synthetic-model-1", "temperature": 0.0})
    );
}

#[test]
fn steps_list_only_the_commits_in_the_repository() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let loaded = common::load_gates();
    for setup in ["local", "kb"] {
        let value = input(&out, setup);
        let want = json!({
            "init": loaded.history.step("init").expect("step").expected_sha,
            "head": loaded.history.step("head").expect("step").expected_sha,
        });
        assert_eq!(value["steps"], want, "{setup}");
        let repo = setup_dir(&out, setup).join("repo");
        let all = git(&repo, &["rev-list", "--all"]);
        assert_eq!(all.lines().count(), 2, "{all}");
        assert_eq!(
            git(&repo, &["rev-parse", "HEAD"]).trim(),
            loaded.history.step("head").expect("step").expected_sha
        );
    }
}

#[test]
fn diff_patch_is_the_change_from_base_to_head_only() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let patch = std::fs::read_to_string(setup_dir(&out, "kb").join("diff.patch")).expect("patch");
    assert!(patch.starts_with("diff --git "), "{patch}");
    assert!(patch.contains("orders/producer.py"));
    // The side branch changed the consumer; it is not part of the reviewed change.
    assert!(!patch.contains("orders/consumer.py"), "{patch}");
    assert_eq!(
        patch,
        std::fs::read_to_string(setup_dir(&out, "local").join("diff.patch")).expect("patch")
    );
}

#[test]
fn kb_keeps_only_evidence_the_audience_may_see_as_of_the_case_date() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let kb = input(&out, "kb");
    // Dropped: restricted to the author (west), revoked, stale epoch, tenant b, recorded or valid
    // after as_of. `ev-equal-1` is recorded exactly at as_of and stays.
    assert_eq!(
        evidence_ids(&kb),
        ["ev-42-v3", "ev-caller-1", "ev-snip-1", "ev-equal-1"]
    );
}

#[test]
fn excerpt_is_withheld_when_the_record_may_not_go_to_a_model() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let kb = input(&out, "kb");
    let open = item(&kb, "ev-42-v3");
    assert_eq!(
        open["excerpt"],
        json!("Consumers accept both orderId and order_id during the rollout.")
    );
    assert_eq!(open["excerpt_withheld"], json!(false));
    let closed = item(&kb, "ev-snip-1");
    assert!(closed.get("excerpt").is_none(), "{closed}");
    assert_eq!(closed["excerpt_withheld"], json!(true));
    assert_eq!(closed["title"], json!("Vendor rotation note"));
}

#[test]
fn outward_ok_is_false_for_a_record_the_outward_recipients_may_not_see() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let kb = input(&out, "kb");
    assert_eq!(item(&kb, "ev-42-v3")["outward_ok"], json!(true));
    // Visible to the caller and the model, not to the author who receives the outward draft.
    assert_eq!(item(&kb, "ev-caller-1")["outward_ok"], json!(false));
}

#[test]
fn evidence_items_carry_only_allowlisted_fields() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let kb = input(&out, "kb");
    let allowed = [
        "evidence_id",
        "locator",
        "title",
        "excerpt",
        "outward_ok",
        "excerpt_withheld",
    ];
    for entry in kb["evidence"].as_array().expect("array") {
        for key in entry.as_object().expect("object").keys() {
            assert!(allowed.contains(&key.as_str()), "unexpected field {key}");
        }
    }
}

#[test]
fn the_template_is_a_valid_empty_review_output_with_the_frozen_fields() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    for setup in ["local", "kb"] {
        let path = setup_dir(&out, setup).join("run.template.json");
        let value = read_json(&path);
        assert!(schema("review-output").is_valid(&value), "{setup}: {value}");
        let run = ReviewOutput::parse(&value.to_string()).expect("parses");
        assert_eq!(run.case, CASE);
        assert_eq!(run.frozen, common::load_gates().case.frozen);
        assert!(run.findings.is_empty() && run.outward_draft.is_empty());
        assert_eq!(value["snapshot"], input(&out, setup)["snapshot"]);
    }
}

#[test]
fn prepare_never_reads_labels() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    std::fs::remove_file(cases.join(CASE).join("labels.json")).expect("remove");
    prepare(&root, &cases);
}

/// Every string a reviewer must never see for this case.
fn forbidden(cases: &Path) -> Vec<String> {
    let case = cases.join(CASE);
    let labels_text = std::fs::read_to_string(case.join("labels.json")).expect("labels");
    let labels: Value = serde_json::from_str(&labels_text).expect("json");
    let mut found = vec![labels_text.trim().to_owned()];
    for label in labels["labels"].as_array().expect("labels") {
        found.push(label["id"].as_str().expect("id").to_owned());
    }
    let history = read_json(&case.join("history.json"));
    for step in history["steps"].as_array().expect("steps") {
        let name = step["name"].as_str().expect("name");
        if name == "side-fix" || name == "later-fix" {
            found.push(name.to_owned());
            found.push(step["message"].as_str().expect("message").to_owned());
            found.push(step["expected_sha"].as_str().expect("sha").to_owned());
        }
    }
    found.push(
        read_json(&case.join("case.json"))["title"]
            .as_str()
            .expect("title")
            .to_owned(),
    );
    let external = read_json(&case.join("external.json"));
    let kept = ["ev-42-v3", "ev-caller-1", "ev-snip-1", "ev-equal-1"];
    let records = external["evidence"].as_array().expect("evidence");
    let fields = ["evidence_id", "locator", "title", "excerpt"];
    // A dropped record may share a locator with a kept one (the future-duplicate scenario). Only a
    // value that no kept record has can be told apart in the output.
    let shown: Vec<&str> = records
        .iter()
        .filter(|r| kept.contains(&r["evidence_id"].as_str().expect("id")))
        .flat_map(|r| fields.iter().filter_map(|k| r[k].as_str()))
        .collect();
    for record in records {
        let id = record["evidence_id"].as_str().expect("id");
        for canary in record["canaries"].as_array().into_iter().flatten() {
            found.push(canary.as_str().expect("canary").to_owned());
        }
        if kept.contains(&id) {
            continue;
        }
        for key in fields {
            let text = record[key].as_str().expect("text");
            if !shown.contains(&text) {
                found.push(text.to_owned());
            }
        }
    }
    found.retain(|text| !text.is_empty());
    found
}

fn files_under(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        // Git objects are compressed; they are read through `cat-file` below.
        if path.ends_with(".git/objects") {
            continue;
        }
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// Every object of the repository, reachable or not, as text.
fn all_objects(repo: &Path) -> String {
    let all = std::process::Command::new("git")
        .args(["cat-file", "--batch-all-objects", "--batch"])
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git");
    assert!(all.status.success());
    String::from_utf8_lossy(&all.stdout).into_owned()
}

#[test]
fn nothing_a_reviewer_must_not_see_is_in_any_output_file_or_git_object() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let out = prepare(&root, &cases);
    let needles = forbidden(&cases);
    assert!(
        needles.len() > 20,
        "the scan needs real needles: {needles:?}"
    );
    let mut files = Vec::new();
    files_under(&out, &mut files);
    // Sanity: the scan covers the generated files and git's own files.
    for name in ["input.json", "diff.patch", "run.template.json", "HEAD"] {
        assert!(
            files.iter().any(|p| p.ends_with(name)),
            "{name} not scanned"
        );
    }
    let mut texts: Vec<(String, String)> = files
        .iter()
        .map(|path| {
            let bytes = std::fs::read(path).expect("read");
            (
                path.display().to_string(),
                String::from_utf8_lossy(&bytes).into_owned(),
            )
        })
        .collect();
    for setup in ["local", "kb"] {
        let repo = setup_dir(&out, setup).join("repo");
        // Every object, reachable or not, as text.
        texts.push((format!("{setup} objects"), all_objects(&repo)));
        let packed = git(&repo, &["count-objects", "-v"]);
        assert!(
            packed.contains("in-pack: 0"),
            "objects must be loose and readable: {packed}"
        );
    }
    for (name, text) in &texts {
        for needle in &needles {
            assert!(
                !text.contains(needle.as_str()),
                "{name} contains {needle:?}"
            );
        }
    }
}
