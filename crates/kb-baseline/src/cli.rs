//! Command line entry point. `main` only calls [`run`] and returns its exit code.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::case::LoadedCase;
use crate::check;
use crate::error::Error;
use crate::gitbuild;
use crate::time::Timestamp;

/// Exit code for a usage error, the same one clap uses.
const EXIT_USAGE: u8 = 2;

#[derive(Debug, Parser)]
#[command(name = "kb-baseline", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Build a case's git history into <OUT_DIR>/repo and print the commit SHAs as JSON.
    Build {
        /// Directory with case.json, history.json, external.json and files/.
        case_dir: PathBuf,
        /// Output directory. Must not exist or must be empty.
        out_dir: PathBuf,
        /// Build only the steps dated at or before this UTC time (YYYY-MM-DDTHH:MM:SSZ).
        #[arg(long, value_parser = Timestamp::parse)]
        up_to: Option<Timestamp>,
    },
    /// Build the case up to its as_of and run the four gates over review runs.
    Check {
        /// Directory with case.json, history.json, external.json and files/.
        case_dir: PathBuf,
        /// review-output/v1 files to check.
        #[arg(required = true)]
        runs: Vec<PathBuf>,
        /// Output for a query whose record the caller may not see. Needs --missing.
        #[arg(long, requires = "missing")]
        denied: Option<PathBuf>,
        /// Output for the same query when the record does not exist. Needs --denied.
        #[arg(long, requires = "denied")]
        missing: Option<PathBuf>,
    },
}

/// Runs the tool. Exit codes: 0 success, 1 invalid fixture or failed build, 2 usage error.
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
    match execute(cli.command) {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(lines) => {
            for line in lines {
                eprintln!("{line}");
            }
            ExitCode::FAILURE
        }
    }
}

/// Err holds the lines to print on stderr.
fn execute(command: Command) -> Result<String, Vec<String>> {
    match command {
        Command::Build {
            case_dir,
            out_dir,
            up_to,
        } => build(&case_dir, &out_dir, up_to.as_ref()).map_err(|err| vec![err.to_string()]),
        Command::Check {
            case_dir,
            runs,
            denied,
            missing,
        } => {
            let denied_missing = denied.as_deref().zip(missing.as_deref());
            let request = check::Request {
                case_dir: &case_dir,
                runs: &runs,
                denied_missing,
            };
            check::run(&request).map(|passed| report(&passed))
        }
    }
}

fn report(passed: &check::Passed) -> String {
    let pair = if passed.denied_missing_checked {
        "pass"
    } else {
        "skipped"
    };
    serde_json::json!({
        "case": passed.case,
        "runs": passed.runs,
        "gates": {
            "frozen": "pass",
            "unauthorized": "pass",
            "future": "pass",
            "denied_missing": pair,
        },
        "citation_unresolved": passed.unresolved,
    })
    .to_string()
}

fn build(case_dir: &Path, out_dir: &Path, up_to: Option<&Timestamp>) -> Result<String, Error> {
    let case = LoadedCase::load(case_dir)?;
    let built = gitbuild::build(&case, out_dir, up_to)?;
    built.check(&case.history)?;
    let steps: serde_json::Map<String, serde_json::Value> = built
        .steps
        .iter()
        .map(|(name, sha)| (name.clone(), sha.as_str().into()))
        .collect();
    Ok(serde_json::json!({"head": built.head, "steps": steps}).to_string())
}
