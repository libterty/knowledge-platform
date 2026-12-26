// A cited path is untrusted model output: any odd path must be unresolved, never an error.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::path::Path;

use common::{git, tempdir};
use kb_baseline::gate::future::blob_has_line;
use kb_baseline::git::Git;

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    let args = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-q",
        "-m",
        message,
    ];
    git(repo, &args);
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

/// Two commits: the first has src/a.txt (3 lines, no final newline), src/b.txt, a/b, empty.txt,
/// bin.dat (binary, 2 newlines) and run.sh (executable); the second adds later.txt.
fn repo() -> (tempfile::TempDir, Git, String, String) {
    let (dir, root) = tempdir();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::create_dir_all(repo.join("a")).expect("mkdir");
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/a.txt"), "one\ntwo\nthree").expect("write");
    std::fs::write(repo.join("src/b.txt"), "x\n").expect("write");
    std::fs::write(repo.join("a/b"), "x\n").expect("write");
    std::fs::write(repo.join("empty.txt"), "").expect("write");
    std::fs::write(repo.join("bin.dat"), b"\x00\xff\xfe\nabc\n\xc3\x28\n").expect("write");
    std::fs::write(repo.join("run.sh"), "#!/bin/sh\necho\n").expect("write");
    let first = commit(&repo, "first");
    std::fs::write(repo.join("later.txt"), "later\n").expect("write");
    let second = commit(&repo, "second");
    let reader = Git::read_only(&repo).expect("read only");
    (dir, reader, first, second)
}

#[test]
fn lines_are_counted_up_to_the_end_of_the_file() {
    let (_dir, git, first, _) = repo();
    // src/a.txt has three lines; the last has no newline.
    assert!(blob_has_line(&git, &first, "src/a.txt", 1));
    assert!(blob_has_line(&git, &first, "src/a.txt", 3));
    assert!(!blob_has_line(&git, &first, "src/a.txt", 4));
    assert!(!blob_has_line(&git, &first, "src/a.txt", 0));
    // src/b.txt ends in a newline: that does not start a second line.
    assert!(blob_has_line(&git, &first, "src/b.txt", 1));
    assert!(!blob_has_line(&git, &first, "src/b.txt", 2));
    assert!(
        blob_has_line(&git, &first, "run.sh", 2),
        "executable files count"
    );
    assert!(!blob_has_line(&git, &first, "empty.txt", 1));
}

#[test]
fn directories_and_odd_spellings_are_unresolved_not_errors() {
    let (_dir, git, first, _) = repo();
    for path in [
        "src/",
        "src",
        "src//a.txt",
        "./src/a.txt",
        "a//b",
        "a/./b",
        "src/a.txt/",
        "src/a.txt\n",
        "src/a.txt ",
        "",
        "/",
        "..",
        "../src/a.txt",
        "src/*",
        "src/a.tx?",
        ":(top)src/a.txt",
        "-x",
        "--",
        "does/not/exist",
    ] {
        assert!(!blob_has_line(&git, &first, path, 1), "{path:?}");
    }
    // A path that does resolve still does.
    assert!(blob_has_line(&git, &first, "a/b", 1));
}

#[test]
fn a_path_that_exists_only_in_a_later_commit_is_unresolved_at_the_earlier_one() {
    let (_dir, git, first, second) = repo();
    assert!(!blob_has_line(&git, &first, "later.txt", 1));
    assert!(blob_has_line(&git, &second, "later.txt", 1));
}

#[test]
fn a_binary_file_is_counted_by_its_newline_bytes_and_never_aborts() {
    let (_dir, git, first, _) = repo();
    assert!(blob_has_line(&git, &first, "bin.dat", 3));
    assert!(!blob_has_line(&git, &first, "bin.dat", 4));
}

#[test]
fn an_unknown_commit_is_unresolved() {
    let (_dir, git, _, _) = repo();
    assert!(!blob_has_line(&git, &"0".repeat(40), "src/a.txt", 1));
    assert!(!blob_has_line(&git, "not-a-sha", "src/a.txt", 1));
}
