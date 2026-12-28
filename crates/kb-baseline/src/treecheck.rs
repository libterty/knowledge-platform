//! Checks that what git stored is what the screen saw.
//!
//! The screen reads the fixture's bytes. Git can store other bytes for the same file when a
//! conversion applies (attributes, filters, line endings, working-tree encodings), and the reviewer
//! model reads the repository. After a build, every blob of every built commit must be
//! byte-identical to the fixture file written at that step.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::Error;
use crate::git::Git;

/// What a commit's tree must hold: repository path to file bytes.
pub type Tree<'a> = BTreeMap<&'a str, &'a [u8]>;

/// Fails when the tree of `commit` differs from `expected` in its set of files or in any file's
/// bytes. The error names the fixture path, never content.
pub fn verify(git: &Git, commit: &str, expected: &Tree<'_>) -> Result<(), Error> {
    let at = format!("repository commit {commit}");
    let listing = git.run_bytes(&["ls-tree", "-r", "-z", "--full-tree", commit], &[])?;
    let entries = parse_listing(&listing).ok_or_else(|| Error::new(&at, "cannot read the tree"))?;
    check_same_files(&at, &entries, expected)?;
    let oids: String = entries.iter().map(|(_, oid)| format!("{oid}\n")).collect();
    let blobs = git.run_bytes(&["cat-file", "--batch"], oids.as_bytes())?;
    let mut rest = blobs.as_slice();
    for (path, oid) in &entries {
        let (content, after) = next_blob(rest, oid)
            .ok_or_else(|| Error::new(&at, format!("{path}: cannot read the stored file")))?;
        rest = after;
        if expected.get(path) != Some(&content) {
            return Err(Error::new(
                path,
                "git stored other bytes than the fixture file (an attribute or filter converted it)",
            ));
        }
    }
    Ok(())
}

/// The tree and the fixture must list the same files. A missing file is named (it is a fixture
/// path); an extra one is not, since it is not from the fixture.
fn check_same_files(at: &str, entries: &[(&str, &str)], expected: &Tree<'_>) -> Result<(), Error> {
    let stored: BTreeSet<&str> = entries.iter().map(|(path, _)| *path).collect();
    if let Some(path) = expected.keys().find(|path| !stored.contains(*path)) {
        return Err(Error::new(
            path,
            "the fixture wrote this file but the tree lacks it",
        ));
    }
    if stored.len() != expected.len() {
        return Err(Error::new(
            at,
            "the tree holds a file the fixture did not write",
        ));
    }
    Ok(())
}

/// (path, blob id) of every entry in `ls-tree -r -z` output. None when an entry is not
/// `<mode> blob <id>\t<path>` with a UTF-8 path (fixture paths are ASCII; a link or a submodule
/// is not a file the fixture wrote).
fn parse_listing(listing: &[u8]) -> Option<Vec<(&str, &str)>> {
    let text = std::str::from_utf8(listing).ok()?;
    text.split_terminator('\0')
        .map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut fields = meta.split(' ');
            let (_mode, kind, oid) = (fields.next()?, fields.next()?, fields.next()?);
            (kind == "blob").then_some((path, oid))
        })
        .collect()
}

/// The next `cat-file --batch` record (`<id> blob <size>\n<content>\n`) for `oid`, and what follows.
fn next_blob<'b>(batch: &'b [u8], oid: &str) -> Option<(&'b [u8], &'b [u8])> {
    let newline = batch.iter().position(|byte| *byte == b'\n')?;
    let header = std::str::from_utf8(batch.get(..newline)?).ok()?;
    let mut fields = header.split(' ');
    let (id, kind, size) = (fields.next()?, fields.next()?, fields.next()?);
    if id != oid || kind != "blob" {
        return None;
    }
    let start = newline.checked_add(1)?;
    let end = start.checked_add(size.parse::<usize>().ok()?)?;
    let content = batch.get(start..end)?;
    let rest = batch.get(end.checked_add(1)?..)?;
    Some((content, rest))
}

#[cfg(test)]
mod tests {
    use super::{Tree, verify};
    use crate::git::Git;

    const ENV: [(&str, &str); 6] = [
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
    ];

    #[allow(clippy::expect_used)]
    /// A repository holding one commit made from `files`, and that commit's SHA.
    fn commit(files: &[(&str, &[u8])]) -> (tempfile::TempDir, Git, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canon");
        let repo = root.join("repo");
        std::fs::create_dir(&repo).expect("mkdir");
        let config = root.join("gitconfig");
        std::fs::write(&config, "").expect("config");
        let git = Git::new(repo.clone(), root.clone(), config, root);
        git.run(&["init", "-q", "--initial-branch=main"], &[])
            .expect("init");
        for (path, bytes) in files {
            std::fs::write(repo.join(path), bytes).expect("write");
        }
        git.run(&["add", "--all", "--force"], &[]).expect("add");
        git.run(&["commit", "-q", "--allow-empty", "-m", "m"], &ENV)
            .expect("commit");
        let sha = git.run(&["rev-parse", "HEAD"], &[]).expect("sha");
        (dir, git, sha.trim().to_owned())
    }

    fn tree<'a>(files: &[(&'a str, &'a [u8])]) -> Tree<'a> {
        files.iter().copied().collect()
    }

    #[test]
    fn a_tree_equal_to_the_fixture_passes() {
        let files: [(&str, &[u8]); 2] = [("a.txt", b"one\n"), ("b.bin", b"\xff\x00\r\n")];
        let (_dir, git, sha) = commit(&files);
        verify(&git, &sha, &tree(&files)).expect("same bytes");
    }

    #[test]
    fn an_empty_tree_equal_to_the_fixture_passes() {
        let (_dir, git, sha) = commit(&[]);
        verify(&git, &sha, &tree(&[])).expect("no files");
    }

    #[test]
    fn a_blob_that_git_converted_is_refused_with_the_path_only() {
        // `ident` collapses `$Id: ...$` to `$Id$` when the file is added.
        let (_dir, git, sha) = commit(&[
            (".gitattributes", b"* ident\n"),
            ("a.txt", b"$Id: SECRET-1$\n"),
        ]);
        let expected = tree(&[
            (".gitattributes", b"* ident\n"),
            ("a.txt", b"$Id: SECRET-1$\n"),
        ]);
        let err = verify(&git, &sha, &expected).expect_err("converted");
        let text = err.to_string();
        assert!(text.contains("a.txt"), "{text}");
        assert!(!text.contains("SECRET-1"), "{text}");
    }

    #[test]
    fn a_file_the_fixture_did_not_write_is_refused() {
        let (_dir, git, sha) = commit(&[("a.txt", b"x"), ("extra.txt", b"y")]);
        let err = verify(&git, &sha, &tree(&[("a.txt", b"x")])).expect_err("extra file");
        assert!(!err.to_string().contains("extra.txt"), "{err}");
    }

    #[test]
    fn a_file_the_fixture_wrote_but_git_lacks_is_refused() {
        let (_dir, git, sha) = commit(&[("a.txt", b"x")]);
        let expected = tree(&[("a.txt", b"x"), ("b.txt", b"y")]);
        let err = verify(&git, &sha, &expected).expect_err("missing file");
        assert!(err.to_string().contains("b.txt"), "{err}");
    }

    #[test]
    fn a_large_tree_does_not_stall_the_pipe() {
        let big = vec![b'x'; 300_000];
        let names: Vec<String> = (0..40).map(|n| format!("f{n}.txt")).collect();
        let files: Vec<(&str, &[u8])> =
            names.iter().map(|n| (n.as_str(), big.as_slice())).collect();
        let (_dir, git, sha) = commit(&files);
        verify(&git, &sha, &tree(&files)).expect("same bytes");
    }
}
