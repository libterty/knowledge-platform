//! Reads the tree of one commit into memory: `git ls-tree -r -z -l`, then `git cat-file --batch`.
//!
//! Only regular blobs of Rust files that fit an item are read. Symlinks and submodules are never
//! followed, only listed. Repository code is data here: nothing is built, run or checked out.

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, Timestamp};
use kb_graph::SourceFile;

use crate::error::Error;
use crate::git::Git;

/// Blobs per `cat-file` call, so the output held in memory stays bounded.
const BLOBS_PER_CALL: usize = 256;

/// What was in the tree but is not in [`Commit::files`]. Paths only, never content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub symlinks: Vec<String>,
    pub submodules: Vec<String>,
    /// Rust files over [`MAX_CONTENT_BYTES`].
    pub too_large: Vec<String>,
    /// Rust files that are not UTF-8 text: an item's content is a string.
    pub not_utf8: Vec<String>,
    /// Entries whose path is not UTF-8. A path cannot be a JSON string or a node id.
    pub path_not_utf8: usize,
    /// Regular files that are not Rust. No other language is built yet.
    pub other_language: usize,
}

#[derive(Debug)]
pub struct Commit {
    pub revision: CodeRevision,
    /// Committer time, used as `valid_from`.
    pub time: Timestamp,
    /// Rust files by path, in git's order.
    pub files: Vec<SourceFile>,
    pub skipped: Skipped,
}

struct Entry {
    size: usize,
    oid: String,
    path: String,
}

/// # Errors
/// The commit is missing or not a commit, a path in the tree is unsafe or listed twice, the Rust
/// files add up to more than `max_total_bytes`, or git gives output this reader does not understand.
pub fn read(git: &Git, revision: CodeRevision, max_total_bytes: usize) -> Result<Commit, Error> {
    let sha = revision.as_str();
    let at = format!("commit {sha}");
    // `sha` is 40 or 64 lowercase hex, so it cannot be read as an option.
    let peeled = format!("{sha}^{{commit}}");
    let found = git
        .run(&["rev-parse", "--verify", "--quiet", &peeled])
        .map_err(|_| Error::new(&at, "not found in the repository (or not a commit)"))?;
    if String::from_utf8_lossy(&found).trim_end() != sha {
        return Err(Error::new(&at, "not found in the repository"));
    }
    let time = commit_time(git, sha, &at)?;
    let listing = git.run(&["ls-tree", "-r", "-z", "-l", "--full-tree", sha])?;
    let mut skipped = Skipped::default();
    let wanted = classify(&listing, &at, &mut skipped)?;
    let total: usize = wanted.iter().map(|entry| entry.size).sum();
    if total > max_total_bytes {
        return Err(Error::new(
            &at,
            format!("the Rust files total {total} bytes, over the limit of {max_total_bytes}"),
        ));
    }
    let (files, not_utf8) = load(git, &wanted, &at)?;
    skipped.not_utf8 = not_utf8;
    Ok(Commit {
        revision,
        time,
        files,
        skipped,
    })
}

/// The committer time, read from the raw commit object. Only plumbing touches the commit:
/// `show` or `log` would honour the repository's `log.showSignature` and `gpg.program`.
fn commit_time(git: &Git, sha: &str, at: &str) -> Result<Timestamp, Error> {
    let out = git.run(&["cat-file", "commit", sha])?;
    let odd = || Error::new(at, "cannot read the commit time");
    // Header lines end at the first empty line; the committer line comes before any signature.
    let line = out
        .split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix(b"committer "))
        .ok_or_else(odd)?;
    let line = std::str::from_utf8(line).map_err(|_| odd())?;
    let seconds = line
        .rsplit_once('>')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .and_then(|text| text.parse::<i64>().ok())
        .ok_or_else(odd)?;
    Ok(Timestamp::from_unix(seconds))
}

/// A path that could leave the tree or name the repository's own directory: an empty, `.` or
/// `..` segment, or `.git` in any letter case.
fn is_unsafe_path(path: &str) -> bool {
    path.split('/')
        .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
}

/// Sorts every `ls-tree` entry into skipped or wanted. The line is
/// `<mode> SP <type> SP <oid> SP <size, padded> TAB <path>`; the size is `-` for a submodule.
fn classify(listing: &[u8], at: &str, skipped: &mut Skipped) -> Result<Vec<Entry>, Error> {
    let mut wanted = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw in listing
        .split(|byte| *byte == 0)
        .filter(|raw| !raw.is_empty())
    {
        let odd = || Error::new(at, "cannot read the tree listing");
        let tab = raw.iter().position(|b| *b == b'\t').ok_or_else(odd)?;
        let (meta, path) = raw.split_at(tab);
        let meta = std::str::from_utf8(meta).map_err(|_| odd())?;
        let mut fields = meta.split_whitespace();
        let (mode, kind, oid, size) = (
            fields.next().ok_or_else(odd)?,
            fields.next().ok_or_else(odd)?,
            fields.next().ok_or_else(odd)?,
            fields.next().ok_or_else(odd)?,
        );
        let Ok(path) = std::str::from_utf8(path.get(1..).unwrap_or_default()) else {
            skipped.path_not_utf8 += 1;
            continue;
        };
        if is_unsafe_path(path) {
            return Err(Error::new(at, format!("{path}: unsafe path in the tree")));
        }
        if !seen.insert(path) {
            return Err(Error::new(at, format!("{path}: the path is listed twice")));
        }
        match (kind, mode) {
            ("commit", _) => skipped.submodules.push(path.to_owned()),
            ("blob", "120000") => skipped.symlinks.push(path.to_owned()),
            ("blob", _) if mode.starts_with("100") => {
                keep_rust(path, oid, size, skipped, &mut wanted).map_err(|()| odd())?;
            }
            _ => {
                return Err(Error::new(
                    at,
                    "the tree holds an entry this reader does not know",
                ));
            }
        }
    }
    Ok(wanted)
}

fn keep_rust(
    path: &str,
    oid: &str,
    size: &str,
    skipped: &mut Skipped,
    wanted: &mut Vec<Entry>,
) -> Result<(), ()> {
    if !path.ends_with(".rs") {
        skipped.other_language += 1;
    } else if size.parse::<usize>().map_err(|_| ())? > MAX_CONTENT_BYTES {
        skipped.too_large.push(path.to_owned());
    } else {
        wanted.push(Entry {
            size: size.parse::<usize>().map_err(|_| ())?,
            oid: oid.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(())
}

/// Reads the blobs. The second value lists the paths whose bytes are not UTF-8.
fn load(git: &Git, wanted: &[Entry], at: &str) -> Result<(Vec<SourceFile>, Vec<String>), Error> {
    let (mut files, mut not_utf8) = (Vec::new(), Vec::new());
    for chunk in wanted.chunks(BLOBS_PER_CALL) {
        let oids: String = chunk
            .iter()
            .map(|entry| format!("{}\n", entry.oid))
            .collect();
        let out = git.run_with_input(&["cat-file", "--batch"], oids.as_bytes())?;
        let mut rest = out.as_slice();
        for entry in chunk {
            let (content, after) = next_blob(rest, &entry.oid).ok_or_else(|| {
                Error::new(at, format!("{}: cannot read the stored file", entry.path))
            })?;
            rest = after;
            if std::str::from_utf8(content).is_ok() {
                files.push(SourceFile {
                    path: entry.path.clone(),
                    bytes: content.to_vec(),
                });
            } else {
                not_utf8.push(entry.path.clone());
            }
        }
    }
    Ok((files, not_utf8))
}

/// The next `cat-file --batch` record (`<oid> blob <size>\n<content>\n`) and what follows it.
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
    Some((content, batch.get(end.checked_add(1)?..)?))
}
