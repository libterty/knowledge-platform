//! Decides whether a build may reuse the parse work of an earlier one (`--previous`), and reports
//! what changed since then.
//!
//! "Incremental" here is about reuse, never about what is written. The service needs every file's
//! claims at every SHA, and a relation's target can sit in a file that did not change, so the
//! whole tree is always linked again and the batches of an incremental build are byte for byte
//! those of a cold build of the same commit. What is skipped is parsing: a file whose bytes were
//! parsed before is read from the cache.
//!
//! The previous commit is read like any other commit of the repository: plumbing only, through
//! the isolated reader. Ancestry is asked with `merge-base --is-ancestor`, which reads commit
//! objects only (no hook, driver or config program is involved; the same `git` options as every
//! other call apply, so the commit graph and replace objects are off and grafts are refused).
//!
//! Every doubt is a full build (no cache read): the previous commit is missing or unreadable, the
//! repository is shallow (a shallow boundary makes ancestry unanswerable), the previous commit is
//! not an ancestor (force push, a rebase, another branch), ancestry cannot be checked, or a
//! manifest, toolchain or build script changed. The last one cannot change what the parser
//! extracts from a file, but a change to how the crate is built is not something a reused parse
//! should be trusted across without a look, so the rule is conservative.

use std::collections::{BTreeMap, BTreeSet};

use kb_contract::CodeRevision;

use kb_graph::Language;

use crate::error::Error;
use crate::git::Git;
use crate::tree::{self, Caps, Listing};

/// Whether parse work was reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Parse results of earlier builds may be read from the cache.
    Incremental,
    /// Every file is parsed again (the cache is still written).
    Full,
}

impl Mode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incremental => "incremental",
            Self::Full => "full",
        }
    }
}

/// Why the mode is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    PreviousIsAncestor,
    NoPrevious,
    NoCache,
    PreviousMissing,
    PreviousUnreadable,
    ShallowRepository,
    PreviousNotAncestor,
    AncestryUnverified,
    ConfigChanged,
}

impl Reason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreviousIsAncestor => "previous_is_ancestor",
            Self::NoPrevious => "no_previous",
            Self::NoCache => "no_cache",
            Self::PreviousMissing => "previous_missing",
            Self::PreviousUnreadable => "previous_unreadable",
            Self::ShallowRepository => "shallow_repository",
            Self::PreviousNotAncestor => "previous_not_ancestor",
            Self::AncestryUnverified => "ancestry_unverified",
            Self::ConfigChanged => "config_changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rename {
    pub from: String,
    pub to: String,
}

/// What differs between the previous commit and this one, by path. Rust and JSON files are
/// listed; any other file is only counted, except the files that force a full build, which are named.
///
/// A rename is a deleted path and an added path with the same object id; a file renamed and
/// edited is a deletion and an addition. There is no tombstone in the ingest contract (evidence
/// is keyed by path and revision, so a file that is gone has no item at the new revision), so
/// this is a report for the operator, not something the batches carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    pub renamed: Vec<Rename>,
    pub config_changed: Vec<String>,
    pub other_files_changed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub mode: Mode,
    pub reason: Reason,
    pub previous: Option<CodeRevision>,
    /// `previous` was checked: it exists, is readable, the repository is not shallow and
    /// `merge-base --is-ancestor` said yes. Independent of the cache and of a config change, which
    /// only decide whether parse work is reused. The manifest records `previous` only then.
    pub ancestry_verified: bool,
    /// Known when the previous commit could be read.
    pub changes: Option<Changes>,
}

impl Update {
    fn full(reason: Reason, previous: Option<CodeRevision>, changes: Option<Changes>) -> Self {
        Self {
            mode: Mode::Full,
            reason,
            previous,
            ancestry_verified: false,
            changes,
        }
    }
}

/// Files that say how the crate is built. A change to one means a full build.
fn is_config(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml" | "build.rs"
    ) || path == ".cargo/config"
        || path == ".cargo/config.toml"
        || path.ends_with("/.cargo/config")
        || path.ends_with("/.cargo/config.toml")
}

/// The tree of the commit being built, as `tree::Commit` lists it.
#[derive(Debug, Clone, Copy)]
pub struct Current<'a> {
    /// Regular files by path: object id.
    pub blobs: &'a BTreeMap<String, String>,
    /// Every entry by path: `<mode> <oid>`.
    pub entries: &'a BTreeMap<String, String>,
}

/// # Errors
/// `previous` is not a full commit SHA.
pub fn plan(
    git: &Git,
    previous: Option<&str>,
    commit: &CodeRevision,
    current: Current<'_>,
    caps: Caps,
    has_cache: bool,
) -> Result<Update, Error> {
    let Some(text) = previous else {
        return Ok(Update::full(Reason::NoPrevious, None, None));
    };
    let previous = CodeRevision::parse(text).map_err(|_| {
        Error::new(
            "previous",
            "give the full commit SHA (40 or 64 lowercase hex)",
        )
    })?;
    let checked = check_ancestry(git, &previous, commit, current, caps);
    let update = |mode, reason, ancestry_verified| Update {
        mode,
        reason,
        previous: Some(previous.clone()),
        ancestry_verified,
        changes: checked.changes.clone(),
    };
    if let Some(reason) = checked.failure {
        // Nothing to reuse without a cache, whatever the history says.
        let reason = if has_cache { reason } else { Reason::NoCache };
        return Ok(update(Mode::Full, reason, false));
    }
    if !has_cache {
        // Nothing to reuse: do not call the build incremental.
        return Ok(update(Mode::Full, Reason::NoCache, true));
    }
    let config_changed = checked
        .changes
        .as_ref()
        .is_some_and(|changes| !changes.config_changed.is_empty());
    if config_changed {
        return Ok(update(Mode::Full, Reason::ConfigChanged, true));
    }
    Ok(update(Mode::Incremental, Reason::PreviousIsAncestor, true))
}

/// What the checks on `--previous` found. `failure` is `None` only when the previous commit is
/// readable, the history is complete and it is an ancestor of the commit.
struct Checked {
    failure: Option<Reason>,
    changes: Option<Changes>,
}

fn check_ancestry(
    git: &Git,
    previous: &CodeRevision,
    commit: &CodeRevision,
    current: Current<'_>,
    caps: Caps,
) -> Checked {
    let failed = |reason, changes| Checked {
        failure: Some(reason),
        changes,
    };
    if !tree::exists(git, previous) {
        return failed(Reason::PreviousMissing, None);
    }
    let Ok(listing) = tree::list(git, previous.clone(), caps) else {
        return failed(Reason::PreviousUnreadable, None);
    };
    let changes = Some(changes_between(&listing, current));
    // Shallow first: in a shallow repository "not an ancestor" may only mean "cut off".
    if is_shallow(git) {
        return failed(Reason::ShallowRepository, changes);
    }
    let ancestry = git.succeeds(&[
        "merge-base",
        "--is-ancestor",
        previous.as_str(),
        commit.as_str(),
    ]);
    match ancestry {
        Ok(true) => Checked {
            failure: None,
            changes,
        },
        Ok(false) => failed(Reason::PreviousNotAncestor, changes),
        Err(_) => failed(Reason::AncestryUnverified, changes),
    }
}

/// Only an exact `false` is a complete history: an old git that does not know the option prints
/// the option back, and that must not count as complete.
fn is_shallow(git: &Git) -> bool {
    git.run(&["rev-parse", "--is-shallow-repository"])
        .map_or(true, |out| String::from_utf8_lossy(&out).trim() != "false")
}

fn changes_between(previous: &Listing, current: Current<'_>) -> Changes {
    let mut changes = Changes::default();
    let mut deleted: Vec<(&str, &str)> = Vec::new();
    let mut added: Vec<(&str, &str)> = Vec::new();
    let mut config = BTreeSet::new();
    // A config path counts whatever it became: a symlink, a submodule or a change of mode only.
    let entries = previous.entries.keys().chain(current.entries.keys());
    for path in entries.filter(|path| is_config(path)) {
        if previous.entries.get(path) != current.entries.get(path) {
            config.insert(path.clone());
        }
    }
    let paths: BTreeSet<&str> = previous
        .blobs
        .keys()
        .chain(current.blobs.keys())
        .map(String::as_str)
        .collect();
    for path in paths {
        let (before, after) = (previous.blobs.get(path), current.blobs.get(path));
        if before == after {
            continue;
        }
        if Language::of(path).is_none() {
            if !is_config(path) {
                changes.other_files_changed += 1;
            }
            continue;
        }
        match (before, after) {
            (Some(was), None) => deleted.push((path, was)),
            (None, Some(now)) => added.push((path, now)),
            (Some(_), Some(_)) => changes.modified.push(path.to_owned()),
            (None, None) => {}
        }
    }
    pair_renames(&mut changes, deleted, added);
    changes.config_changed = config.into_iter().collect();
    changes
}

/// Pairs deleted and added paths with the same object id, in path order, one to one.
fn pair_renames(changes: &mut Changes, deleted: Vec<(&str, &str)>, added: Vec<(&str, &str)>) {
    let mut free: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, oid) in added {
        free.entry(oid).or_default().push(path);
    }
    for paths in free.values_mut() {
        paths.reverse();
    }
    let mut taken = BTreeSet::new();
    for (from, oid) in deleted {
        match free.get_mut(oid).and_then(Vec::pop) {
            Some(to) => {
                taken.insert(to);
                changes.renamed.push(Rename {
                    from: from.to_owned(),
                    to: to.to_owned(),
                });
            }
            None => changes.deleted.push(from.to_owned()),
        }
    }
    for paths in free.into_values() {
        changes.added.extend(
            paths
                .into_iter()
                .filter(|p| !taken.contains(p))
                .map(str::to_owned),
        );
    }
    changes.added.sort();
    changes.renamed.sort_by(|a, b| a.to.cmp(&b.to));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_files_are_named_by_their_base_name_or_the_cargo_directory() {
        for yes in [
            "Cargo.toml",
            "a/b/Cargo.toml",
            "Cargo.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
            "x/build.rs",
            ".cargo/config",
            ".cargo/config.toml",
            "x/.cargo/config.toml",
        ] {
            assert!(is_config(yes), "{yes}");
        }
        for no in [
            "src/lib.rs",
            "Cargo.toml.bak",
            "cargo.toml",
            "src/build.rs.txt",
            "a.cargo/config",
        ] {
            assert!(!is_config(no), "{no}");
        }
    }
}
