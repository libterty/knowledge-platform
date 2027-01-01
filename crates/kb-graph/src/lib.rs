//! Turns an in-memory source tree at a pinned revision into relation claims (#7, first slice).
//!
//! A pure library: no git, no network, no database, no process. The caller reads the files; the
//! result is [`kb_contract::RelationClaim`]s per file, sorted, so the same tree always gives
//! byte-identical JSON. Rust is the only language so far.
//!
//! Node ids in claims: `file` and `module` nodes are a path; a `symbol` is `<path>::<qualified
//! name>`; `external` is a path outside the tree (`reqwest::get`); `name` is a bare name whose
//! definition is unknown (`charge`, for `x.charge()`). Only `resolved` and `unknown` claims are
//! made; nothing is guessed.
//!
//! Only parsing is cached ([`ParseCache`], keyed by content). Linking reruns over the whole tree on
//! every build, so a build with a warm cache equals one with an empty cache.

mod cache;
mod layout;
mod link;
mod parse;
mod rust;

pub use cache::{CacheKey, ParseCache};
pub use link::{CONFIDENCE_RESOLVED, CONFIDENCE_UNKNOWN};
pub use parse::{Limits, MAX_AST_DEPTH, PARSE_TIMEOUT, ParseFailure};

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, MAX_RELATIONS_PER_ITEM, RelationClaim};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The grammar crate and version the facts come from. A test keeps it equal to `Cargo.toml`.
pub const GRAMMAR_VERSION: &str = "tree-sitter-rust 0.24.2";
/// Bump when the facts or the linking rules change, so no older cache entry is reused.
pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Tree {
    pub revision: CodeRevision,
    pub files: Vec<SourceFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub grammar_version: String,
    pub config_version: u32,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            grammar_version: GRAMMAR_VERSION.to_owned(),
            config_version: CONFIG_VERSION,
            limits: Limits::default(),
        }
    }
}

/// A file that gave nothing. Path and reason only, never content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub path: String,
    pub reason: ParseFailure,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Files parsed in this build.
    pub parsed: usize,
    /// Files whose facts came from the cache.
    pub reused: usize,
    pub parse_errors: Vec<FileError>,
    /// Rust files over [`MAX_CONTENT_BYTES`]; not parsed.
    pub skipped_too_large: Vec<String>,
    /// Files with more than [`MAX_RELATIONS_PER_ITEM`] claims. A gap: they have no claims at all.
    pub overflow: Vec<String>,
    /// Files that are not Rust.
    pub ignored: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    /// By path. A file that failed, was skipped or overflowed has no entry; a file without
    /// relations has an empty one.
    pub claims: BTreeMap<String, Vec<RelationClaim>>,
    pub report: Report,
}

fn facts_of(
    file: &SourceFile,
    config: &Config,
    cache: &mut ParseCache,
    report: &mut Report,
) -> Result<Arc<rust::FileFacts>, ParseFailure> {
    let key = CacheKey::new(
        &file.bytes,
        &config.grammar_version,
        config.config_version,
        config.limits.max_depth,
    );
    if let Some(facts) = cache.get(&key) {
        report.reused += 1;
        return Ok(facts);
    }
    let facts = parse::guarded(|| {
        let text = std::str::from_utf8(&file.bytes).map_err(|_| ParseFailure::NotUtf8)?;
        rust::extract(text, &config.limits)
    })
    .map(Arc::new)?;
    report.parsed += 1;
    cache.insert(key, Arc::clone(&facts));
    Ok(facts)
}

/// Builds the claims of `tree`. `cache` only saves parsing; it never changes the result.
#[must_use]
pub fn build(tree: &Tree, config: &Config, cache: &mut ParseCache) -> Build {
    let mut report = Report::default();
    let mut facts = link::Facts::new();
    let mut seen = BTreeSet::new();
    for file in &tree.files {
        if !file.path.ends_with(".rs") {
            report.ignored += 1;
            continue;
        }
        let fail = |report: &mut Report, reason| {
            report.parse_errors.push(FileError {
                path: file.path.clone(),
                reason,
            });
        };
        if !seen.insert(file.path.as_str()) {
            fail(&mut report, ParseFailure::DuplicatePath);
        } else if file.bytes.len() > MAX_CONTENT_BYTES {
            report.skipped_too_large.push(file.path.clone());
        } else {
            match facts_of(file, config, cache, &mut report) {
                Ok(found) => {
                    facts.insert(file.path.clone(), found);
                }
                Err(reason) => fail(&mut report, reason),
            }
        }
    }
    report.parse_errors.sort_by(|a, b| a.path.cmp(&b.path));
    report.skipped_too_large.sort();
    let mut claims = link::link(&facts, &tree.revision);
    claims.retain(|path, found| {
        let fits = found.len() <= MAX_RELATIONS_PER_ITEM;
        if !fits {
            report.overflow.push(path.clone());
        }
        fits
    });
    Build { claims, report }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grammar_version_matches_cargo_toml() {
        let manifest = include_str!("../Cargo.toml");
        let line = manifest
            .lines()
            .find(|l| l.starts_with("tree-sitter-rust"))
            .unwrap_or_default();
        let version = GRAMMAR_VERSION.rsplit(' ').next().unwrap_or_default();
        assert!(line.contains(&format!("\"{version}\"")), "{line}");
    }
}
