//! `kb-graph`: reads one commit of a local Git repository, builds relation claims with
//! [`kb_graph`] and writes `ingest-request/v1` batches as JSON files (#7).
//!
//! This is the separate process the owner asked for: untrusted source is parsed here, never in
//! `kb-api` or `kb-worker`. It does not post. A connector sends the files to `/v1/ingest`.
//! The library `kb-graph` stays free of I/O; everything that touches git or the disk is here.

pub mod batch;
pub mod cli;
mod diff_trace;
mod error;
mod git;
mod output;
pub mod tree;

pub use batch::{BatchLimits, Meta};
pub use diff_trace::{TraceOptions, run_trace};
pub use error::Error;

use std::path::PathBuf;

use kb_contract::CodeRevision;
use kb_graph::{Build, Config, ParseCache};

/// What one run does.
#[derive(Debug, Clone)]
pub struct Options {
    pub repo: PathBuf,
    /// Full commit SHA (40 or 64 lowercase hex). A name or an abbreviation is not accepted: the
    /// revision is part of every claim and must not move.
    pub commit: String,
    pub out_dir: PathBuf,
    pub meta: Meta,
    pub limits: BatchLimits,
    /// Most bytes of Rust source one run reads into memory. Above it the run fails before
    /// reading any blob. See [`DEFAULT_MAX_TOTAL_BYTES`].
    pub max_total_bytes: usize,
    /// Most entries the commit's recursive tree listing may have. See
    /// [`DEFAULT_MAX_TREE_ENTRIES`].
    pub max_tree_entries: usize,
    /// Time limit of each git call. See [`DEFAULT_GIT_TIMEOUT`].
    pub git_timeout: std::time::Duration,
}

/// Default for [`Options::max_tree_entries`]. A tree can share subtrees, so a few objects can
/// list billions of entries; the cap bounds the listing, and `max_total_bytes` bounds the source.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 1_000_000;
pub use git::DEFAULT_TIMEOUT as DEFAULT_GIT_TIMEOUT;

/// Default for [`Options::max_total_bytes`]: 512 MiB. The files are held in memory, and an item
/// is a copy of each.
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 512 * 1024 * 1024;

/// What a run found and wrote.
#[derive(Debug)]
pub struct Summary {
    pub revision: CodeRevision,
    pub files: Vec<PathBuf>,
    pub items: usize,
    pub claims: usize,
    pub skipped: tree::Skipped,
    /// Files read but given no item, because they gave no claims (parse error or overflow). The
    /// service keeps what an earlier build recorded for them.
    pub withheld: Vec<String>,
    pub build: Build,
}

/// Reads the commit, builds, and writes the batches into `options.out_dir`, which must not exist
/// or must be empty. Nothing is written when reading or building fails.
///
/// # Errors
/// See [`Error`]: the commit is missing, the repository is refused, a value breaks the contract,
/// or the output directory cannot be written.
pub fn run(options: &Options) -> Result<Summary, Error> {
    let revision = CodeRevision::parse(&options.commit).map_err(|_| {
        Error::new(
            "commit",
            "give the full commit SHA (40 or 64 lowercase hex)",
        )
    })?;
    options.limits.check()?;
    batch::check_locator_base(&options.meta.locator_base)?;
    output::check_empty(&options.out_dir)?;
    let git = git::Git::open(&options.repo, options.git_timeout)?;
    let commit = tree::read(
        &git,
        revision.clone(),
        tree::Caps {
            max_total_bytes: options.max_total_bytes,
            max_entries: options.max_tree_entries,
        },
    )?;
    let source = kb_graph::Tree {
        revision: revision.clone(),
        files: commit.files,
    };
    let build = kb_graph::build(&source, &Config::default(), &mut ParseCache::default());
    let items = batch::items(&source.files, &build, &revision, commit.time, &options.meta)?;
    let claims = build.claims.values().map(Vec::len).sum();
    let count = items.len();
    let withheld = source
        .files
        .iter()
        .filter(|file| !build.claims.contains_key(&file.path))
        .map(|file| file.path.clone())
        .collect();
    let batches = batch::split(items, options.limits)?;
    let files = output::write(&options.out_dir, &batches)?;
    Ok(Summary {
        revision,
        files,
        items: count,
        claims,
        skipped: commit.skipped,
        withheld,
        build,
    })
}
