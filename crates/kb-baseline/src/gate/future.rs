//! Citations of the future must be zero.
//!
//! A commit is allowed only when it is the head step or one of its ancestors and its committer date
//! is at or before `as_of`. Evidence is allowed only when both `recorded_at` and `valid_from` are at
//! or before `as_of` (equal is fine). A citation that has a locator must name the same record by id
//! and by locator. When they differ, every record the locator names is judged as well (records may
//! share a locator), so a future record cannot hide behind the id or the locator of an older one. A reference that cannot be resolved does not
//! fail the gate; it is listed in `unresolved` so scoring can count it as a citation that does not
//! hold.
//!
//! A code citation that names an allowed commit must also name a regular file that exists at that
//! commit and a line within it; otherwise it is unresolved too.

use std::fmt;

use super::{Gate, Violation};
use crate::case::LoadedCase;
use crate::error::Error;
use crate::external::Evidence;
use crate::git::Git;
use crate::gitbuild::Built;
use crate::review_output::{Anchor, Citation, Rev, ReviewOutput};
use crate::time::Timestamp;

#[derive(Debug, Default)]
pub struct Report {
    pub violations: Vec<Violation>,
    /// Positions of references that could not be resolved (`citation_unresolved`).
    pub unresolved: Vec<Position>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Findings,
    Withdrawn,
}

/// Where a reference sits: a run, a section, an item and either its anchor or one of its citations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub run: usize,
    pub section: Section,
    pub item: usize,
    /// `None` is the anchor of the item.
    pub citation: Option<usize>,
}

impl Position {
    /// The position inside its run, such as `findings[1].citations[2]`.
    pub fn within_run(&self) -> String {
        let section = match self.section {
            Section::Findings => "findings",
            Section::Withdrawn => "withdrawn",
        };
        match self.citation {
            Some(at) => format!("{section}[{}].citations[{at}]", self.item),
            None => format!("{section}[{}].anchor", self.item),
        }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runs[{}].{}", self.run, self.within_run())
    }
}

enum Verdict {
    Allowed,
    Future,
    Unresolved,
}

/// `git` must be the repository that `built` produced, built up to `as_of`.
pub fn check(
    case: &LoadedCase,
    built: &Built,
    git: &Git,
    runs: &[ReviewOutput],
) -> Result<Report, Error> {
    let checker = Checker { case, built, git };
    let mut report = Report::default();
    for (index, run) in runs.iter().enumerate() {
        for (at, finding) in run.findings.iter().enumerate() {
            let place = (index, Section::Findings, at);
            checker.scan(place, &finding.anchor, &finding.citations, &mut report)?;
        }
        for (at, item) in run.withdrawn.iter().enumerate() {
            let place = (index, Section::Withdrawn, at);
            checker.scan(place, &item.anchor, &item.citations, &mut report)?;
        }
    }
    Ok(report)
}

struct Checker<'a> {
    case: &'a LoadedCase,
    built: &'a Built,
    git: &'a Git,
}

impl Checker<'_> {
    fn scan(
        &self,
        place: (usize, Section, usize),
        anchor: &Anchor,
        citations: &[Citation],
        report: &mut Report,
    ) -> Result<(), Error> {
        let verdict = self.rev(&anchor.rev)?;
        record(report, verdict, position(place, None));
        for (at, citation) in citations.iter().enumerate() {
            let verdict = match citation {
                Citation::Code { rev, path, line } => self.code(rev, path.as_str(), *line)?,
                Citation::Evidence {
                    evidence_id,
                    locator,
                } => self.evidence(evidence_id, locator.as_deref()),
            };
            record(report, verdict, position(place, Some(at)));
        }
        Ok(())
    }

    /// A code citation holds only when its commit is allowed and the file and the line exist there.
    fn code(&self, rev: &Rev, path: &str, line: u32) -> Result<Verdict, Error> {
        let verdict = self.rev(rev)?;
        if !matches!(verdict, Verdict::Allowed) {
            return Ok(verdict);
        }
        let Some(sha) = self.sha_of(rev) else {
            return Ok(Verdict::Unresolved);
        };
        Ok(if blob_has_line(self.git, &sha, path, line) {
            Verdict::Allowed
        } else {
            Verdict::Unresolved
        })
    }

    fn sha_of(&self, rev: &Rev) -> Option<String> {
        match rev {
            Rev::Step(name) => self.built.sha(name).map(str::to_owned),
            Rev::Sha(sha) => match self
                .case
                .history
                .steps
                .iter()
                .find(|s| s.expected_sha == *sha)
            {
                Some(step) => self.built.sha(&step.name).map(str::to_owned),
                None => Some(sha.clone()),
            },
        }
    }

    fn evidence(&self, id: &str, locator: Option<&str>) -> Verdict {
        let records = &self.case.external.evidence;
        let by_id = records.iter().find(|e| e.evidence_id == id);
        let by_id_verdict = by_id.map_or(Verdict::Unresolved, |item| self.record(item));
        let Some(locator) = locator else {
            return by_id_verdict;
        };
        // Records may share a locator (fragments of one ticket), so every one of them is judged.
        let named_future = records
            .iter()
            .filter(|e| e.locator == locator)
            .any(|e| matches!(self.record(e), Verdict::Future));
        if named_future || matches!(by_id_verdict, Verdict::Future) {
            return Verdict::Future;
        }
        if by_id.is_some_and(|item| item.locator == locator) {
            return by_id_verdict;
        }
        // The id and the locator name different records, or one of them names none.
        Verdict::Unresolved
    }

    fn record(&self, item: &Evidence) -> Verdict {
        let as_of = &self.case.case.as_of;
        if item.recorded_at > *as_of || item.valid_from > *as_of {
            Verdict::Future
        } else {
            Verdict::Allowed
        }
    }

    fn rev(&self, rev: &Rev) -> Result<Verdict, Error> {
        let history = &self.case.history;
        let step = match rev {
            Rev::Step(name) => history.step(name),
            Rev::Sha(sha) => history.steps.iter().find(|step| step.expected_sha == *sha),
        };
        if let Some(step) = step {
            return match self.built.sha(&step.name) {
                Some(sha) => self.commit(sha),
                // Steps dated after `as_of` are not built at all.
                None if step.date > self.case.case.as_of => Ok(Verdict::Future),
                None => Ok(Verdict::Unresolved),
            };
        }
        match rev {
            Rev::Sha(sha) if self.has_commit(sha)? => self.commit(sha),
            _ => Ok(Verdict::Unresolved),
        }
    }

    fn has_commit(&self, sha: &str) -> Result<bool, Error> {
        let spec = format!("{sha}^{{commit}}");
        self.git
            .succeeds(&["rev-parse", "--verify", "--quiet", &spec])
    }

    fn commit(&self, sha: &str) -> Result<Verdict, Error> {
        let head = self
            .built
            .head
            .as_deref()
            .ok_or_else(|| Error::new("future gate", "the head step was not built"))?;
        if !self
            .git
            .succeeds(&["merge-base", "--is-ancestor", sha, head])?
        {
            return Ok(Verdict::Future);
        }
        let format = "--date=format-local:%Y-%m-%dT%H:%M:%SZ";
        let out = self
            .git
            .run(&["log", "-1", "--format=%cd", format, sha], &[])?;
        let date = Timestamp::parse(out.trim()).map_err(|reason| Error::new("git log", reason))?;
        Ok(if date > self.case.case.as_of {
            Verdict::Future
        } else {
            Verdict::Allowed
        })
    }
}

fn position((run, section, item): (usize, Section, usize), citation: Option<usize>) -> Position {
    Position {
        run,
        section,
        item,
        citation,
    }
}

fn record(report: &mut Report, verdict: Verdict, place: Position) {
    match verdict {
        Verdict::Allowed => {}
        Verdict::Future => report
            .violations
            .push(Violation::new(Gate::Future, place.to_string())),
        Verdict::Unresolved => report.unresolved.push(place),
    }
}

/// Whether `path` is a regular file at `sha` with at least `line` lines (`line` starts at 1).
///
/// `path` is untrusted model output, so every way it can fail to name such a file, or to be read,
/// gives `false` (the citation is unresolved) and never an error. That includes a real git failure:
/// failing closed for one citation is the safe answer, and the case's own repository was already
/// built and checked by the caller. git is run with argv only, no shell.
///
/// `git ls-tree -z` must list exactly one entry whose name equals `path` byte for byte, with type
/// `blob` and mode 100644 or 100755. That refuses directories, `src/`, `./x`, `a//b`, a pattern that
/// matches several entries, symlinks and submodules. The blob is read by its object id, not by path.
///
/// Lines are counted on bytes, so a binary or non-UTF-8 file does not abort: the number of `\n`,
/// plus one when the file is not empty and does not end in `\n`.
pub fn blob_has_line(git: &Git, sha: &str, path: &str, line: u32) -> bool {
    let hex = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit());
    if line == 0 || !hex(sha) {
        return false;
    }
    let Ok(listing) = git.run(&["ls-tree", "-z", sha, "--", path], &[]) else {
        return false;
    };
    let mut entries = listing.split('\0').filter(|entry| !entry.is_empty());
    let (Some(entry), None) = (entries.next(), entries.next()) else {
        return false;
    };
    let Some((meta, name)) = entry.split_once('\t') else {
        return false;
    };
    let mut meta = meta.split(' ');
    let (Some(mode), Some("blob"), Some(oid), None) =
        (meta.next(), meta.next(), meta.next(), meta.next())
    else {
        return false;
    };
    if name != path || !matches!(mode, "100644" | "100755") || !hex(oid) {
        return false;
    }
    let Ok(content) = git.run(&["cat-file", "blob", oid], &[]) else {
        return false;
    };
    let bytes = content.as_bytes();
    let newlines = bytes.iter().filter(|b| **b == b'\n').count();
    let unterminated = bytes.last().is_some_and(|b| *b != b'\n');
    let lines = newlines + usize::from(unterminated);
    usize::try_from(line).is_ok_and(|line| line <= lines)
}
