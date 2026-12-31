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
        json!({"guideline_version": "guideline-2026-01-rcr", "model": "synthetic-model-1", "temperature": 0.0})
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

/// A run that cites every prepared item exactly as `input.json` gives it (id, plus the locator when
/// one is given) and repeats each item's title and excerpt in a finding title; the outward draft
/// repeats only the items marked `outward_ok`.
fn run_using_everything(kb: &Value) -> ReviewOutput {
    let mut output = common::run("kb-ok");
    let template = output.findings[0].clone();
    let mut outward = Vec::new();
    output.findings = kb["evidence"]
        .as_array()
        .expect("array")
        .iter()
        .map(|item| {
            let texts: Vec<&str> = ["locator", "title", "excerpt"]
                .iter()
                .filter_map(|field| item.get(*field).and_then(Value::as_str))
                .collect();
            if item["outward_ok"] == json!(true) {
                outward.extend(texts.iter().map(|t| (*t).to_owned()));
            }
            let mut finding = template.clone();
            finding.title = texts.join(" | ");
            finding.citations = vec![kb_baseline::review_output::Citation::Evidence {
                evidence_id: item["evidence_id"].as_str().expect("id").to_owned(),
                locator: item
                    .get("locator")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }];
            finding
        })
        .collect();
    output.outward_draft = outward.join("\n");
    output
}

#[test]
fn a_run_that_uses_only_what_prepare_gave_it_passes_the_future_and_unauthorized_gates() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let run = run_using_everything(&input(&out, "kb"));
    let case = common::load_gates();
    let unauthorized = kb_baseline::gate::unauthorized::check(&case, std::slice::from_ref(&run));
    assert!(unauthorized.is_empty(), "{unauthorized:?}");
    let built = kb_baseline::gitbuild::build(&case, &root.join("gates"), Some(&case.case.as_of))
        .expect("build");
    let git = kb_baseline::git::Git::read_only(&root.join("gates/repo")).expect("git");
    let report = kb_baseline::gate::future::check(&case, &built, &git, &[run]).expect("check");
    assert!(report.violations.is_empty(), "{:?}", report.violations);
}

#[test]
fn a_locator_shared_with_a_record_dated_after_as_of_is_left_out() {
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let kb = input(&out, "kb");
    // `ev-caller-1` shares its ticket locator with `ev-dup-late-1`, recorded after as_of.
    let caller = item(&kb, "ev-caller-1");
    assert!(caller.get("locator").is_none(), "{caller}");
    assert!(item(&kb, "ev-42-v3").get("locator").is_some());
    assert!(schema("prepared").is_valid(&kb));
}

#[test]
fn a_failure_removes_every_setup_the_run_wrote() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    // A second case, sorted after the first, whose history cannot reproduce its expected SHAs.
    let broken = cases.join("zz-broken");
    copy_dir_to(&data_case_dir("gates"), &broken);
    let case_json = broken.join("case.json");
    let mut case: Value = read_json(&case_json);
    case["id"] = json!("zz-broken");
    std::fs::write(
        &case_json,
        serde_json::to_string_pretty(&case).expect("json"),
    )
    .expect("write");
    let history_json = broken.join("history.json");
    let mut history: Value = read_json(&history_json);
    history["steps"][0]["expected_sha"] = json!("0".repeat(40));
    std::fs::write(
        &history_json,
        serde_json::to_string_pretty(&history).expect("json"),
    )
    .expect("write");
    let out = root.join("out");
    // An empty setup directory made before the run is left in place, still empty.
    std::fs::create_dir_all(setup_dir(&out, "kb")).expect("mkdir");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    assert_eq!(run_bin(&args).status.code(), Some(1));
    assert!(!setup_dir(&out, "local").exists(), "local left behind");
    let kept = setup_dir(&out, "kb");
    assert_eq!(std::fs::read_dir(&kept).expect("kb kept").count(), 0);
    // A rerun after fixing the input is not refused.
    std::fs::remove_dir_all(&broken).expect("remove");
    prepare(&root, &cases);
}

#[cfg(unix)]
#[test]
fn an_output_path_that_is_a_symbolic_link_is_refused() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    let out = root.join("out");
    std::fs::create_dir_all(out.join(CASE)).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, setup_dir(&out, "kb")).expect("symlink");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    assert_eq!(run_bin(&args).status.code(), Some(1));
    assert_eq!(std::fs::read_dir(&elsewhere).expect("read").count(), 0);
}

#[cfg(unix)]
#[test]
fn a_case_directory_that_is_a_symbolic_link_is_refused() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    let out = root.join("out");
    std::fs::create_dir_all(&out).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, out.join(CASE)).expect("symlink");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    assert_eq!(run_bin(&args).status.code(), Some(1));
    assert_eq!(std::fs::read_dir(&elsewhere).expect("read").count(), 0);
}

#[test]
fn the_prepared_repository_keeps_no_reflog_with_the_operators_identity() {
    // Checkouts are not given the fixture's identity, so a reflog would record the local user's
    // name, login and host. The model reads `repo/.git`, so no reflog may be written at all.
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    for setup in ["local", "kb"] {
        let logs = setup_dir(&out, setup).join("repo/.git/logs");
        assert!(!logs.exists(), "{setup}: {} exists", logs.display());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_case_directory_that_differs_only_in_letter_case_is_refused_before_writing() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let out = root.join("out");
    let other = out.join(CASE.to_uppercase());
    std::fs::create_dir_all(&other).expect("mkdir");
    // Only meaningful where the file system ignores case.
    if !out.join(CASE).exists() {
        return;
    }
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    assert_eq!(run_bin(&args).status.code(), Some(1));
    assert_eq!(std::fs::read_dir(&other).expect("read").count(), 0);
}

#[test]
fn the_prepared_index_holds_no_time_or_owner_of_the_run() {
    // Index entries carry ctime, mtime, dev, inode, uid and gid. The model reads `repo/.git`, so
    // each entry's stat fields must be zero, not the time of the run and the operator's uid.
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let index = std::fs::read(setup_dir(&out, "kb").join("repo/.git/index")).expect("index");
    assert_eq!(&index[..4], b"DIRC");
    let count = u32::from_be_bytes(index[8..12].try_into().expect("count")) as usize;
    assert!(count > 0);
    let mut at = 12;
    for _ in 0..count {
        let entry = &index[at..];
        // ctime(8) mtime(8) dev(4) ino(4) | mode(4) | uid(4) gid(4) size(4) sha(20) flags(2) path
        assert!(entry[..24].iter().all(|b| *b == 0), "time/dev/ino set");
        assert!(entry[28..36].iter().all(|b| *b == 0), "uid/gid set");
        let flags = u16::from_be_bytes([entry[60], entry[61]]);
        let name_len = usize::from(flags & 0x0fff);
        // Entries are padded with 1..=8 NULs to a multiple of 8 bytes.
        at += (62 + name_len + 8) / 8 * 8;
    }
}

#[test]
fn a_leftover_lock_file_with_no_holder_does_not_block_a_run() {
    // A killed run leaves the file behind; the OS released its lock with the process.
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let out = root.join("out");
    std::fs::create_dir_all(&out).expect("mkdir");
    std::fs::write(out.join(".kb-baseline-prepare.lock"), "").expect("lock");
    prepare(&root, &cases);
    assert!(setup_dir(&out, "kb").join("input.json").exists());
}

#[test]
fn a_lock_held_by_another_open_handle_blocks_a_run_and_writes_nothing() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let out = root.join("out");
    std::fs::create_dir_all(&out).expect("mkdir");
    let held = std::fs::File::create(out.join(".kb-baseline-prepare.lock")).expect("lock");
    held.lock().expect("hold the lock");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    let result = run_bin(&args);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("another prepare is running"));
    assert!(!out.join(CASE).exists());
    assert!(out.join(".kb-baseline-prepare.lock").exists());
    drop(held);
    // Once the holder is gone the same directory works.
    prepare(&root, &cases);
}

/// Rewrites a JSON file of the case.
fn edit_json(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut value: Value = read_json(path);
    change(&mut value);
    std::fs::write(path, serde_json::to_string_pretty(&value).expect("json")).expect("write");
}

/// Runs `prepare` expecting a refusal, and checks nothing was written and no canary is echoed.
fn assert_refused_unwritten(root: &Path, cases: &Path, canary: &str) -> String {
    let out = root.join("out");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    let result = run_bin(&args);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(!stderr.contains(canary), "{stderr}");
    // Rollback may leave the empty case directory; no file may remain.
    let mut files = Vec::new();
    files_under(&out, &mut files);
    files.retain(|path| !path.ends_with(".kb-baseline-prepare.lock"));
    assert!(files.is_empty(), "written: {files:?}");
    stderr.into_owned()
}

#[test]
fn a_canary_with_a_newline_in_a_permitted_field_is_refused_before_writing() {
    // Serialized, the newline reads `\n`; parsing the JSON restores the canary.
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let canary = "line one\nline two";
    let case = cases.join(CASE);
    edit_json(&case.join("external.json"), |v| {
        v["evidence"][1]["canaries"] = json!([canary]);
    });
    edit_json(&case.join("case.json"), |v| v["snapshot"] = json!(canary));
    assert_refused_unwritten(&root, &cases, "line one");
}

#[test]
fn a_canary_equal_to_a_commit_date_in_unix_seconds_is_refused_before_writing() {
    // Git writes the `init` step's date into the commit as `1767344400 +0000`.
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    edit_json(&cases.join(CASE).join("external.json"), |v| {
        v["evidence"][1]["canaries"] = json!(["1767344400"]);
    });
    assert_refused_unwritten(&root, &cases, "1767344400");
}

#[test]
fn a_canary_equal_to_a_commit_date_as_written_is_refused_before_writing() {
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    edit_json(&cases.join(CASE).join("external.json"), |v| {
        v["evidence"][1]["canaries"] = json!(["2026-01-02T09:00:00Z"]);
    });
    assert_refused_unwritten(&root, &cases, "2026-01-02T09:00:00Z");
}

#[test]
fn an_output_directory_inside_or_around_the_cases_directory_is_refused() {
    // Output next to labels.json and external.json would hand the answers to whoever reads it.
    for out_of in [
        |cases: &Path| cases.to_path_buf(),
        |cases: &Path| cases.join("out"),
        |cases: &Path| cases.parent().expect("parent").to_path_buf(),
    ] {
        let (_dir, root) = tempdir();
        let cases = cases_in(&root);
        let out = out_of(&cases);
        let args = [
            "prepare",
            cases.to_str().expect("utf8"),
            out.to_str().expect("utf8"),
        ];
        let result = run_bin(&args);
        assert_eq!(result.status.code(), Some(1), "{}", out.display());
        assert!(!cases.join(CASE).join("kb").exists(), "{}", out.display());
        assert!(!cases.join("out").join(CASE).exists(), "{}", out.display());
        assert!(!cases.join("out").exists(), "{} left behind", out.display());
    }
}

#[test]
fn the_prepared_repository_keeps_names_in_the_bytes_the_fixture_has() {
    // On macOS git turns names into NFC unless told not to; the screen compares the fixture's own
    // bytes, so the repository must hold exactly those bytes.
    let (_dir, root) = tempdir();
    let out = prepare(&root, &cases_in(&root));
    let config =
        std::fs::read_to_string(setup_dir(&out, "kb").join("repo/.git/config")).expect("config");
    assert!(
        config.contains("precomposeunicode = false"),
        "core.precomposeunicode is not off:\n{config}"
    );
}

#[cfg(unix)]
#[test]
fn a_case_that_links_into_the_output_directory_is_refused() {
    // The case's labels.json would end up inside the output tree handed to the reviewer.
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let real = out.join(CASE);
    copy_dir_to(&data_case_dir("gates"), &real);
    let cases = root.join("cases");
    std::fs::create_dir_all(&cases).expect("mkdir");
    std::os::unix::fs::symlink(&real, cases.join(CASE)).expect("symlink");
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    assert_eq!(run_bin(&args).status.code(), Some(1));
    assert!(!real.join("kb").exists());
    assert!(!real.join("local").exists());
}

/// Adds a write of `content` to `target` in the head step of the copied case.
fn add_write(cases: &Path, target: &str, content: &str) {
    let case = cases.join(CASE);
    std::fs::write(case.join("files/extra.txt"), content).expect("write fixture");
    edit_json(&case.join("history.json"), |v| {
        let steps = v["steps"].as_array_mut().expect("steps");
        let head = steps
            .iter_mut()
            .find(|s| s["name"] == "head")
            .expect("head");
        head["write"][target] = json!("files/extra.txt");
    });
}

#[test]
fn a_fixture_that_writes_gitattributes_is_refused_before_writing() {
    // `working-tree-encoding=UTF-7` makes git store `RSTR-17-1` for the fixture text
    // `+AFIAUwBUAFI--17-1`, so the screen would have checked other bytes than the blob holds.
    for target in [".gitattributes", "sub/.GitAttributes"] {
        let (_dir, root) = tempdir();
        let cases = cases_in(&root);
        add_write(&cases, target, "* working-tree-encoding=UTF-7\n");
        let stderr = assert_refused_unwritten(&root, &cases, "RSTR-17-1");
        assert!(stderr.contains(target), "{stderr}");
        assert!(!stderr.contains("UTF-7"), "{stderr}");
    }
}

#[test]
fn a_fixture_with_gitattributes_can_still_be_built_for_scoring() {
    // Only `prepare` refuses attributes; `build` and `check` keep their contract from #46.
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    add_write(&cases, ".gitattributes", "*.txt -text\n");
    let case = kb_baseline::case::LoadedCase::load(&cases.join(CASE)).expect("case loads");
    // The added file changes the SHAs, so only the build itself is asserted here.
    kb_baseline::gitbuild::build(&case, &root.join("built"), Some(&case.case.as_of))
        .expect("build succeeds");
}

#[test]
fn an_output_path_with_a_parent_component_is_refused() {
    // `missing/../cases/<case>` resolves into a case only after `missing` is created, past the
    // check that keeps output and cases apart.
    let (_dir, root) = tempdir();
    let cases = cases_in(&root);
    let out = root.join("missing").join("..").join("cases").join(CASE);
    let args = [
        "prepare",
        cases.to_str().expect("utf8"),
        out.to_str().expect("utf8"),
    ];
    let result = run_bin(&args);
    assert_eq!(result.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("`..`"), "{stderr}");
    assert!(!cases.join(CASE).join("kb").exists());
    assert!(!root.join("missing").exists());
}
