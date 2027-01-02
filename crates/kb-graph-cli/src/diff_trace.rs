//! `kb-graph trace`: traces the difference between two commits of one local repository to the
//! code that depends on it (#7, criterion 2). Client side: it reads both commits with the same
//! isolated reader as a build (plumbing only, see `git.rs`), builds both trees in memory, finds
//! the changed lines with the pure line diff of `kb-graph` and prints the trace as JSON.
//!
//! The changed lines are not taken from `git diff` or `git diff-tree`: a diff is computed by
//! git's diff machinery, which honours the repository's `diff.external`, textconv and attribute
//! drivers (programs the repository names), and the output would also need parsing. Here git only
//! lists the trees and hands over blobs, like a build, so no new kind of git call is added and
//! none of the isolation in `git.rs` is relaxed. A renamed file is a removed path and an added
//! path, which is what the trace wants: symbol ids contain the path.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use kb_contract::CodeRevision;
use kb_graph::{
    Config, Gap, Language, ParseCache, Side, Trace, TraceConfig, TraceInput, Tree, build,
    changes_between, trace,
};

use crate::error::Error;
use crate::git::Git;
use crate::tree::{self, Caps, Commit};

#[derive(Debug, Clone)]
pub struct TraceOptions {
    pub repo: PathBuf,
    /// Full commit SHA of the older side (40 or 64 lowercase hex).
    pub base: String,
    /// Full commit SHA of the newer side.
    pub head: String,
    pub config: TraceConfig,
    /// Most bytes of Rust source held in memory per commit; two commits are held at once.
    pub max_total_bytes: usize,
    pub max_tree_entries: usize,
    pub git_timeout: Duration,
}

fn revision(name: &str, text: &str) -> Result<CodeRevision, Error> {
    CodeRevision::parse(text)
        .map_err(|_| Error::new(name, "give the full commit SHA (40 or 64 lowercase hex)"))
}

/// What the trace cannot see: changed files that are none of Rust, JavaScript, TypeScript and JSON, and changed source or
/// JSON files that were not read (over the content limit, or not UTF-8). A file is changed when its object id differs
/// or it exists on one side only.
fn gaps(base: &Commit, head: &Commit) -> Vec<Gap> {
    let skipped = |commit: &Commit| -> BTreeSet<String> {
        let list = &commit.skipped;
        list.too_large
            .iter()
            .chain(&list.not_utf8)
            .cloned()
            .collect()
    };
    let (base_skipped, head_skipped) = (skipped(base), skipped(head));
    let paths: BTreeSet<&String> = base.blobs.keys().chain(head.blobs.keys()).collect();
    let mut found = Vec::new();
    for path in paths {
        if base.blobs.get(path) == head.blobs.get(path) {
            continue;
        }
        if Language::of(path).is_none() {
            found.push(Gap {
                path: path.clone(),
                side: None,
                reason: "changed, but only Rust, JavaScript and TypeScript files and JSON contracts are traced".to_owned(),
            });
            continue;
        }
        for (side, set) in [(Side::Base, &base_skipped), (Side::Head, &head_skipped)] {
            if set.contains(path) {
                found.push(Gap {
                    path: path.clone(),
                    side: Some(side),
                    reason: "not read: over the content limit or not UTF-8".to_owned(),
                });
            }
        }
    }
    other_gaps(base, head, &mut found);
    found
}

/// Symlinks, submodules and paths that are not UTF-8 are never read: one that differs between
/// the commits is a gap, whatever it points at.
fn other_gaps(base: &Commit, head: &Commit, found: &mut Vec<Gap>) {
    let paths: BTreeSet<&String> = base.others.keys().chain(head.others.keys()).collect();
    for path in paths {
        if base.others.get(path) != head.others.get(path) {
            found.push(Gap {
                path: path.clone(),
                side: None,
                reason:
                    "changed, but a symlink, a submodule or a path that is not UTF-8 is not read"
                        .to_owned(),
            });
        }
    }
}

/// Source and JSON files that one commit has but did not read. Their other side looks added or removed
/// without being so, so they are left out of the diff.
fn unread(base: &Commit, head: &Commit) -> BTreeSet<String> {
    [base, head]
        .into_iter()
        .flat_map(|c| {
            let skipped = &c.skipped;
            (skipped.too_large.iter().chain(&skipped.not_utf8))
                .chain(&skipped.invalid_plain_json)
                .chain(&skipped.large_plain_json)
        })
        .cloned()
        .collect()
}

/// Reads both commits, builds them, and traces the change from `base` to `head`.
///
/// # Errors
/// A commit is missing or is not a full SHA, the repository is refused (see `git.rs`), a tree is
/// unsafe or over a cap, or git fails or times out.
pub fn run_trace(options: &TraceOptions) -> Result<Trace, Error> {
    let base_rev = revision("--base", &options.base)?;
    let head_rev = revision("--head", &options.head)?;
    let git = Git::open(&options.repo, options.git_timeout)?;
    let caps = Caps {
        max_total_bytes: options.max_total_bytes,
        max_entries: options.max_tree_entries,
    };
    let base = tree::read(&git, base_rev.clone(), caps)?;
    let head = tree::read(&git, head_rev.clone(), caps)?;
    let gaps = gaps(&base, &head);
    let unread = unread(&base, &head);
    let (base_tree, head_tree) = (
        Tree {
            revision: base_rev,
            unread: base.skipped.unread_scripts(),
            files: base.files,
        },
        Tree {
            revision: head_rev,
            unread: head.skipped.unread_scripts(),
            files: head.files,
        },
    );
    let mut changes = changes_between(&base_tree, &head_tree);
    changes.retain(|path, _| !unread.contains(path));
    // One cache for both: a file the two commits share is parsed once.
    let mut cache = ParseCache::default();
    let config = Config::default();
    let (base_build, head_build) = (
        build(&base_tree, &config, &mut cache),
        build(&head_tree, &config, &mut cache),
    );
    let input = TraceInput {
        base: &base_build,
        head: &head_build,
        changes: &changes,
        gaps,
    };
    Ok(trace(&input, &options.config))
}
