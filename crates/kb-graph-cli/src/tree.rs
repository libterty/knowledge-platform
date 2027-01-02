//! Reads the tree of one commit into memory: `git ls-tree -r -z`, `git cat-file --batch-check` for
//! the sizes of Rust and JSON files, then `git cat-file --batch` for their bytes.
//!
//! Only regular blobs of Rust and JSON files (`.rs`, `.json`) that fit an item are read. A JSON
//! file is read because it may be a contract (`kb-graph` decides); the same caps and the same
//! reader apply to both. Symlinks and submodules are never
//! followed, only listed. Repository code is data here: nothing is built, run or checked out.
//!
//! A tree can list a huge number of entries from few objects (subtrees shared at each level), so
//! the listing is read as a stream with an entry cap and a byte cap, and git is killed at either.

use std::collections::BTreeMap;

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, Timestamp};
use kb_graph::{Language, SourceFile};

use crate::error::Error;
use crate::git::{Cap, Git, Output};

/// Blobs per `cat-file` call, so the output held in memory stays bounded.
const BLOBS_PER_CALL: usize = 256;
/// Objects per `cat-file --batch-check` call.
const CHECKS_PER_CALL: usize = 4096;
/// A `--batch-check` line is `<oid> blob <size>` with an oid of at most 64 characters.
const CHECK_LINE_BYTES: usize = 128;
/// Most bytes of an `ls-tree` listing, whatever the entry cap.
const MAX_LISTING_BYTES: usize = 256 * 1024 * 1024;
/// Most bytes of a commit object. A larger one is not a commit this tool reads.
const MAX_COMMIT_BYTES: usize = 1024 * 1024;
/// Committer times outside this range (year 1 to year 9999) are not valid timestamps.
const TIME_RANGE: std::ops::RangeInclusive<i64> = -62_167_219_200..=253_402_300_799;

/// What bounds a read.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    /// Most bytes of Rust and JSON source held in memory.
    pub max_total_bytes: usize,
    /// Most entries the recursive listing may have.
    pub max_entries: usize,
}

/// What was in the tree but is not in [`Commit::files`]. Paths only, never content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub symlinks: Vec<String>,
    pub submodules: Vec<String>,
    /// Rust and JSON files over [`MAX_CONTENT_BYTES`].
    pub too_large: Vec<String>,
    /// Rust and JSON files that are not UTF-8 text: an item's content is a string.
    pub not_utf8: Vec<String>,
    /// Entries whose path is not UTF-8. A path cannot be a JSON string or a node id.
    pub path_not_utf8: usize,
    /// JSON files that are not UTF-8 or not valid JSON and are not named `*.schema.json` nor show
    /// a `$id` or `$schema` key: `tsconfig.json` and the like. Not gaps, since nothing says they
    /// are contracts. The build adds the ones that are not valid JSON.
    pub invalid_plain_json: Vec<String>,
    /// JSON files over [`MAX_CONTENT_BYTES`] that are not named `*.schema.json`
    /// (`package-lock.json`). Not gaps either.
    pub large_plain_json: Vec<String>,
    /// Regular files that are neither Rust, JavaScript, TypeScript nor JSON. No other language is built yet.
    pub other_language: usize,
}

impl Skipped {
    /// The JavaScript and TypeScript paths the tree has and the build was not given: the builder
    /// must know they exist, or a specifier could fall through to another file.
    #[must_use]
    pub fn unread_scripts(&self) -> Vec<String> {
        let all = self
            .symlinks
            .iter()
            .chain(&self.submodules)
            .chain(&self.too_large)
            .chain(&self.not_utf8);
        all.filter(|p| Language::of(p).is_some_and(Language::is_script))
            .cloned()
            .collect()
    }
}

#[derive(Debug)]
pub struct Commit {
    pub revision: CodeRevision,
    /// Committer time, used as `valid_from`.
    pub time: Timestamp,
    /// Rust and JSON files by path, in git's order.
    pub files: Vec<SourceFile>,
    /// Object id of every regular file by path, whatever its language or size. Lets a caller
    /// tell which files differ between two commits without reading them.
    pub blobs: BTreeMap<String, String>,
    /// Every entry with a UTF-8 path (regular file, symlink or submodule) by path: `<mode> <oid>`.
    /// Unlike `blobs` it shows a change of mode or of type.
    pub entries: BTreeMap<String, String>,
    /// Symlinks, submodules and entries whose path is not UTF-8 (shown lossily), by path:
    /// `<mode> <oid>`. None is read.
    pub others: BTreeMap<String, String>,
    pub skipped: Skipped,
}

/// What the listing says about entries that are not read as source.
#[derive(Default)]
struct Index {
    entries: BTreeMap<String, String>,
    blobs: BTreeMap<String, String>,
    others: BTreeMap<String, String>,
}

#[derive(Debug)]
struct Entry {
    oid: String,
    path: String,
}

/// A commit's tree as listed: every regular file's object id, and nothing read.
#[derive(Debug)]
pub struct Listing {
    pub revision: CodeRevision,
    pub time: Timestamp,
    /// Object id of every regular file by path, whatever its language or size.
    pub blobs: BTreeMap<String, String>,
    /// Every entry with a UTF-8 path by path: `<mode> <oid>`.
    pub entries: BTreeMap<String, String>,
    /// Symlinks, submodules and entries whose path is not UTF-8, by path: `<mode> <oid>`.
    pub others: BTreeMap<String, String>,
    pub skipped: Skipped,
    /// Regular Rust and JSON files, not yet sized or read.
    candidates: Vec<Entry>,
}

/// Whether the repository has `revision` as a commit. Any failure counts as no.
pub fn exists(git: &Git, revision: &CodeRevision) -> bool {
    let sha = revision.as_str();
    // `sha` is 40 or 64 lowercase hex, so it cannot be read as an option.
    let peeled = format!("{sha}^{{commit}}");
    git.run(&["rev-parse", "--verify", "--quiet", &peeled])
        .is_ok_and(|found| String::from_utf8_lossy(&found).trim_end() == sha)
}

/// # Errors
/// The commit is missing or not a commit, a path in the tree is unsafe or listed twice, the tree
/// lists more than `caps.max_entries` entries, the Rust files add up to more than
/// `caps.max_total_bytes`, or git gives output this reader does not understand.
pub fn read(git: &Git, revision: CodeRevision, caps: Caps) -> Result<Commit, Error> {
    let listed = list(git, revision, caps)?;
    let at = format!("commit {}", listed.revision.as_str());
    let mut skipped = listed.skipped;
    let wanted = check_sizes(
        git,
        listed.candidates,
        caps.max_total_bytes,
        &at,
        &mut skipped,
    )?;
    let files = load(git, &wanted, &at, &mut skipped)?;
    Ok(Commit {
        revision: listed.revision,
        time: listed.time,
        files,
        blobs: listed.blobs,
        entries: listed.entries,
        others: listed.others,
        skipped,
    })
}

/// Lists the tree of `revision` without reading any blob.
///
/// # Errors
/// The commit is missing or not a commit, a path in the tree is unsafe or listed twice, the tree
/// lists more than `caps.max_entries` entries, or git gives output this reader does not
/// understand.
pub fn list(git: &Git, revision: CodeRevision, caps: Caps) -> Result<Listing, Error> {
    let sha = revision.as_str();
    let at = format!("commit {sha}");
    if !exists(git, &revision) {
        return Err(Error::new(
            &at,
            "not found in the repository (or not a commit)",
        ));
    }
    let time = commit_time(git, sha, &at)?;
    let cap = Cap {
        bytes: MAX_LISTING_BYTES,
        nuls: caps.max_entries,
    };
    let listing = match git.run_capped(&["ls-tree", "-r", "-z", "--full-tree", sha], &[], cap)? {
        Output::Complete(bytes) => bytes,
        Output::Exceeded => {
            return Err(Error::new(
                &at,
                format!(
                    "the tree lists more than {} entries (or {MAX_LISTING_BYTES} bytes)",
                    caps.max_entries
                ),
            ));
        }
    };
    let mut skipped = Skipped::default();
    let mut index = Index::default();
    let candidates = classify(&listing, &at, &mut skipped, &mut index)?;
    Ok(Listing {
        revision,
        time,
        blobs: index.blobs,
        entries: index.entries,
        others: index.others,
        skipped,
        candidates,
    })
}

/// The committer time, read from the raw commit object. Only plumbing touches the commit:
/// `show` or `log` would honour the repository's `log.showSignature` and `gpg.program`. The
/// object is read only if its size is within [`MAX_COMMIT_BYTES`].
fn commit_time(git: &Git, sha: &str, at: &str) -> Result<Timestamp, Error> {
    let odd = || Error::new(at, "cannot read the commit time");
    let size = git.run(&["cat-file", "-s", sha])?;
    let size: usize = String::from_utf8_lossy(&size)
        .trim()
        .parse()
        .map_err(|_| odd())?;
    if size > MAX_COMMIT_BYTES {
        return Err(Error::new(at, "the commit object is over 1 MiB"));
    }
    let cap = Cap::bytes(MAX_COMMIT_BYTES.saturating_add(1024));
    let Output::Complete(out) = git.run_capped(&["cat-file", "commit", sha], &[], cap)? else {
        return Err(Error::new(at, "the commit object is over 1 MiB"));
    };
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
    if !TIME_RANGE.contains(&seconds) {
        return Err(Error::new(at, "the committer time is out of range"));
    }
    Ok(Timestamp::from_unix(seconds))
}

/// A path that could leave the tree or name the repository's own directory: an empty, `.` or
/// `..` segment, or `.git` in any letter case.
fn is_unsafe_path(path: &str) -> bool {
    path.split('/')
        .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
}

/// Sorts every `ls-tree` entry into skipped or candidate (a regular Rust or JSON file). The line is
/// `<mode> SP <type> SP <oid> TAB <path>`.
fn classify(
    listing: &[u8],
    at: &str,
    skipped: &mut Skipped,
    index: &mut Index,
) -> Result<Vec<Entry>, Error> {
    let mut candidates = Vec::new();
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
        let (mode, kind, oid) = (
            fields.next().ok_or_else(odd)?,
            fields.next().ok_or_else(odd)?,
            fields.next().ok_or_else(odd)?,
        );
        let raw = path.get(1..).unwrap_or_default();
        let Ok(path) = std::str::from_utf8(raw) else {
            let shown = String::from_utf8_lossy(raw).into_owned();
            index.others.insert(shown, format!("{mode} {oid}"));
            skipped.path_not_utf8 += 1;
            continue;
        };
        if is_unsafe_path(path) {
            return Err(Error::new(at, format!("{path}: unsafe path in the tree")));
        }
        if !seen.insert(path) {
            return Err(Error::new(at, format!("{path}: the path is listed twice")));
        }
        index
            .entries
            .insert(path.to_owned(), format!("{mode} {oid}"));
        if kind == "blob" && mode.starts_with("100") {
            index.blobs.insert(path.to_owned(), oid.to_owned());
        }
        let entry = (kind, mode, oid, path);
        if let Some(candidate) = sort_entry(entry, at, skipped, index)? {
            candidates.push(candidate);
        }
    }
    Ok(candidates)
}

/// Files an entry under skipped, or returns it when it is a regular Rust or JSON file to read.
fn sort_entry(
    (kind, mode, oid, path): (&str, &str, &str, &str),
    at: &str,
    skipped: &mut Skipped,
    index: &mut Index,
) -> Result<Option<Entry>, Error> {
    let link = format!("{mode} {oid}");
    match (kind, mode) {
        ("commit", _) => {
            index.others.insert(path.to_owned(), link);
            skipped.submodules.push(path.to_owned());
        }
        ("blob", "120000") => {
            index.others.insert(path.to_owned(), link);
            skipped.symlinks.push(path.to_owned());
        }
        ("blob", _) if mode.starts_with("100") && Language::of(path).is_some() => {
            return Ok(Some(Entry {
                oid: oid.to_owned(),
                path: path.to_owned(),
            }));
        }
        ("blob", _) if mode.starts_with("100") => skipped.other_language += 1,
        _ => {
            return Err(Error::new(
                at,
                "the tree holds an entry this reader does not know",
            ));
        }
    }
    Ok(None)
}

/// Asks for the size of each candidate (`cat-file --batch-check`), moves the ones over the
/// content limit to `skipped`, and fails when the rest add up to more than `max_total_bytes`.
/// No blob is read here.
fn check_sizes(
    git: &Git,
    candidates: Vec<Entry>,
    max_total_bytes: usize,
    at: &str,
    skipped: &mut Skipped,
) -> Result<Vec<Entry>, Error> {
    let (mut wanted, mut total) = (Vec::new(), 0_usize);
    for chunk in candidates.chunks(CHECKS_PER_CALL) {
        let oids: String = chunk.iter().map(|e| format!("{}\n", e.oid)).collect();
        let cap = Cap::bytes(chunk.len().saturating_mul(CHECK_LINE_BYTES));
        let Output::Complete(out) =
            git.run_capped(&["cat-file", "--batch-check"], oids.as_bytes(), cap)?
        else {
            return Err(Error::new(at, "cannot read the object sizes"));
        };
        let text = String::from_utf8_lossy(&out);
        let mut lines = text.lines();
        for entry in chunk {
            let size = lines
                .next()
                .and_then(|line| {
                    let mut f = line.split(' ');
                    (f.next()? == entry.oid && f.next()? == "blob").then(|| f.next())?
                })
                .and_then(|size| size.parse::<usize>().ok())
                .ok_or_else(|| {
                    Error::new(at, format!("{}: cannot read the stored file", entry.path))
                })?;
            if size > MAX_CONTENT_BYTES {
                if is_plain_json_name(&entry.path) {
                    skipped.large_plain_json.push(entry.path.clone());
                } else {
                    skipped.too_large.push(entry.path.clone());
                }
                continue;
            }
            total = total.saturating_add(size);
            wanted.push(Entry {
                oid: entry.oid.clone(),
                path: entry.path.clone(),
            });
        }
        if total > max_total_bytes {
            return Err(Error::new(
                at,
                format!("the source files total over {max_total_bytes} bytes, the limit"),
            ));
        }
    }
    Ok(wanted)
}

/// JSON that its name does not call a schema: if it cannot be read, nothing says it was a
/// contract unless its text shows a `$id` or `$schema` key.
fn is_plain_json_name(path: &str) -> bool {
    path.ends_with(".json") && !kb_graph::is_schema_name(path)
}

/// Reads the blobs. The paths whose bytes are not UTF-8 go to `skipped`.
fn load(
    git: &Git,
    wanted: &[Entry],
    at: &str,
    skipped: &mut Skipped,
) -> Result<Vec<SourceFile>, Error> {
    let mut files = Vec::new();
    for chunk in wanted.chunks(BLOBS_PER_CALL) {
        let oids: String = chunk
            .iter()
            .map(|entry| format!("{}\n", entry.oid))
            .collect();
        let cap = Cap::bytes(
            chunk
                .len()
                .saturating_mul(MAX_CONTENT_BYTES + CHECK_LINE_BYTES),
        );
        let Output::Complete(out) =
            git.run_capped(&["cat-file", "--batch"], oids.as_bytes(), cap)?
        else {
            return Err(Error::new(at, "a file is larger than its recorded size"));
        };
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
            } else if is_plain_json_name(&entry.path) && !kb_graph::shows_schema_key(content) {
                skipped.invalid_plain_json.push(entry.path.clone());
            } else {
                skipped.not_utf8.push(entry.path.clone());
            }
        }
    }
    Ok(files)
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
