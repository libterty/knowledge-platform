//! Command line: one command that reads a commit and writes batches. `main` only calls [`run`].

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, ValueEnum};
use kb_contract::{NonEmpty, Sensitivity, Source, Timestamp};
use serde_json::{Value, json};

use crate::{BatchLimits, Error, Meta, Options, Summary};

/// Exit code for a usage error, the same one clap uses.
const EXIT_USAGE: u8 = 2;

/// Reads one commit of a local repository, builds relation claims for its Rust files and writes
/// `ingest-request/v1` batches. It never posts them and never runs repository code.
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
    /// Most bytes of Rust source to read into memory; the run fails above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TOTAL_BYTES)]
    max_total_bytes: usize,
    /// Most entries the commit's recursive tree listing may have; git is killed above it.
    #[arg(long, default_value_t = crate::DEFAULT_MAX_TREE_ENTRIES)]
    max_tree_entries: usize,
    /// Time limit of each git call, in seconds; git is killed at it.
    #[arg(long, default_value_t = crate::DEFAULT_GIT_TIMEOUT.as_secs())]
    git_timeout_secs: u64,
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
            "path_not_utf8": skipped.path_not_utf8,
            "other_language": skipped.other_language,
        },
        "withheld": summary.withheld,
        "gaps": {
            "parse_errors": failed,
            "claim_overflow": report.overflow,
        },
    })
}

/// Exit codes: 0 success, 1 the run failed, 2 usage error.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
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
