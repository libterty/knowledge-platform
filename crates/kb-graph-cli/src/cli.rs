//! Command line: one command that reads a commit and writes batches. `main` only calls [`run`].

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, ValueEnum};
use kb_contract::{NonEmpty, Sensitivity, Source, Timestamp};
use serde_json::{Value, json};

use kb_graph::TraceConfig;

use crate::{
    BatchLimits, CacheOptions, CacheStats, Error, Meta, Options, Summary, TraceOptions, Update,
};

/// Exit code for a usage error, the same one clap uses.
const EXIT_USAGE: u8 = 2;

/// Reads one commit of a local repository, builds relation claims for its Rust files and its
/// JSON Schema files (contracts), and writes `ingest-request/v1` batches. It never posts them and never runs repository code.
#[derive(Debug, Parser)]
#[command(name = "kb-graph", version, about)]
struct Cli {
    /// Local Git repository (a work tree or a bare repository).
    repo: PathBuf,
    /// Full commit SHA to read: 40 or 64 lowercase hex characters.
    #[arg(long)]
    commit: String,
    /// Output directory. Must not exist or must be empty.
    #[arg(long)]
    out: PathBuf,
    /// `binding` of every item: the source binding the connector sends under.
    #[arg(long)]
    binding: String,
    /// `source.provider` of every item.
    #[arg(long)]
    provider: String,
    /// `source.instance` of every item.
    #[arg(long)]
    instance: String,
    /// Item locator is `<LOCATOR_BASE>/<commit>/<path>`; http or https, no credentials.
    #[arg(long)]
    locator_base: String,
    #[arg(long)]
    acl_version: String,
    #[arg(long, value_enum, default_value_t = Level::Internal)]
    sensitivity: Level,
    #[arg(long, default_value = "default")]
    retention_policy: String,
    /// Most bytes of source to read into memory, Rust and JSON files together (JSON shares this
    /// budget with Rust); the run fails above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TOTAL_BYTES)]
    max_total_bytes: usize,
    /// Most entries the commit's recursive tree listing may have; git is killed above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TREE_ENTRIES)]
    max_tree_entries: usize,
    /// Time limit of each git call, in seconds; git is killed at it.
    #[arg(long, default_value_t = crate::DEFAULT_GIT_TIMEOUT.as_secs())]
    git_timeout_secs: u64,
    /// Full SHA of the commit an earlier build covered. If it is an ancestor of --commit (and
    /// the history is complete and no manifest or toolchain file changed), parses are read from
    /// --cache-dir; otherwise every file is parsed and the summary says why. The batches are the
    /// same either way. Without --cache-dir nothing is reused, but the ancestry is still checked
    /// and recorded in manifest.json, which is what lets `kb-graph-post` move a sync cursor.
    #[arg(long)]
    previous: Option<String>,
    /// Directory for the parse cache (created with mode 0700; an existing one must be private,
    /// owned by you and not a symlink, and must not be inside the repository or --out). Entries
    /// are kept per --binding under `<dir>/<sha256 of the binding>/`. Without it nothing is kept
    /// between runs.
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Size cap of the cache directory; the least recently used entries are deleted after a run.
    #[arg(long, default_value_t = crate::DEFAULT_CACHE_MAX_BYTES, requires = "cache_dir")]
    cache_max_bytes: u64,
    /// `retrieved_at` and `acl_checked_at` (YYYY-MM-DDTHH:MM:SSZ). Default: the current time.
    #[arg(long, value_parser = Timestamp::parse)]
    now: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Level {
    Public,
    Internal,
    Confidential,
    Restricted,
}

impl From<Level> for Sensitivity {
    fn from(level: Level) -> Self {
        match level {
            Level::Public => Self::Public,
            Level::Internal => Self::Internal,
            Level::Confidential => Self::Confidential,
            Level::Restricted => Self::Restricted,
        }
    }
}

fn options(cli: Cli) -> Result<Options, Error> {
    let non_empty = |name: &str, text: &str| {
        NonEmpty::parse(text).map_err(|_| Error::new(name, "must not be empty"))
    };
    let now = cli.now.unwrap_or_else(|| {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        Timestamp::from_unix(i64::try_from(secs).unwrap_or(0))
    });
    Ok(Options {
        repo: cli.repo,
        commit: cli.commit,
        out_dir: cli.out,
        meta: Meta {
            binding: non_empty("--binding", &cli.binding)?,
            source: Source {
                provider: non_empty("--provider", &cli.provider)?,
                instance: non_empty("--instance", &cli.instance)?,
            },
            locator_base: cli.locator_base,
            sensitivity: cli.sensitivity.into(),
            acl_version: non_empty("--acl-version", &cli.acl_version)?,
            retention_policy: non_empty("--retention-policy", &cli.retention_policy)?,
            retrieved_at: now,
            acl_checked_at: now,
        },
        limits: BatchLimits::default(),
        max_total_bytes: cli.max_total_bytes,
        max_tree_entries: cli.max_tree_entries,
        git_timeout: std::time::Duration::from_secs(cli.git_timeout_secs),
        previous: cli.previous,
        cache: cli.cache_dir.map(|dir| CacheOptions {
            dir,
            max_bytes: cli.cache_max_bytes,
        }),
    })
}

fn update_json(update: &Update) -> Value {
    let changes = update.changes.as_ref().map(|changes| {
        json!({
            "added": changes.added,
            "modified": changes.modified,
            "deleted": changes.deleted,
            "renamed": changes.renamed.iter()
                .map(|r| json!({"from": r.from, "to": r.to}))
                .collect::<Vec<_>>(),
            "config_changed": changes.config_changed,
            "other_files_changed": changes.other_files_changed,
        })
    });
    json!({
        "mode": update.mode.as_str(),
        "reason": update.reason.as_str(),
        "previous": update.previous.as_ref().map(kb_contract::CodeRevision::as_str),
        "previous_recorded": update.previous_recorded().is_some(),
        "previous_not_recorded_reason": update.not_recorded_reason().map(crate::Reason::as_str),
        "changes": changes,
    })
}

fn cache_json(stats: &CacheStats) -> Value {
    json!({
        "hits": stats.hits,
        "misses": stats.misses,
        "ignored": stats.ignored,
        "stored": stats.stored,
        "store_failed": stats.store_failed,
        "evicted": stats.evicted,
    })
}

/// The summary as JSON: counts and paths only, never content.
fn summary_json(summary: &Summary) -> Value {
    let report = &summary.build.report;
    let skipped = &summary.skipped;
    let failed: Vec<Value> = report
        .parse_errors
        .iter()
        .map(|e| json!({"path": e.path, "reason": format!("{:?}", e.reason)}))
        .collect();
    json!({
        "revision": summary.revision.as_str(),
        "batches": summary.files.len(),
        "items": summary.items,
        "claims": summary.claims,
        "files": summary.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "skipped": {
            "symlinks": skipped.symlinks,
            "submodules": skipped.submodules,
            "too_large": skipped.too_large,
            "not_utf8": skipped.not_utf8,
            "invalid_plain_json": skipped.invalid_plain_json,
            "large_plain_json": skipped.large_plain_json,
            "path_not_utf8": skipped.path_not_utf8,
            "other_language": skipped.other_language,
        },
        "withheld": summary.withheld,
        "build": {"parsed": report.parsed, "reused": report.reused},
        "update": update_json(&summary.update),
        "cache": summary.cache.as_ref().map(cache_json),
        "gaps": {
            "parse_errors": failed,
            "claim_overflow": report.overflow,
        },
    })
}

/// Traces the change between two commits of a local repository to the code that depends on it,
/// and prints the result as one JSON document. It reads the repository the same way a build does
/// (plumbing only, no repository code runs) and writes nothing. A repository whose directory is
/// called `trace` must be given as `./trace`.
#[derive(Debug, Parser)]
#[command(name = "kb-graph trace", version, about)]
struct TraceCli {
    /// Local Git repository (a work tree or a bare repository).
    repo: PathBuf,
    /// Full commit SHA of the older side: 40 or 64 lowercase hex characters.
    #[arg(long)]
    base: String,
    /// Full commit SHA of the newer side.
    #[arg(long)]
    head: String,
    /// Most hops from a changed symbol or file to a consumer (at most 64).
    #[arg(long, default_value_t = TraceConfig::default().max_depth, value_parser = clap::value_parser!(u32).range(..=i64::from(kb_graph::MAX_DEPTH)))]
    max_depth: u32,
    /// Most hops in the whole trace (consumers, tests, importers and possible consumers); the
    /// trace says where it was cut.
    #[arg(long, default_value_t = TraceConfig::default().max_hops)]
    max_hops: usize,
    /// Most bytes of source (Rust and JSON together) to read into memory per commit; the run fails
    /// above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TOTAL_BYTES)]
    max_total_bytes: usize,
    /// Most entries a commit's recursive tree listing may have; git is killed above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TREE_ENTRIES)]
    max_tree_entries: usize,
    /// Time limit of each git call, in seconds; git is killed at it.
    #[arg(long, default_value_t = crate::DEFAULT_GIT_TIMEOUT.as_secs())]
    git_timeout_secs: u64,
}

fn parse_failure(err: &clap::Error) -> ExitCode {
    // clap writes help and version to stdout and real errors to stderr.
    let _ = err.print();
    ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(EXIT_USAGE))
}

fn run_trace(args: &[OsString]) -> ExitCode {
    let name = OsString::from("kb-graph trace");
    let rest = args.get(2..).unwrap_or_default().iter().cloned();
    let cli = match TraceCli::try_parse_from(std::iter::once(name).chain(rest)) {
        Ok(cli) => cli,
        Err(err) => return parse_failure(&err),
    };
    let options = TraceOptions {
        repo: cli.repo,
        base: cli.base,
        head: cli.head,
        config: TraceConfig {
            max_depth: cli.max_depth,
            max_hops: cli.max_hops,
        },
        max_total_bytes: cli.max_total_bytes,
        max_tree_entries: cli.max_tree_entries,
        git_timeout: std::time::Duration::from_secs(cli.git_timeout_secs),
    };
    let printed = crate::run_trace(&options)
        .map_err(|err| err.to_string())
        .and_then(|trace| serde_json::to_string(&trace).map_err(|err| err.to_string()));
    match printed {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("kb-graph: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Exit codes: 0 success, 1 the run failed, 2 usage error. `kb-graph trace ...` is the tracing
/// command (see [`TraceCli`]); anything else is a build.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    if args.get(1).is_some_and(|arg| arg == "trace") {
        return run_trace(&args);
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            // clap writes help and version to stdout and real errors to stderr.
            let _ = err.print();
            return ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(EXIT_USAGE));
        }
    };
    match options(cli).and_then(|options| crate::run(&options)) {
        Ok(summary) => {
            println!("{}", summary_json(&summary));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("kb-graph: {err}");
            ExitCode::FAILURE
        }
    }
}
