//! Reads the cases and runs of a baseline from disk, runs the gates and scores every run.
//!
//! Layout: `<cases_dir>/<id>/{case,history,external,labels}.json` and
//! `<runs_dir>/<id>/{local,kb}.json`, with `graph.json` optional and `denied.json` and `missing.json`
//! given together or not at all. Every problem is an error that names a file and a position, never
//! content, and stops the report: a partial report would hide the case that could not be read.

use std::path::{Path, PathBuf};

use super::{CaseResult, Report, ScoredRun, build};
use crate::case::LoadedCase;
use crate::check::evaluate;
use crate::error::Error;
use crate::gate::Violation;
use crate::labels::Labels;
use crate::review_output::{ReviewOutput, Setup};
use crate::score;
use crate::thresholds::Thresholds;

pub struct Request<'a> {
    pub cases_dir: &'a Path,
    pub runs_dir: &'a Path,
    pub thresholds: Option<&'a Path>,
}

/// Err holds the lines for stderr.
pub fn run(request: &Request<'_>) -> Result<Report, Vec<String>> {
    run_inner(request).map_err(|err| vec![err.to_string()])
}

fn run_inner(request: &Request<'_>) -> Result<Report, Error> {
    let thresholds = request.thresholds.map(read_thresholds).transpose()?;
    let mut cases = Vec::new();
    for dir in case_dirs(request.cases_dir)? {
        cases.push(load_case(&dir, request.runs_dir)?);
    }
    Ok(build(&cases, thresholds.as_ref()))
}

fn read_thresholds(path: &Path) -> Result<Thresholds, Error> {
    let text = std::fs::read_to_string(path).map_err(|err| Error::new(path.display(), err))?;
    Thresholds::parse(&text).map_err(|reason| Error::new(path.display(), reason))
}

/// Sub-directories of `dir`, sorted by name so the report does not depend on the file system.
pub(crate) fn case_dirs(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let entries = std::fs::read_dir(dir).map_err(|err| Error::new(dir.display(), err))?;
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.map_err(|err| Error::new(dir.display(), err))?.path();
        if path.is_dir() {
            found.push(path);
        }
    }
    found.sort();
    if found.is_empty() {
        return Err(Error::new(dir.display(), "no case directories"));
    }
    Ok(found)
}

fn load_case(dir: &Path, runs_dir: &Path) -> Result<CaseResult, Error> {
    let case = LoadedCase::load(dir)?;
    let labels = Labels::load(&case)?;
    if dir.file_name().and_then(|n| n.to_str()) != Some(case.case.id.as_str()) {
        return Err(Error::new(
            dir.join("case.json").display(),
            "the directory name is not the case id",
        ));
    }
    let runs = runs_dir.join(&case.case.id);
    let (mut outputs, setups) = read_setups(&runs)?;
    let pair = read_pair(&runs, &mut outputs)?;
    let evaluation =
        evaluate(&case, &outputs, pair).map_err(|err| Error::new(dir.display(), err))?;
    let mut scored = Vec::new();
    for (index, (setup, output)) in setups.iter().zip(&outputs).enumerate() {
        scored.push(ScoredRun {
            setup: *setup,
            run_source: output.run_source,
            score: score::run(
                &labels,
                &case.history,
                output,
                index,
                &evaluation.unresolved,
            ),
            latency_ms: output.measurements.latency_ms,
            cost_usd: output.measurements.cost_usd,
            tokens: output.measurements.tokens,
            violations: in_run(&evaluation.violations, index),
        });
    }
    let pair_violations = pair_violations(&evaluation.violations, setups.len(), pair);
    Ok(CaseResult {
        id: case.case.id,
        runs: scored,
        pair_violations,
    })
}

/// Violations of the denied and missing runs, with locations such as `denied.gaps`.
fn pair_violations(
    violations: &[Violation],
    setups: usize,
    pair: Option<(usize, usize)>,
) -> Vec<Violation> {
    violations
        .iter()
        .filter_map(|v| match v.in_run() {
            Some((index, _)) if index < setups => None,
            Some((index, within)) => {
                let name = match pair {
                    Some((denied, _)) if index == denied => "denied",
                    _ => "missing",
                };
                let rest = if within.is_empty() {
                    String::new()
                } else {
                    format!(".{within}")
                };
                Some(Violation::new(v.gate, format!("{name}{rest}")))
            }
            None => Some(v.clone()),
        })
        .collect()
}

/// The violations of run `index`, with locations inside the run.
fn in_run(violations: &[Violation], index: usize) -> Vec<Violation> {
    violations
        .iter()
        .filter_map(|v| {
            let (run, within) = v.in_run()?;
            (run == index).then(|| Violation::new(v.gate, within))
        })
        .collect()
}

const SETUP_FILES: [(Setup, &str, bool); 3] = [
    (Setup::Local, "local.json", true),
    (Setup::Graph, "graph.json", false),
    (Setup::Kb, "kb.json", true),
];

fn read_setups(runs: &Path) -> Result<(Vec<ReviewOutput>, Vec<Setup>), Error> {
    let (mut outputs, mut setups) = (Vec::new(), Vec::new());
    for (setup, file, required) in SETUP_FILES {
        let path = runs.join(file);
        if !required && !path.exists() {
            continue;
        }
        let output = read_run(&path)?;
        if output.setup != setup {
            return Err(Error::new(
                path.display(),
                "`setup` is not the setup this file stands for",
            ));
        }
        outputs.push(output);
        setups.push(setup);
    }
    Ok((outputs, setups))
}

/// Reads `denied.json` and `missing.json` onto the end of `outputs`; returns their indexes.
fn read_pair(
    runs: &Path,
    outputs: &mut Vec<ReviewOutput>,
) -> Result<Option<(usize, usize)>, Error> {
    let (denied, missing) = (runs.join("denied.json"), runs.join("missing.json"));
    match (denied.exists(), missing.exists()) {
        (false, false) => Ok(None),
        (true, true) => {
            let at = outputs.len();
            outputs.push(read_run(&denied)?);
            outputs.push(read_run(&missing)?);
            Ok(Some((at, at + 1)))
        }
        _ => Err(Error::new(
            runs.display(),
            "`denied.json` and `missing.json` must come together",
        )),
    }
}

fn read_run(path: &Path) -> Result<ReviewOutput, Error> {
    let text = std::fs::read_to_string(path).map_err(|err| Error::new(path.display(), err))?;
    ReviewOutput::parse(&text).map_err(|reason| Error::new(path.display(), reason))
}
