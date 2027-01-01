//! `kb-graph`: reads one commit of a local Git repository, builds relation claims with
//! [`kb_graph`] and writes `ingest-request/v1` batches as JSON files (#7).
//!
//! This is the separate process the owner asked for: untrusted source is parsed here, never in
//! `kb-api` or `kb-worker`. It does not post. A connector sends the files to `/v1/ingest`.
//! The library `kb-graph` stays free of I/O; everything that touches git or the disk is here.

pub mod batch;
pub mod cli;
mod error;
mod git;
mod output;
pub mod tree;

pub use batch::{BatchLimits, Meta};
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
}

/// What a run found and wrote.
#[derive(Debug)]
pub struct Summary {
    pub revision: CodeRevision,
    pub files: Vec<PathBuf>,
    pub items: usize,
    pub claims: usize,
    pub skipped: tree::Skipped,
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
    output::check_empty(&options.out_dir)?;
    let git = git::Git::open(&options.repo)?;
    let commit = tree::read(&git, revision.clone())?;
    let source = kb_graph::Tree {
        revision: revision.clone(),
        files: commit.files,
    };
    let build = kb_graph::build(&source, &Config::default(), &mut ParseCache::default());
    let items = batch::items(&source.files, &build, &revision, commit.time, &options.meta)?;
    let claims = build.claims.values().map(Vec::len).sum();
    let count = items.len();
    let batches = batch::split(items, options.limits)?;
    let files = output::write(&options.out_dir, &batches)?;
    Ok(Summary {
        revision,
        files,
        items: count,
        claims,
        skipped: commit.skipped,
        build,
    })
}
