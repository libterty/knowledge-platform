//! Turns an in-memory source tree at a pinned revision into relation claims (#7, first slice).
//!
//! A pure library: no git, no network, no database, no process. The caller reads the files; the
//! result is [`kb_contract::RelationClaim`]s per file, sorted, so the same tree always gives
//! byte-identical JSON. Rust, JavaScript and TypeScript (`script.rs`, with the same node and edge
//! kinds; `link/script.rs` says what resolves) are read as code; JSON Schema files as contracts.
//!
//! Node ids in claims: `file` and `module` nodes are a path; a `symbol` is `<path>::<qualified
//! name>`; `external` is a path that starts outside this crate (`reqwest::get`, `::log::info`);
//! `name` is a name whose definition is unknown, including a path anchored in this crate that
//! matches nothing (`charge` for `x.charge()`, `billing::charge` when `billing` exists but has
//! no such function). A JSON Schema file (a contract, `contract.rs`) is the `file` node of its path, and its edges are told apart by their `method`.
//! `calls`, `imports` and `defines` are `resolved` or `unknown`; `publishes` and `subscribes`
//! (`event.rs`) are `inferred` or `unknown`, never resolved; `references` (to a contract, from a
//! Rust symbol or file that has its path, file name or `$id` as a string literal, or from a
//! contract whose `$ref` reaches it) is always `inferred`. The invariant: anything not
//! provably resolved is unknown. `defines` claims are always resolved and `imports` claims may
//! resolve to a module, type or function. A `calls` claim is resolved only for a free function or
//! an inherent method, when exactly one definition matches and no local binding, generic, macro
//! argument, glob import, block-scoped `use`, trait or undeclared file is in the way.
//! `self.m()` is always unknown, and `Self::m()` needs an inherent method of a module-level type.
//! Nothing defined inside a function body is a target or an anchor, and every call and `use` in
//! a module written inside a function is unknown. A definition under `#[cfg]` or `#[cfg_attr]`
//! is never a call target. A macro invocation outside functions makes same-module calls in its
//! scope unknown, because the macro may define items; a macro used as a statement inside a
//! function makes every call path in it unknown. A `use` under `#[cfg]` makes its name ambiguous.
//!
//! Only parsing is cached ([`ParseCache`], keyed by content, language, grammar version, builder
//! version and depth limit). Linking reruns over the whole tree on every build, so a build with a
//! warm cache equals one with an empty cache. Only successful parses are cached. The parse
//! timeout is not part of the key: it depends on the machine, so a file that times out is never
//! stored, and a stored parse is the same whatever timeout it was made under.
//!
//! # Isolation
//! A parse runs under a time limit, a depth limit and `catch_unwind`. `catch_unwind` does not
//! catch an abort or a segfault inside the C parser, or a stack overflow. Hostile input must
//! therefore be parsed in a process the caller can lose: the builder is a separate CLI process
//! (owner decision on #7), never a thread of a service that holds credentials.

mod bindings;
mod cache;
mod claim;
mod contract;
mod diff;
mod event;
mod facts;
mod layout;
mod link;
mod parse;
mod rust;
mod script;
mod shape;
mod trace;
mod use_tree;

pub use cache::{CacheKey, Language, ParseCache};
pub use claim::{CONFIDENCE_INFERRED, CONFIDENCE_RESOLVED, CONFIDENCE_UNKNOWN};
pub use contract::{is_schema_name, shows_schema_key};
pub use diff::{FileChange, LineRange, changed_lines, changes_between};
pub use parse::{Limits, MAX_AST_DEPTH, PARSE_TIMEOUT, ParseFailure};
pub use shape::{Extent, ImplSpan, Shape};
pub use trace::{
    Change, ChangedContract, ChangedFile, ChangedSymbol, Gap, Hop, MAX_DEPTH, Node, Possible, Side,
    TRACE_FORMAT, Trace, TraceConfig, TraceInput, Unattributed, trace,
};

use kb_contract::{CodeRevision, MAX_CONTENT_BYTES, MAX_RELATIONS_PER_ITEM, RelationClaim};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Bump when the facts or the linking rules change, so no older cache entry is reused.
pub const CONFIG_VERSION: u32 = 19;

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Tree {
    pub revision: CodeRevision,
    /// Paths of files the tree has but the caller did not give (too large, not UTF-8 text, a
    /// symlink). Only their names count: a script specifier that one of them could be is unknown,
    /// never another file.
    pub unread: Vec<String>,
    pub files: Vec<SourceFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub config_version: u32,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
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
    /// Source files over [`MAX_CONTENT_BYTES`]; not parsed.
    pub skipped_too_large: Vec<String>,
    /// Files with more than [`MAX_RELATIONS_PER_ITEM`] claims. A gap: they have no claims at all.
    pub overflow: Vec<String>,
    /// Files that are none of Rust, JavaScript, TypeScript and JSON.
    pub ignored: usize,
    /// JSON files that are valid and not contracts, sorted. Read and left alone: not a gap.
    pub not_contracts: Vec<String>,
    /// JSON files that are not valid JSON or not UTF-8 and are not named `*.schema.json` nor show
    /// a `$id` or `$schema` key (`contract::shows_schema_key`): `tsconfig.json`, `.vscode/*.json`.
    /// They could not be read, but nothing says they are contracts, so they are not gaps.
    pub invalid_plain_json: Vec<String>,
    /// JSON files over [`MAX_CONTENT_BYTES`] that are not named `*.schema.json`
    /// (`package-lock.json`). Not a gap either; an over-sized schema file is in
    /// `skipped_too_large`.
    pub large_plain_json: Vec<String>,
}

impl Report {
    fn sort(&mut self) {
        self.not_contracts.sort();
        self.invalid_plain_json.sort();
        self.large_plain_json.sort();
        self.parse_errors.sort_by(|a, b| a.path.cmp(&b.path));
        self.skipped_too_large.sort();
    }

    /// Whether `path` is JSON that is no contract as far as we can tell (valid and not a
    /// contract, unreadable but not marked, or too large but not named like a schema): it has no
    /// claims and that is not a gap.
    #[must_use]
    pub fn is_plain_json(&self, path: &str) -> bool {
        [
            &self.not_contracts,
            &self.invalid_plain_json,
            &self.large_plain_json,
        ]
        .iter()
        .any(|list| list.binary_search_by(|p| p.as_str().cmp(path)).is_ok())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    /// The revision every claim of this build carries.
    pub revision: CodeRevision,
    /// By path. A file that failed, was skipped or overflowed has no entry; a file without
    /// relations has an empty one.
    pub claims: BTreeMap<String, Vec<RelationClaim>>,
    /// Where definitions, `impl` blocks and test code sit, by path, for the paths that have
    /// claims.
    pub shapes: BTreeMap<String, Shape>,
    /// Paths of the contract files in the tree (they also have an entry in `claims`).
    pub contracts: BTreeSet<String>,
    pub report: Report,
}

fn facts_of(
    file: &SourceFile,
    language: Language,
    config: &Config,
    cache: &mut ParseCache,
    report: &mut Report,
) -> Result<Arc<facts::FileFacts>, ParseFailure> {
    let key = CacheKey::with_language(
        language,
        &file.bytes,
        language.grammar_version(),
        config.config_version,
        config.limits.max_depth,
    );
    if let Some(facts) = cache.get(&key) {
        report.reused += 1;
        return Ok(facts);
    }
    let facts = parse::guarded(|| {
        let text = std::str::from_utf8(&file.bytes).map_err(|_| ParseFailure::NotUtf8)?;
        match language {
            Language::Rust => rust::extract(text, &config.limits),
            Language::JavaScript | Language::TypeScript | Language::Tsx => {
                script::extract(text, language, &config.limits)
            }
            Language::Json => contract::extract(text).map(|found| facts::FileFacts {
                contract: Some(found),
                ..facts::FileFacts::default()
            }),
        }
    })
    .map(Arc::new)?;
    report.parsed += 1;
    cache.insert(key, Arc::clone(&facts));
    Ok(facts)
}

/// The shapes of the files that have claims.
fn shapes_of(
    facts: [&link::Facts; 2],
    claims: &BTreeMap<String, Vec<RelationClaim>>,
) -> BTreeMap<String, Shape> {
    facts
        .into_iter()
        .flatten()
        .filter(|(path, _)| claims.contains_key(*path))
        .map(|(path, found)| (path.clone(), shape::shape_of(path, found)))
        .collect()
}

/// Every JavaScript and TypeScript path of the tree, whether or not it gave facts.
fn script_paths(tree: &Tree) -> BTreeSet<String> {
    tree.files
        .iter()
        .filter(|f| Language::of(&f.path).is_some_and(Language::is_script))
        .map(|f| f.path.clone())
        .chain(tree.unread.iter().cloned())
        .collect()
}

/// How many times each path we read is in the tree.
fn copies_of(tree: &Tree) -> BTreeMap<&str, usize> {
    let mut copies = BTreeMap::new();
    for file in tree
        .files
        .iter()
        .filter(|f| Language::of(&f.path).is_some())
    {
        *copies.entry(file.path.as_str()).or_default() += 1;
    }
    copies
}

/// A file that gave nothing, and why. JSON that cannot be read and is not named or written like a
/// schema is not a gap (see [`Report::invalid_plain_json`]).
fn refuse(report: &mut Report, file: &SourceFile, reason: ParseFailure) {
    let unreadable = matches!(reason, ParseFailure::InvalidJson | ParseFailure::NotUtf8);
    if unreadable && plain_json_name(&file.path) && !contract::shows_schema_key(&file.bytes) {
        report.invalid_plain_json.push(file.path.clone());
    } else {
        report.parse_errors.push(FileError {
            path: file.path.clone(),
            reason,
        });
    }
}

/// A JSON file that its name does not call a schema: if it cannot be read, nothing says it was a
/// contract unless its text shows a `$id` or `$schema` key.
fn plain_json_name(path: &str) -> bool {
    contract::is_json(path) && !contract::is_schema_name(path)
}

/// A file over [`MAX_CONTENT_BYTES`]: a gap, unless it is JSON that is not named like a schema.
fn skip_large(report: &mut Report, path: &str) {
    let list = if plain_json_name(path) {
        &mut report.large_plain_json
    } else {
        &mut report.skipped_too_large
    };
    list.push(path.to_owned());
}

/// A JSON file is a contract when it is named like a schema or its top level is marked as one;
/// any other valid JSON is read and left alone.
fn sort_json(
    path: &str,
    found: Arc<facts::FileFacts>,
    contracts: &mut link::Facts,
    report: &mut Report,
) {
    let marked = found.contract.as_ref().is_some_and(|c| c.marked);
    if marked || contract::is_schema_name(path) {
        contracts.insert(path.to_owned(), found);
    } else {
        report.not_contracts.push(path.to_owned());
    }
}

/// A file with more than [`MAX_RELATIONS_PER_ITEM`] claims has none, and is reported.
fn drop_overflow(claims: &mut BTreeMap<String, Vec<RelationClaim>>, report: &mut Report) {
    claims.retain(|path, found| {
        let fits = found.len() <= MAX_RELATIONS_PER_ITEM;
        if !fits {
            report.overflow.push(path.clone());
        }
        fits
    });
}

/// Builds the claims of `tree`. `cache` only saves parsing; it never changes the result.
#[must_use]
pub fn build(tree: &Tree, config: &Config, cache: &mut ParseCache) -> Build {
    let mut report = Report::default();
    let mut facts = link::Facts::new();
    let mut scripts = link::Facts::new();
    let mut contracts = link::Facts::new();
    let copies = copies_of(tree);
    let mut reported = BTreeSet::new();
    for file in &tree.files {
        let Some(language) = Language::of(&file.path) else {
            report.ignored += 1;
            continue;
        };
        if copies.get(file.path.as_str()).is_some_and(|&n| n > 1) {
            // Which copy is right is not ours to say: build none, report the path once.
            if reported.insert(file.path.as_str()) {
                refuse(&mut report, file, ParseFailure::DuplicatePath);
            }
        } else if file.bytes.len() > MAX_CONTENT_BYTES {
            skip_large(&mut report, &file.path);
        } else {
            match facts_of(file, language, config, cache, &mut report) {
                Ok(found) if language == Language::Rust => {
                    facts.insert(file.path.clone(), found);
                }
                Ok(found) if language.is_script() => {
                    scripts.insert(file.path.clone(), found);
                }
                Ok(found) => sort_json(&file.path, found, &mut contracts, &mut report),
                Err(reason) => refuse(&mut report, file, reason),
            }
        }
    }
    report.sort();
    let mut claims = link::link(
        &facts,
        &scripts,
        &script_paths(tree),
        &contracts,
        &tree.revision,
    );
    drop_overflow(&mut claims, &mut report);
    Build {
        revision: tree.revision.clone(),
        shapes: shapes_of([&facts, &scripts], &claims),
        claims,
        contracts: contracts.keys().cloned().collect(),
        report,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grammar_version_matches_cargo_toml() {
        let manifest = include_str!("../Cargo.toml");
        for language in [
            Language::Rust,
            Language::JavaScript,
            Language::TypeScript,
            Language::Tsx,
        ] {
            let (name, version) = language
                .grammar_version()
                .split_once(' ')
                .unwrap_or_default();
            let line = manifest
                .lines()
                .find(|l| l.starts_with(&format!("{name} ")))
                .unwrap_or_default();
            assert!(line.contains(&format!("\"={version}\"")), "{line}");
        }
    }
}
