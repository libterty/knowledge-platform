// Builds the synthetic case into real git repositories and checks that the result is the same everywhere.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{BIN, case_dir, copy_case, edit_json, git, tempdir};
use kb_baseline::case::LoadedCase;
use kb_baseline::gitbuild::{Built, build, build_for_review};
use kb_baseline::time::Timestamp;
use serde_json::{Value, json};

const CASE: &str = "event-dual-reader";

fn load() -> LoadedCase {
    LoadedCase::load(&case_dir(CASE)).expect("fixture loads")
}

fn expected(loaded: &LoadedCase, step: &str) -> String {
    loaded
        .history
        .step(step)
        .expect("step")
        .expected_sha
        .clone()
}

fn build_in(path: &Path, up_to: Option<&Timestamp>) -> Built {
    build(&load(), path, up_to).expect("build")
}

fn repo_of(out: &Path) -> PathBuf {
    out.join("repo")
}

#[test]
fn same_sha_in_two_directories_and_equal_to_the_locked_one() {
    let loaded = load();
    let (_a, a) = tempdir();
    let (_b, b) = tempdir();
    let first = build_in(&a.join("out"), None);
    let second = build_in(&b.join("out"), None);
    for step in &loaded.history.steps {
        assert_eq!(
            first.sha(&step.name),
            second.sha(&step.name),
            "{}",
            step.name
        );
        assert_eq!(
            first.sha(&step.name),
            Some(step.expected_sha.as_str()),
            "{}",
            step.name
        );
    }
    assert_eq!(
        first.head.as_deref(),
        Some(expected(&loaded, "head").as_str())
    );
}

#[test]
fn head_of_the_repository_is_the_case_head() {
    let (_dir, root) = tempdir();
    let built = build_in(&root.join("out"), None);
    let repo = repo_of(&root.join("out"));
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        built.head.expect("head")
    );
    // HEAD is detached at the head step, so no later commit on the same branch can move it.
    assert_eq!(git(&repo, &["branch", "--show-current"]).trim(), "");
}

/// A copy of the case where `later-fix` continues the head step's branch, after `as_of`.
fn case_with_later_commit_on_head_branch(case: &Path) {
    copy_case(CASE, case);
    edit_json(&case.join("history.json"), |v| {
        v["steps"][2]["branch"] = json!("topic");
        v["steps"][2]["parent"] = json!("head");
    });
}

#[test]
fn head_stays_at_the_head_step_when_a_later_step_extends_its_branch() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    case_with_later_commit_on_head_branch(&case);
    let loaded = LoadedCase::load(&case).expect("loads");
    let out = root.join("out");
    let built = build(&loaded, &out, None).expect("build");
    let repo = repo_of(&out);
    let head = built.head.expect("head");
    assert_eq!(head, expected(&load(), "head"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), head);
    assert_ne!(git(&repo, &["rev-parse", "topic"]).trim(), head);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    let consumer = std::fs::read_to_string(repo.join("orders/consumer.py")).expect("read");
    let at_head = git(&repo, &["show", &format!("{head}:orders/consumer.py")]);
    assert_eq!(consumer, at_head);
}

#[test]
fn head_is_the_case_head_with_a_cutoff_too() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    case_with_later_commit_on_head_branch(&case);
    let loaded = LoadedCase::load(&case).expect("loads");
    let cutoff = loaded.case.as_of.clone();
    let out = root.join("out");
    let built = build(&loaded, &out, Some(&cutoff)).expect("build");
    assert_eq!(built.sha("later-fix"), None);
    let head = built.head.expect("head");
    assert_eq!(git(&repo_of(&out), &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(head, expected(&load(), "head"));
}

#[test]
fn hostile_environment_does_not_change_the_sha() {
    let (_dir, root) = tempdir();
    let config = root.join("hostile.gitconfig");
    std::fs::write(
        &config,
        "[commit]\n\tgpgsign = true\n[core]\n\tautocrlf = true\n\teol = crlf\n[user]\n\tname = Evil\n\temail = evil@example.invalid\n",
    )
    .expect("config");
    let home = root.join("home");
    std::fs::create_dir(&home).expect("home");
    std::fs::copy(&config, home.join(".gitconfig")).expect("home config");
    let out = Command::new(BIN)
        .args(["build"])
        .arg(case_dir(CASE))
        .arg(root.join("out"))
        .env("GIT_CONFIG_GLOBAL", &config)
        .env("HOME", &home)
        .env("TZ", "Asia/Taipei")
        .env("GIT_AUTHOR_NAME", "Evil")
        .env("GIT_COMMITTER_DATE", "2030-01-01T00:00:00Z")
        .env("GIT_DIR", root.join("nowhere"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.autocrlf")
        .env("GIT_CONFIG_VALUE_0", "true")
        .output()
        .expect("spawn");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("json stdout");
    assert_eq!(report["head"], json!(expected(&load(), "head")));
}

#[test]
fn bad_path_fails_before_any_file_is_written() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    edit_json(&case.join("history.json"), |v| {
        v["steps"][1]["write"] = json!({"../evil": "files/producer.v2.py"});
    });
    let before = names_in(&root);
    let out = Command::new(BIN)
        .arg("build")
        .arg(&case)
        .arg(root.join("out"))
        .output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(names_in(&root), before, "nothing new next to the case");
    assert!(!root.join("out").exists());
    assert!(!root.join("evil").exists());
    assert!(String::from_utf8_lossy(&out.stderr).contains("history.json"));
}

#[test]
fn missing_source_file_fails_before_any_file_is_written() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    std::fs::remove_file(case.join("files/producer.v2.py")).expect("remove");
    let loaded = LoadedCase::load(&case).expect("still valid");
    let err = build(&loaded, &root.join("out"), None).expect_err("missing source");
    assert!(err.to_string().contains("producer.v2.py"), "{err}");
    assert!(!root.join("out").exists());
}

#[test]
fn up_to_the_cutoff_leaves_later_commits_out() {
    let loaded = load();
    let (_dir, root) = tempdir();
    let cutoff = loaded.case.as_of.clone();
    let built = build_in(&root.join("cut"), Some(&cutoff));
    assert_eq!(built.sha("later-fix"), None);
    let repo = repo_of(&root.join("cut"));
    let all = git(&repo, &["rev-list", "--all"]);
    assert!(!all.contains(&expected(&loaded, "later-fix")), "{all}");
    assert!(all.contains(&expected(&loaded, "head")));
    assert!(git(&repo, &["rev-parse", "main"]).trim() == expected(&loaded, "init"));

    let full = build_in(&root.join("full"), None);
    assert!(full.sha("later-fix").is_some());
    let all_full = git(&repo_of(&root.join("full")), &["rev-list", "--all"]);
    assert!(all_full.contains(&expected(&loaded, "later-fix")));
}

#[test]
fn repository_has_no_remote_and_no_leftovers() {
    let (_dir, root) = tempdir();
    build_in(&root.join("out"), None);
    let repo = repo_of(&root.join("out"));
    assert_eq!(git(&repo, &["remote"]), "");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(names_in(&root.join("out")), vec!["repo".to_owned()]);
}

#[test]
fn commit_dates_match_the_history() {
    let loaded = load();
    let (_dir, root) = tempdir();
    let built = build_in(&root.join("out"), None);
    let repo = repo_of(&root.join("out"));
    for step in &loaded.history.steps {
        let sha = built.sha(&step.name).expect("built");
        for format in ["--format=%cI", "--format=%aI"] {
            let date = git(&repo, &["log", "-1", format, sha]);
            assert_eq!(
                date.trim().replace("+00:00", "Z"),
                step.date.as_str(),
                "{}",
                step.name
            );
        }
        let author = git(&repo, &["log", "-1", "--format=%an <%ae>|%cn <%ce>", sha]);
        assert_eq!(
            author.trim(),
            "Fixture <fixture@example.invalid>|Fixture <fixture@example.invalid>"
        );
    }
}

#[test]
fn commit_message_is_data_not_a_command() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    let message = "chore: $(touch pwned) `touch pwned2`; touch pwned3 && echo $HOME";
    edit_json(&case.join("history.json"), |v| {
        v["steps"][0]["message"] = json!(message)
    });
    let loaded = LoadedCase::load(&case).expect("loads");
    let out = root.join("out");
    let built = build(&loaded, &out, None).expect("build");
    let repo = repo_of(&out);
    let sha = built.sha("init").expect("built");
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%B", sha]).trim_end(),
        message
    );
    for name in ["pwned", "pwned2", "pwned3"] {
        assert!(!repo.join(name).exists() && !out.join(name).exists() && !root.join(name).exists());
        assert!(!std::env::current_dir().expect("cwd").join(name).exists());
    }
}

#[test]
fn files_are_committed_as_regular_files_with_exact_content() {
    let (_dir, root) = tempdir();
    let built = build_in(&root.join("out"), None);
    let repo = repo_of(&root.join("out"));
    let sha = built.sha("head").expect("built");
    let tree = git(&repo, &["ls-tree", "-r", sha]);
    assert_eq!(tree.lines().count(), 3, "{tree}");
    assert!(
        tree.lines().all(|line| line.starts_with("100644 blob ")),
        "{tree}"
    );
    let producer = git(&repo, &["show", &format!("{sha}:orders/producer.py")]);
    assert!(producer.contains("order_id") && !producer.contains("orderId"));
}

#[test]
fn wrong_expected_sha_is_reported_with_the_actual_one() {
    let loaded = load();
    let (_dir, root) = tempdir();
    let built = build(&loaded, &root.join("out"), None).expect("build");
    assert!(built.check(&loaded.history).is_ok());

    let mut tampered = loaded.history.clone();
    tampered.steps[1].expected_sha = "1".repeat(40);
    let err = built.check(&tampered).expect_err("mismatch");
    let text = err.to_string();
    assert!(
        text.contains("head")
            && text.contains(&"1".repeat(40))
            && text.contains(built.sha("head").expect("sha"))
    );
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn tree_paths_are_the_fixture_keys_byte_for_byte() {
    let loaded = load();
    let (_dir, root) = tempdir();
    let built = build_in(&root.join("out"), None);
    let repo = repo_of(&root.join("out"));
    let sha = built.sha("head").expect("built");
    let listed = git(
        &repo,
        &[
            "-c",
            "core.quotepath=off",
            "ls-tree",
            "-r",
            "--name-only",
            sha,
        ],
    );
    let mut in_tree: Vec<&str> = listed.lines().collect();
    in_tree.sort_unstable();
    let mut keys: Vec<&str> = loaded.history.steps[0]
        .write
        .keys()
        .map(|key| key.as_str())
        .collect();
    keys.sort_unstable();
    assert_eq!(in_tree, keys);
}

#[test]
fn git_options_pin_unicode_and_case_handling() {
    // Only macOS defaults differ, so Linux cannot observe the effect; this guards the pin itself.
    let src = std::fs::read_to_string(common::crate_dir().join("src/git.rs")).expect("read");
    assert!(src.contains("core.precomposeUnicode=false"));
    assert!(src.contains("core.ignoreCase=false"));
}

#[test]
fn symlinked_directory_in_files_cannot_pull_in_outside_content() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    let outside = root.join("outside");
    std::fs::create_dir(&outside).expect("mkdir");
    std::fs::write(outside.join("x.py"), "SECRET = 1\n").expect("write");
    std::os::unix::fs::symlink(&outside, case.join("files/sub")).expect("symlink");
    edit_json(&case.join("history.json"), |v| {
        v["steps"][1]["write"] = json!({"orders/x.py": "files/sub/x.py"});
    });
    let loaded = LoadedCase::load(&case).expect("loads");
    let out = root.join("out");
    let err = build(&loaded, &out, None).expect_err("must refuse");
    assert!(err.to_string().contains("sub/x.py"), "{err}");
    assert!(!out.exists(), "nothing is created before the check");
}

#[test]
fn symlinked_files_directory_is_refused() {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_case(CASE, &case);
    let moved = root.join("moved-files");
    std::fs::rename(case.join("files"), &moved).expect("move");
    std::os::unix::fs::symlink(&moved, case.join("files")).expect("symlink");
    let loaded = LoadedCase::load(&case).expect("loads");
    let out = root.join("out");
    assert!(build(&loaded, &out, None).is_err());
    assert!(!out.exists());
}

#[test]
fn review_build_keeps_only_the_head_and_its_ancestors_dated_by_as_of() {
    // In the gates case `side-fix` is dated before `as_of` but is not an ancestor of the head, and
    // `later-fix` is dated after it. A date cutoff alone would let `side-fix` into the repository.
    let loaded = common::load_gates();
    let (_dir, root) = tempdir();
    let out = root.join("out");
    let built = build_for_review(&loaded, &out, &|_| Ok(())).expect("build");
    let names: Vec<&str> = built.steps.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["init", "head"]);
    built.check(&loaded.history).expect("locked SHAs");
    let all = git(&repo_of(&out), &["rev-list", "--all"]);
    for left_out in ["side-fix", "later-fix"] {
        let sha = &loaded.history.step(left_out).expect("step").expected_sha;
        assert!(!all.contains(sha.as_str()), "{left_out} leaked: {all}");
    }
    assert_eq!(all.lines().count(), 2, "{all}");
    assert_eq!(
        git(&repo_of(&out), &["rev-parse", "HEAD"]).trim(),
        built.head.expect("head")
    );
}
