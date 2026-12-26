//! `check`: builds the case's repository up to `as_of` and runs the four gates over review runs.

use std::path::{Path, PathBuf};

use crate::case::LoadedCase;
use crate::error::Error;
use crate::gate::future::Position;
use crate::gate::{Violation, denied_missing, frozen, future, unauthorized};
use crate::git::Git;
use crate::gitbuild;
use crate::review_output::ReviewOutput;

pub struct Request<'a> {
    pub case_dir: &'a Path,
    pub runs: &'a [PathBuf],
    /// A pair of outputs for one query: one where the record is denied, one where it does not exist.
    pub denied_missing: Option<(&'a Path, &'a Path)>,
}

#[derive(Debug)]
pub struct Passed {
    pub case: String,
    pub runs: usize,
    pub denied_missing_checked: bool,
    pub unresolved: Vec<String>,
}

/// What the four gates found over a set of runs.
#[derive(Debug, Default)]
pub struct Evaluation {
    pub violations: Vec<Violation>,
    /// References that could not be resolved, by position (`citation_unresolved`).
    pub unresolved: Vec<Position>,
}

/// Err holds the lines for stderr: one per failure, or a single line for an unusable input.
pub fn run(request: &Request<'_>) -> Result<Passed, Vec<String>> {
    let case = LoadedCase::load(request.case_dir).map_err(one)?;
    let mut outputs = Vec::new();
    for path in request.runs {
        outputs.push(read_run(path).map_err(one)?);
    }
    let pair = match request.denied_missing {
        Some((denied, missing)) => {
            let (denied_at, missing_at) = (outputs.len(), outputs.len() + 1);
            outputs.push(read_run(denied).map_err(one)?);
            outputs.push(read_run(missing).map_err(one)?);
            Some((denied_at, missing_at))
        }
        None => None,
    };
    let evaluation = evaluate(&case, &outputs, pair).map_err(one)?;
    if evaluation.violations.is_empty() {
        let (case, runs) = (case.case.id, outputs.len());
        let unresolved = evaluation.unresolved.iter().map(ToString::to_string);
        Ok(Passed {
            case,
            runs,
            denied_missing_checked: pair.is_some(),
            unresolved: unresolved.collect(),
        })
    } else {
        let lines = evaluation.violations.iter();
        Err(lines.map(|v| v.line(&case.case.id)).collect())
    }
}

/// Builds the case up to `as_of` and runs the four gates over `outputs`. `pair` holds the indexes of
/// the denied and the missing output of one query, when the caller has them.
pub fn evaluate(
    case: &LoadedCase,
    outputs: &[ReviewOutput],
    pair: Option<(usize, usize)>,
) -> Result<Evaluation, Error> {
    let mut failures = Vec::new();
    failures.extend(frozen::check(&case.case, outputs));
    failures.extend(unauthorized::check(case, outputs));
    // The repository lives in a temporary directory that is removed when `scratch` is dropped.
    let scratch = tempfile::tempdir().map_err(|err| Error::new("temporary directory", err))?;
    let out = scratch.path().join("out");
    let built = gitbuild::build(case, &out, Some(&case.case.as_of))?;
    built.check(&case.history)?;
    let git = Git::read_only(&out.join(gitbuild::REPO_DIR))?;
    let report = future::check(case, &built, &git, outputs)?;
    failures.extend(report.violations);
    let denied = pair.and_then(|(d, m)| Some((d, outputs.get(d)?, outputs.get(m)?)));
    if let Some((denied_at, denied, missing)) = denied {
        failures.extend(denied_missing::check(denied_at, denied, missing));
    }
    Ok(Evaluation {
        violations: failures,
        unresolved: report.unresolved,
    })
}

fn read_run(path: &Path) -> Result<ReviewOutput, Error> {
    let text = std::fs::read_to_string(path).map_err(|err| Error::new(path.display(), err))?;
    ReviewOutput::parse(&text).map_err(|reason| Error::new(path.display(), reason))
}

fn one(error: Error) -> Vec<String> {
    vec![error.to_string()]
}
