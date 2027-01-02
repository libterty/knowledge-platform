//! `kb-graph`: reads one commit of a local Git repository, builds relation claims with
//! [`kb_graph`] and writes `ingest-request/v1` batches as JSON files (#7).
//!
//! This is the separate process the owner asked for: untrusted source is parsed here, never in
//! `kb-api` or `kb-worker`. It does not post. A connector sends the files to `/v1/ingest`.
//! The library `kb-graph` stays free of I/O; everything that touches git or the disk is here.

pub mod batch;
pub mod cli;
mod diff_trace;
mod disk_cache;
mod error;
mod git;
mod manifest;
mod output;
pub mod tree;
mod update;

pub use batch::{BatchLimits, Meta};
pub use diff_trace::{TraceOptions, run_trace};
pub use disk_cache::Stats as CacheStats;
pub use error::Error;
pub use update::{Changes, Mode, Reason, Rename, Update};

use std::path::PathBuf;

use kb_contract::CodeRevision;
use kb_graph::{Build, Config, ParseCache};

use disk_cache::{DiskCache, Session};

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
    /// Most bytes of Rust and JSON source one run reads into memory. Above it the run fails before
    /// reading any blob. See [`DEFAULT_MAX_TOTAL_BYTES`].
    pub max_total_bytes: usize,
    /// Most entries the commit's recursive tree listing may have. See
    /// [`DEFAULT_MAX_TREE_ENTRIES`].
    pub max_tree_entries: usize,
    /// Time limit of each git call. See [`DEFAULT_GIT_TIMEOUT`].
    pub git_timeout: std::time::Duration,
    /// Full SHA of the commit an earlier build covered. With it the run checks that it is an
    /// ancestor of `commit` and, if so, reuses the cache; otherwise it says why it did not. See
    /// the `update` module.
    pub previous: Option<String>,
    /// The parse cache on disk. Without it nothing is reused or kept between runs.
    pub cache: Option<CacheOptions>,
}

/// Where the parse cache lives and how big it may get.
#[derive(Debug, Clone)]
pub struct CacheOptions {
    /// Created (0700) if missing. An existing directory must be private to the user, owned by
    /// them and not a symlink, and must not be inside the repository or the output directory.
    /// Entries are kept per binding under `<dir>/<sha256 of the binding>/`; to revoke a
    /// binding's derived data, delete that subdirectory.
    pub dir: PathBuf,
    /// Per binding. While writing the cache stops storing at the cap and never stores one entry
    /// over an eighth of it; after a run the least recently used entries are deleted until the
    /// entries fit.
    pub max_bytes: u64,
}

/// Default for [`CacheOptions::max_bytes`]: 256 MiB.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;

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
    /// Whether parse work could be reused, why, and what changed since `--previous`.
    pub update: Update,
    /// What the disk cache did; `None` without `--cache-dir`.
    pub cache: Option<CacheStats>,
}

/// Reads the commit, builds, and writes the batches and `manifest.json` into `options.out_dir`,
/// which must not exist or must be empty. Nothing is written when reading or building fails.
///
/// # Errors
/// See [`Error`]: the commit is missing, the repository is refused, a value breaks the contract,
/// or the output directory cannot be written.
pub fn run(options: &Options) -> Result<Summary, Error> {
    let revision = check_options(options)?;
    let git = git::Git::open(&options.repo, options.git_timeout)?;
    let caps = tree::Caps {
        max_total_bytes: options.max_total_bytes,
        max_entries: options.max_tree_entries,
    };
    let commit = tree::read(&git, revision.clone(), caps)?;
    let update = update::plan(
        &git,
        options.previous.as_deref(),
        &revision,
        update::Current {
            blobs: &commit.blobs,
            entries: &commit.entries,
        },
        caps,
        options.cache.is_some(),
    )?;
    let source = kb_graph::Tree {
        revision: revision.clone(),
        files: commit.files,
    };
    let (build, cache) = build_reusing(&source, &update, options)?;
    let items = batch::items(&source.files, &build, &revision, commit.time, &options.meta)?;
    let claims = build.claims.values().map(Vec::len).sum();
    let count = items.len();
    let withheld = withheld(&source.files, &build);
    // The build read the JSON that is valid UTF-8 and not valid JSON: it joins the ones that are
    // not UTF-8, in one list.
    let mut skipped = commit.skipped;
    skipped
        .invalid_plain_json
        .extend(build.report.invalid_plain_json.iter().cloned());
    skipped.invalid_plain_json.sort();
    let batches = batch::split(items, options.limits)?;
    let files = output::write(&options.out_dir, &batches, &manifest_of(&revision, &update))?;
    Ok(Summary {
        revision,
        files,
        items: count,
        claims,
        skipped,
        withheld,
        build,
        update,
        cache,
    })
}

/// The manifest of the build: `previous` only when its ancestry was verified.
fn manifest_of(revision: &CodeRevision, update: &Update) -> serde_json::Value {
    let previous = update
        .previous
        .as_ref()
        .filter(|_| update.ancestry_verified)
        .map(CodeRevision::as_str);
    manifest::json(revision.as_str(), previous)
}

/// Files read but given no item, because they gave no claims (parse error or overflow). Plain
/// JSON is valid data that is no contract: read, and nothing to keep or to retract.
fn withheld(files: &[kb_graph::SourceFile], build: &Build) -> Vec<String> {
    files
        .iter()
        .filter(|file| !build.claims.contains_key(&file.path))
        .filter(|file| !build.report.is_plain_json(&file.path))
        .map(|file| file.path.clone())
        .collect()
}

/// Everything that can be refused before the repository is touched. Returns the commit.
fn check_options(options: &Options) -> Result<CodeRevision, Error> {
    let revision = CodeRevision::parse(&options.commit).map_err(|_| {
        Error::new(
            "commit",
            "give the full commit SHA (40 or 64 lowercase hex)",
        )
    })?;
    options.limits.check()?;
    batch::check_locator_base(&options.meta.locator_base)?;
    output::check_empty(&options.out_dir)?;
    if let Some(cache) = &options.cache {
        disk_cache::check_location(
            &cache.dir,
            &[
                (&options.repo, "the repository"),
                (&options.out_dir, "--out"),
            ],
        )?;
    }
    Ok(revision)
}

/// Builds `source`. With a cache directory, a build that `update` allows to be incremental loads
/// earlier parses from it first, and every parse made now is stored after. The claims are the
/// same either way: the cache only holds parses, and linking always runs over the whole tree.
fn build_reusing(
    source: &kb_graph::Tree,
    update: &Update,
    options: &Options,
) -> Result<(Build, Option<CacheStats>), Error> {
    let config = Config::default();
    let mut parses = ParseCache::default();
    let Some(cache) = &options.cache else {
        return Ok((kb_graph::build(source, &config, &mut parses), None));
    };
    let mut session = Session::new(DiskCache::open(
        &cache.dir,
        &partition_label(&options.meta),
        cache.max_bytes,
    )?);
    let read = update.mode == Mode::Incremental;
    session.preload(&source.files, &config, &mut parses, read);
    let build = kb_graph::build(source, &config, &mut parses);
    Ok((build, Some(session.finish(&parses))))
}

/// What a cache partition belongs to. A binding name is unique only within one repository, so the
/// partition also names the provider, the instance and the locator base (which names the
/// repository). Each part is length-prefixed so two different tuples never give the same label.
fn partition_label(meta: &batch::Meta) -> String {
    [
        meta.source.provider.as_str(),
        meta.source.instance.as_str(),
        meta.locator_base.as_str(),
        meta.binding.as_str(),
    ]
    .iter()
    .map(|part| format!("{}:{part}", part.len()))
    .collect::<Vec<_>>()
    .join("\n")
}
