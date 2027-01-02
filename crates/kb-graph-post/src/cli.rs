//! Command line. `main` only calls [`run`].

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{ArgGroup, Parser};
use serde_json::json;

use crate::{DEFAULT_TIMEOUT, Endpoint, Error, Options, Token, post_all};

/// Exit code for a usage error, the same one clap uses.
const EXIT_USAGE: u8 = 2;

/// Posts the batches `kb-graph` wrote to `/v1/ingest` of a knowledge platform service, in order,
/// and stops at the first failure. It reads the binding's sync cursor first, sends it as the fence
/// of every batch and advances it to the commit of the build with the last batch. When the cursor
/// already holds that commit, the batches are posted again without advancing it. Running it again
/// on the same directory is safe: an item the service already has comes back `unchanged` (no
/// content rewritten, no new claim set, nothing queued; one permission-check record). A service
/// without the sync cursor is an error, not a fallback. It refuses, before any ingest request, a build that does not follow the cursor's position (its `manifest.json` names neither that commit nor it as `previous`), so an older directory cannot move the cursor back; see `--replace-position`. It never reads a repository: build the batches with
/// `kb-graph` first.
///
/// The token is read from a file or from an environment variable, never from an argument.
#[derive(Debug, Parser)]
#[command(name = "kb-graph-post", version, about)]
#[command(group(ArgGroup::new("token").required(true).args(["token_file", "token_env"])))]
struct Cli {
    /// The `--out` directory of `kb-graph`.
    dir: PathBuf,
    /// Base URL of the service, for example `https://kb.example.invalid`. `http` is accepted only
    /// for a loopback IP address such as `http://127.0.0.1:8080`.
    #[arg(long)]
    url: String,
    /// File whose first line is the connector's bearer token. Should be readable by you only.
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Name of the environment variable that holds the connector's bearer token.
    #[arg(long)]
    token_env: Option<String>,
    /// Time limit of each request in seconds.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT.as_secs(), value_parser = clap::value_parser!(u64).range(1..))]
    timeout_secs: u64,
    /// Move the cursor to this build although the build does not follow the stored position (after
    /// a force push, or to go back on purpose). It must equal the stored position exactly, so a
    /// command written for an older cursor cannot overwrite a newer one.
    #[arg(long, value_name = "SHA")]
    replace_position: Option<String>,
}

fn options(cli: Cli) -> Result<Options, Error> {
    let token = match (&cli.token_file, &cli.token_env) {
        (Some(path), None) => Token::from_file(path)?,
        (None, Some(name)) => Token::from_env(name)?,
        _ => return Err(Error::new("token", "give --token-file or --token-env")),
    };
    Ok(Options {
        dir: cli.dir,
        endpoint: Endpoint::parse(&cli.url)?,
        token,
        timeout: Duration::from_secs(cli.timeout_secs),
        replace_position: cli.replace_position,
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
    let replace_given = cli.replace_position.is_some();
    match options(cli).and_then(|options| post_all(&options)) {
        Ok(report) => {
            if report.already_at_commit {
                eprintln!(
                    "kb-graph-post: the cursor was already at this commit, so the batches were posted again to refresh permission checks and the cursor was not advanced"
                );
                if replace_given {
                    eprintln!(
                        "kb-graph-post: --replace-position was ignored: the cursor is already at this commit, so there was nothing to replace"
                    );
                }
            } else if report.batches == 0 {
                eprintln!(
                    "kb-graph-post: nothing to post (the directory holds no batches); the cursor was not advanced"
                );
            }
            println!(
                "{}",
                json!({
                    "batches": report.batches,
                    "items": report.items,
                    "created": report.created,
                    "unchanged": report.unchanged,
                    "checkpoint_seq": report.cursor_seq,
                    "already_at_commit": report.already_at_commit,
                })
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("kb-graph-post: {err}");
            ExitCode::FAILURE
        }
    }
}
