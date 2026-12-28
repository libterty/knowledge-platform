//! Command line entry point. `main` only calls [`run`] and returns its exit code.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use crate::case::LoadedCase;
use crate::check;
use crate::error::Error;
use crate::gitbuild;
use crate::prepare;
use crate::report::{Verdict, load, markdown};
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
    /// Write what a reviewer may see for each case into <OUT_DIR>/<case id>/<setup>/ and print a summary.
    Prepare {
        /// Directory with one sub-directory per case, each with case.json, history.json and
        /// external.json. labels.json is never read.
        cases_dir: PathBuf,
        /// Output directory. Each <case id>/<setup> inside it must not exist or must be empty.
        out_dir: PathBuf,
        /// Setup to prepare; repeat for several. Default: all of them.
        #[arg(long = "setup", value_enum)]
        setups: Vec<SetupArg>,
    },
    /// Score the runs of every case, compare the setups and print the report. Exit 1 when it fails.
    Report {
        /// Directory with one sub-directory per case, each with case.json, history.json,
        /// external.json and labels.json.
        cases_dir: PathBuf,
        /// Directory with one sub-directory per case id, holding local.json, kb.json and optionally
        /// graph.json, denied.json and missing.json.
        runs_dir: PathBuf,
        /// kb-baseline.thresholds/v1 file. Without it only the gates decide the verdict.
        #[arg(long)]
        thresholds: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
}

/// The setups `prepare` supports; `graph` is not one of them yet.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum SetupArg {
    Local,
    Kb,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Json,
    Markdown,
}

impl SetupArg {
    fn matches(self, setup: prepare::Setup) -> bool {
        matches!(
            (self, setup),
            (Self::Local, prepare::Setup::Local) | (Self::Kb, prepare::Setup::Kb)
        )
    }
}

/// What a command prints on stdout, and whether it counts as success.
struct Outcome {
    text: String,
    success: bool,
}

impl Outcome {
    fn ok(text: String) -> Self {
        Self {
            text,
            success: true,
        }
    }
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
        Ok(outcome) => {
            println!("{}", outcome.text);
            if outcome.success {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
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
fn execute(command: Command) -> Result<Outcome, Vec<String>> {
    match command {
        Command::Build {
            case_dir,
            out_dir,
            up_to,
        } => build(&case_dir, &out_dir, up_to.as_ref())
            .map(Outcome::ok)
            .map_err(|err| vec![err.to_string()]),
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
            check::run(&request).map(|passed| Outcome::ok(report(&passed)))
        }
        Command::Prepare {
            cases_dir,
            out_dir,
            setups,
        } => prepare_cases(&cases_dir, &out_dir, &setups),
        Command::Report {
            cases_dir,
            runs_dir,
            thresholds,
            format,
        } => {
            let request = load::Request {
                cases_dir: &cases_dir,
                runs_dir: &runs_dir,
                thresholds: thresholds.as_deref(),
            };
            let report = load::run(&request)?;
            let text = match format {
                Format::Json => serde_json::to_string_pretty(&report)
                    .map_err(|err| vec![format!("report: {err}")])?,
                Format::Markdown => markdown::render(&report).trim_end().to_owned(),
            };
            Ok(Outcome {
                text,
                success: report.verdict == Verdict::Pass,
            })
        }
    }
}

fn prepare_cases(
    cases_dir: &Path,
    out_dir: &Path,
    setups: &[SetupArg],
) -> Result<Outcome, Vec<String>> {
    let chosen: Vec<prepare::Setup> = prepare::Setup::ALL
        .into_iter()
        .filter(|setup| setups.is_empty() || setups.iter().any(|arg| arg.matches(*setup)))
        .collect();
    let request = prepare::Request {
        cases_dir,
        out_dir,
        setups: &chosen,
    };
    let summary = prepare::run(&request)?;
    let text = serde_json::to_string(&summary).map_err(|err| vec![format!("prepare: {err}")])?;
    Ok(Outcome::ok(text))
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
