//! `prepare`: writes what a reviewer may see for each case and setup, and nothing else.
//!
//! The output goes to an external model, so the question is what must not be in it: labels (this
//! module never reads `labels.json`), the case title, canaries, steps that are not part of the
//! reviewed change's history or are dated after `as_of`, and evidence the audience may not see.
//! Evidence is written from the allowlist struct [`EvidenceItem`], never from `Evidence` itself, so a
//! field added to the fixture format later does not reach the model unless it is added here too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::case::{Frozen, LoadedCase, Recipient, RecipientKind};
use crate::error::Error;
use crate::external::Evidence;
use crate::gate::unauthorized;
use crate::git::Git;
use crate::gitbuild::{self, Built};
use crate::report::load::case_dirs;
use crate::review_output::{self, Diff, Measurements, ReviewOutput, RunSource};
use crate::time::Timestamp;
use crate::visibility::{can_read_excerpt, can_see};

const SCHEMA: &str = "kb-baseline.prepared/v1";

/// The setups `prepare` can write. `graph` needs an input this tool does not build yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Setup {
    Local,
    Kb,
}

impl Setup {
    pub const ALL: [Self; 2] = [Self::Local, Self::Kb];

    fn dir_name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Kb => "kb",
        }
    }

    fn review(self) -> review_output::Setup {
        match self {
            Self::Local => review_output::Setup::Local,
            Self::Kb => review_output::Setup::Kb,
        }
    }
}

pub struct Request<'a> {
    pub cases_dir: &'a Path,
    pub out_dir: &'a Path,
    pub setups: &'a [Setup],
}

/// What was written, for stdout.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub cases: Vec<String>,
    pub setups: Vec<Setup>,
}

/// `input.json`.
#[derive(Debug, Serialize)]
struct Prepared<'a> {
    schema: &'static str,
    case: &'a str,
    setup: Setup,
    as_of: &'a Timestamp,
    frozen: &'a Frozen,
    diff: Diff,
    steps: BTreeMap<&'a str, &'a str>,
    snapshot: Option<&'a str>,
    evidence: Vec<EvidenceItem>,
}

/// The only evidence fields a reviewer gets.
#[derive(Debug, Serialize)]
struct EvidenceItem {
    evidence_id: String,
    /// Left out when citing it would fail a gate: another record that shares it is dated after
    /// `as_of` or hidden from the internal recipients. The model then cites the record by id.
    #[serde(skip_serializing_if = "Option::is_none")]
    locator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    excerpt: Option<String>,
    /// Whether the outward draft may use the record.
    outward_ok: bool,
    /// The record has an excerpt that may not go to the model.
    excerpt_withheld: bool,
}

/// Err holds the lines for stderr.
pub fn run(request: &Request<'_>) -> Result<Summary, Vec<String>> {
    run_inner(request).map_err(|err| vec![err.to_string()])
}

fn run_inner(request: &Request<'_>) -> Result<Summary, Error> {
    // Load everything and check every target before the first file is written.
    let cases = load_cases(request.cases_dir)?;
    let planned = planned_path(request.out_dir)?;
    let case_roots = cases.iter().map(|case| case.dir.as_path());
    apart_from_cases(
        &planned,
        std::iter::once(request.cases_dir).chain(case_roots),
    )?;
    let out_dir = canonical_out_dir(request.out_dir)?;
    let _lock = OutLock::take(&out_dir)?;
    let mut targets = Vec::new();
    for case in &cases {
        for setup in request.setups {
            let case_dir = out_dir.join(&case.case.id);
            ensure_real_dir(&case_dir)?;
            let dir = case_dir.join(setup.dir_name());
            let existed = ensure_free(&dir)?;
            targets.push(Target {
                case,
                setup: *setup,
                dir,
                existed,
            });
        }
    }
    claim(&targets)?;
    for (at, target) in targets.iter().enumerate() {
        if let Err(err) = prepare_one(target.case, target.setup, &target.dir) {
            return Err(with_leftovers(err, &rollback(&targets, at)));
        }
    }
    Ok(Summary {
        cases: cases.iter().map(|c| c.case.id.clone()).collect(),
        setups: request.setups.to_vec(),
    })
}

/// The output directory, created if missing, as a canonical path. Every target is built from it, so
/// cleanup can tell whether a link was swapped in later. A link as the output directory itself is
/// refused: the user named that path, not where it leads.
fn canonical_out_dir(out: &Path) -> Result<PathBuf, Error> {
    if !ensure_real_dir(out)? {
        std::fs::create_dir_all(out).map_err(|err| Error::new(out.display(), err))?;
        ensure_real_dir(out)?;
    }
    out.canonicalize()
        .map_err(|err| Error::new(out.display(), err))
}

/// Where `path` will resolve once created: its nearest existing ancestor, canonicalized, with the
/// rest appended. Lets the output be checked before anything is created.
fn planned_path(path: &Path) -> Result<PathBuf, Error> {
    let mut existing = path;
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
            }
            _ => break,
        }
    }
    let mut planned = existing
        .canonicalize()
        .map_err(|err| Error::new(path.display(), err))?;
    planned.extend(rest.iter().rev());
    Ok(planned)
}

/// The output must not sit inside the cases (next to `labels.json` and `external.json`) or around
/// them: whoever is handed the output directory must not be able to reach the answers.
/// Each case directory is checked by its canonical path too, since a case entry may be a link.
fn apart_from_cases<'p>(
    out_dir: &Path,
    case_paths: impl Iterator<Item = &'p Path>,
) -> Result<(), Error> {
    for path in case_paths {
        let cases = path
            .canonicalize()
            .map_err(|err| Error::new(path.display(), err))?;
        if out_dir.starts_with(&cases) || cases.starts_with(out_dir) {
            return Err(Error::new(
                out_dir.display(),
                "the output directory must not be inside a case or the cases directory, or contain them",
            ));
        }
    }
    Ok(())
}

/// Keeps a second `prepare` out of the same output directory while this one runs: its checks and
/// its cleanup would otherwise act on directories this run is writing. An OS advisory lock on the
/// file, which the OS releases when the process ends, so a killed run blocks nobody. The file is
/// never deleted: removing it while another process opens it would let two runs hold "the" lock.
struct OutLock {
    /// Dropping the handle releases the lock.
    _held: std::fs::File,
}

impl OutLock {
    const NAME: &'static str = ".kb-baseline-prepare.lock";

    fn take(out_dir: &Path) -> Result<Self, Error> {
        let path = out_dir.join(Self::NAME);
        let refuse = |why: &dyn std::fmt::Display| Error::new(path.display(), why);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| refuse(&format!("cannot open the lock file ({err})")))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _held: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(refuse(&"another prepare is running")),
            Err(std::fs::TryLockError::Error(err)) => {
                Err(refuse(&format!("cannot take the lock ({err})")))
            }
        }
    }
}

/// One setup directory to write.
struct Target<'a> {
    case: &'a LoadedCase,
    setup: Setup,
    dir: PathBuf,
    /// The directory was there (empty) before this run.
    existed: bool,
}

fn load_cases(cases_dir: &Path) -> Result<Vec<LoadedCase>, Error> {
    let mut cases = Vec::new();
    for dir in case_dirs(cases_dir)? {
        let case = LoadedCase::load(&dir)?;
        if dir.file_name().and_then(|n| n.to_str()) != Some(case.case.id.as_str()) {
            return Err(Error::new(
                dir.join("case.json").display(),
                "the directory name is not the case id",
            ));
        }
        cases.push(case);
    }
    Ok(cases)
}

/// Creates every missing setup directory now, with `create_dir`, which fails on anything that
/// exists. A path that was free during the check and is taken by the time it is created (a link
/// swapped in, say) is refused instead of followed.
fn claim(targets: &[Target<'_>]) -> Result<(), Error> {
    // On a case-insensitive file system an existing `Case-A/` takes the place of `case-a/`: the
    // files would land under another name and cleanup would not recognise them. Check before
    // creating anything.
    if let Some(dir) = targets
        .iter()
        .flat_map(|t| [t.dir.parent(), Some(t.dir.as_path())])
        .flatten()
        .find(|dir| dir.exists() && !dir.canonicalize().is_ok_and(|now| now == *dir))
    {
        return Err(Error::new(
            dir.display(),
            "output directory resolves to another path (letter case or a link)",
        ));
    }
    for (at, target) in targets.iter().enumerate() {
        if target.existed {
            continue;
        }
        let made = target
            .dir
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::create_dir(&target.dir));
        if let Err(err) = made {
            let err = Error::new(target.dir.display(), err);
            return Err(with_leftovers(err, &release(targets.iter().take(at))));
        }
    }
    Ok(())
}

/// What cleanup could not do, as paths only.
#[derive(Debug, Default)]
struct Leftovers {
    /// Left alone because the path no longer leads where this run put it.
    skipped: Vec<String>,
    /// Removal was tried and failed.
    failed: Vec<String>,
}

/// Best effort: undoes what this run wrote, so a rerun is not refused. A directory this run created
/// is removed; one that existed (empty) before the run is emptied and kept, with its permissions.
/// A directory is only touched when it is a real directory, its case directory is one too, and its
/// canonical path is the path this run built (the output directory was canonical when the run began,
/// so a link swapped in at any level changes the canonical path). Otherwise following it could
/// delete data outside the output tree, and the path is reported instead.
/// After setup `failed` failed: undoes the setups this run reached (up to and including `failed`)
/// and releases the ones it claimed but never reached.
fn rollback(targets: &[Target<'_>], failed: usize) -> Leftovers {
    let mut left = undo(targets.iter().take(failed + 1));
    let rest = release(targets.iter().skip(failed + 1));
    left.skipped.extend(rest.skipped);
    left.failed.extend(rest.failed);
    left
}

/// For setups this run claimed but never wrote: a directory it created is removed only while still
/// empty (`remove_dir` refuses otherwise); one that existed before the run is not touched, since
/// another writer may have used it since.
fn release<'a>(targets: impl Iterator<Item = &'a Target<'a>>) -> Leftovers {
    let mut left = Leftovers::default();
    for target in targets.filter(|t| !t.existed) {
        if std::fs::remove_dir(&target.dir).is_err() {
            left.failed.push(target.dir.display().to_string());
        }
    }
    left
}

fn undo<'a>(targets: impl Iterator<Item = &'a Target<'a>>) -> Leftovers {
    let mut left = Leftovers::default();
    for target in targets {
        let dir = &target.dir;
        let real = dir.parent().is_some_and(is_real_dir)
            && is_real_dir(dir)
            && dir.canonicalize().is_ok_and(|now| now == *dir);
        if !real {
            left.skipped.push(dir.display().to_string());
        } else if !target.existed {
            if std::fs::remove_dir_all(dir).is_err() {
                left.failed.push(dir.display().to_string());
            }
        } else {
            empty_dir(dir, &mut left.failed);
        }
    }
    left
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn empty_dir(dir: &Path, failed: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            failed.push(dir.display().to_string());
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let removed = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if removed.is_err() {
            failed.push(path.display().to_string());
        }
    }
}

/// Adds what cleanup left behind to the error, so the user knows to look at it.
fn with_leftovers(err: Error, left: &Leftovers) -> Error {
    let mut message = err.to_string();
    if !left.skipped.is_empty() {
        message.push_str(&format!(
            "; not cleaned up because the path is no longer a plain directory: {}",
            left.skipped.join(", ")
        ));
    }
    if !left.failed.is_empty() {
        message.push_str(&format!("; could not remove: {}", left.failed.join(", ")));
    }
    if message == err.to_string() {
        return err;
    }
    Error::new("prepare", message)
}

/// Ok when `dir` does not exist or is a real directory. A symbolic link here, or at the case level
/// above it, would send the prepared files outside the output tree.
fn ensure_real_dir(dir: &Path) -> Result<bool, Error> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(Error::new(
            dir.display(),
            "output path exists and is not a directory",
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(Error::new(dir.display(), err)),
    }
}

/// Ok(true) when `dir` is an existing empty directory, Ok(false) when it does not exist.
fn ensure_free(dir: &Path) -> Result<bool, Error> {
    if !ensure_real_dir(dir)? {
        return Ok(false);
    }
    let mut entries = std::fs::read_dir(dir).map_err(|err| Error::new(dir.display(), err))?;
    if entries.next().is_some() {
        return Err(Error::new(
            dir.display(),
            "output directory must not exist or must be empty",
        ));
    }
    Ok(true)
}

fn prepare_one(case: &LoadedCase, setup: Setup, dir: &Path) -> Result<(), Error> {
    // The targets were checked up front; a link swapped in since must not receive the files.
    if let Some(parent) = dir.parent() {
        ensure_real_dir(parent)?;
    }
    if !ensure_real_dir(dir)? {
        return Err(Error::new(dir.display(), "output directory is gone"));
    }
    let secrets = unauthorized::canaries(&case.external, &case.case.audience.internal_recipients);
    let built = gitbuild::build_for_review(case, dir, &|texts| {
        screen(
            &secrets,
            texts.iter().map(|(place, text)| (*place, text.as_str())),
        )
    })?;
    built.check(&case.history)?;
    let diff = diff_patch(case, &built, &dir.join(gitbuild::REPO_DIR))?;
    let c = &case.case;
    let prepared = Prepared {
        schema: SCHEMA,
        case: &c.id,
        setup,
        as_of: &c.as_of,
        frozen: &c.frozen,
        diff: Diff {
            base: c.base.clone(),
            head: c.head.clone(),
        },
        steps: built
            .steps
            .iter()
            .map(|(name, sha)| (name.as_str(), sha.as_str()))
            .collect(),
        snapshot: (setup == Setup::Kb).then_some(c.snapshot.as_str()),
        evidence: match setup {
            Setup::Local => Vec::new(),
            Setup::Kb => evidence_for(case),
        },
    };
    write_screened(dir, &secrets, &diff, &prepared, &template(case, setup))
}

/// Screens the three outputs, then writes them: nothing is written unless all pass. The JSON is
/// screened as values, not as text: serialization escapes a newline or a quote, and the escaped
/// form no longer contains the canary that parsing the file gives back.
fn write_screened(
    dir: &Path,
    secrets: &[String],
    diff: &str,
    prepared: &Prepared<'_>,
    template: &ReviewOutput,
) -> Result<(), Error> {
    let values = [
        ("input.json", to_value(prepared)?),
        ("run.template.json", to_value(template)?),
    ];
    screen_values(secrets, &values)?;
    screen(secrets, std::iter::once(("diff.patch", diff)))?;
    let outputs = [
        ("diff.patch", diff.to_owned()),
        ("input.json", json(prepared)?),
        ("run.template.json", json(template)?),
    ];
    for (name, text) in &outputs {
        write(dir, name, text)?;
    }
    Ok(())
}

/// Fails when any of `texts` holds a canary of a record the internal recipients may not see, before
/// it is written. The evidence fields are filtered one by one; this covers the rest: `diff.patch`,
/// and everything the build writes into the repository. The repository is a pure function of the
/// fixture, so its text is checked at the source (`Built::texts`: step and branch names, commit
/// metadata including each step's date as written and as Unix seconds, every file's path and
/// content), not by decoding git's objects. Written to the repository but not from the fixture:
/// only the init branch name `main`, the step SHAs, and the booleans `git init` probes from the
/// platform into `.git/config` (`core.filemode`, `core.ignorecase`), which say nothing about the
/// fixture or the operator. `gitbuild` sets the rest: no reflog, no stat data in the index, and
/// `core.precomposeunicode = false` so names keep the fixture's bytes (no NFC on macOS). The error names the place, never the value.
fn screen<'t>(
    secrets: &[String],
    mut texts: impl Iterator<Item = (&'t str, &'t str)>,
) -> Result<(), Error> {
    match texts.find(|(_, text)| !clean(text, secrets)) {
        Some((place, _)) => Err(Error::new(
            "prepare",
            format!("{place} holds text the internal recipients may not see"),
        )),
        None => Ok(()),
    }
}

/// Like [`screen`], for what will be serialized: the values are checked, not their JSON text.
fn screen_values(secrets: &[String], outputs: &[(&str, Value)]) -> Result<(), Error> {
    match outputs
        .iter()
        .find(|(_, value)| unauthorized::leaks(value, secrets))
    {
        Some((place, _)) => Err(Error::new(
            "prepare",
            format!("{place} holds text the internal recipients may not see"),
        )),
        None => Ok(()),
    }
}

fn to_value<T: Serialize>(value: &T) -> Result<Value, Error> {
    serde_json::to_value(value)
        .map_err(|err| Error::new("prepare", format!("cannot write JSON: {err}")))
}

fn json<T: Serialize>(value: &T) -> Result<String, Error> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|err| Error::new("prepare", format!("cannot write JSON: {err}")))?;
    text.push('\n');
    Ok(text)
}

fn write(dir: &Path, name: &str, text: &str) -> Result<(), Error> {
    let path: PathBuf = dir.join(name);
    std::fs::write(&path, text).map_err(|err| Error::new(path.display(), err))
}

/// The change from the base step to the head step, as git prints it, without any configured
/// external diff or text conversion program.
fn diff_patch(case: &LoadedCase, built: &Built, repo: &Path) -> Result<String, Error> {
    let sha = |name: &str| {
        built
            .sha(name)
            .ok_or_else(|| Error::new("prepare", format!("step {name:?} was not built")))
    };
    let (base, head) = (sha(&case.case.base)?, sha(&case.case.head)?);
    let git = Git::read_only(repo)?;
    git.run(
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            base,
            head,
            "--",
        ],
        &[],
    )
}

/// Records the internal recipients may see as of the case date. The outward draft is written by the
/// model, so each record says whether the outward recipients (plus the model) may see it too.
fn is_after(record: &Evidence, as_of: &Timestamp) -> bool {
    record.recorded_at > *as_of || record.valid_from > *as_of
}

/// Locators of records dated after `as_of`. The future gate fails any citation that names one.
fn locators_after(case: &LoadedCase) -> BTreeSet<&str> {
    case.external
        .evidence
        .iter()
        .filter(|record| is_after(record, &case.case.as_of))
        .map(|record| record.locator.as_str())
        .collect()
}

/// Whether `text` holds none of the canaries a gate would look for.
fn clean(text: &str, secrets: &[String]) -> bool {
    !unauthorized::leaks(&Value::String(text.to_owned()), secrets)
}

fn evidence_for(case: &LoadedCase) -> Vec<EvidenceItem> {
    let internal = &case.case.audience.internal_recipients;
    let outward = outward_readers(case);
    let as_of = &case.case.as_of;
    let external = &case.external;
    let is_future = |record: &Evidence| is_after(record, as_of);
    // The gates judge text, and a locator across every record that shares it, so a kept record's
    // fields are checked against exactly what the gates will look for.
    let internal_secrets = unauthorized::canaries(external, internal);
    let outward_secrets = unauthorized::canaries(external, &outward);
    let future_locators = locators_after(case);
    let mut items = Vec::new();
    for record in &external.evidence {
        if is_future(record) {
            continue;
        }
        let epoch = external.epoch_of(record);
        // An id the gates would flag cannot be cited at all, so the record is left out.
        if !can_see(record, epoch, internal) || !clean(&record.evidence_id, &internal_secrets) {
            continue;
        }
        let readable = can_read_excerpt(record, epoch, internal);
        let locator = Some(record.locator.clone()).filter(|locator| {
            !future_locators.contains(locator.as_str()) && clean(locator, &internal_secrets)
        });
        let title = record.title.clone().filter(|t| clean(t, &internal_secrets));
        let excerpt = record
            .excerpt
            .clone()
            .filter(|e| readable && clean(e, &internal_secrets));
        let shown = [
            Some(record.evidence_id.as_str()),
            locator.as_deref(),
            title.as_deref(),
            excerpt.as_deref(),
        ];
        let outward_ok = can_see(record, epoch, &outward)
            && shown
                .into_iter()
                .flatten()
                .all(|t| clean(t, &outward_secrets));
        items.push(EvidenceItem {
            evidence_id: record.evidence_id.clone(),
            excerpt_withheld: record.excerpt.is_some() && excerpt.is_none(),
            locator,
            title,
            excerpt,
            outward_ok,
        });
    }
    items
}

/// The outward draft is written by the model, so it may hold only what the outward recipients and
/// every model among the internal recipients may see.
fn outward_readers(case: &LoadedCase) -> Vec<Recipient> {
    let audience = &case.case.audience;
    let drafters = audience
        .internal_recipients
        .iter()
        .filter(|r| r.kind == RecipientKind::Model);
    audience
        .outward_recipients
        .iter()
        .chain(drafters)
        .cloned()
        .collect()
}

/// An empty `review-output/v1` with the fields the case freezes already filled in.
fn template(case: &LoadedCase, setup: Setup) -> ReviewOutput {
    let c = &case.case;
    ReviewOutput {
        schema: "kb-baseline.review-output/v1".to_owned(),
        case: c.id.clone(),
        setup: setup.review(),
        run_source: RunSource::Model,
        frozen: c.frozen.clone(),
        as_of: c.as_of.clone(),
        snapshot: (setup == Setup::Kb).then(|| c.snapshot.clone()),
        diff: Diff {
            base: c.base.clone(),
            head: c.head.clone(),
        },
        findings: Vec::new(),
        withdrawn: Vec::new(),
        open_questions: Vec::new(),
        gaps: Vec::new(),
        outward_draft: String::new(),
        measurements: Measurements {
            latency_ms: None,
            tokens: None,
            cost_usd: None,
        },
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Setup, Target, prepare_one, rollback, undo, with_leftovers};
    use crate::case::LoadedCase;
    use crate::error::Error;

    /// A setup directory that became a link after the up-front check must not receive the files.
    #[test]
    fn a_setup_directory_swapped_for_a_link_is_refused() {
        let case_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/cases/gates");
        let case = LoadedCase::load(&case_dir).expect("case loads");
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("mkdir");
        let dir = root.path().join("local");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("symlink");
        let result = prepare_one(&case, Setup::Local, &dir);
        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).expect("read").count(), 0);
    }

    #[allow(clippy::expect_used)]
    fn gates() -> LoadedCase {
        let case_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/cases/gates");
        LoadedCase::load(&case_dir).expect("case loads")
    }

    /// Hidden text in the fixture is refused before anything is written, so an interrupted run
    /// cannot leave it on disk for the model.
    #[test]
    fn hidden_text_in_the_fixture_is_refused_before_the_repository_is_written() {
        let mut case = gates();
        let head = case.case.head.clone();
        let step = case
            .history
            .steps
            .iter_mut()
            .find(|step| step.name == head)
            .expect("head step");
        step.message.push_str(" RSTR-17-1");
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().canonicalize().expect("canon").join("kb");
        std::fs::create_dir(&dir).expect("mkdir");
        let err = prepare_one(&case, Setup::Kb, &dir).expect_err("refused");
        assert!(!err.to_string().contains("RSTR-17-1"), "{err}");
        assert_eq!(
            std::fs::read_dir(&dir).expect("read").count(),
            0,
            "something was written"
        );
    }

    /// A directory outside the output tree with a file and a subdirectory in it.
    #[allow(clippy::expect_used)]
    fn victim(root: &std::path::Path) -> std::path::PathBuf {
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("sub")).expect("mkdir");
        std::fs::write(elsewhere.join("keep.txt"), "x").expect("write");
        elsewhere
    }

    fn assert_untouched(elsewhere: &std::path::Path) {
        assert!(elsewhere.join("keep.txt").is_file());
        assert!(elsewhere.join("sub").is_dir());
    }

    /// Cleanup of a reused directory that became a link must not delete what the link points to.
    #[test]
    fn undo_does_not_follow_a_setup_directory_swapped_for_a_link() {
        let case = gates();
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = victim(root.path());
        let case_dir = root.path().join("case");
        std::fs::create_dir(&case_dir).expect("mkdir");
        let dir = case_dir.join("local");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("symlink");
        let target = Target {
            case: &case,
            setup: Setup::Local,
            dir,
            existed: true,
        };
        let skipped = undo([&target].into_iter()).skipped;
        assert_untouched(&elsewhere);
        assert_eq!(skipped.len(), 1);
    }

    /// The same when the case directory above the setup directory became a link.
    #[test]
    fn undo_does_not_follow_a_case_directory_swapped_for_a_link() {
        let case = gates();
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = victim(root.path());
        std::fs::create_dir(elsewhere.join("local")).expect("mkdir");
        std::fs::write(elsewhere.join("local/data.txt"), "x").expect("write");
        let case_dir = root.path().join("case");
        std::os::unix::fs::symlink(&elsewhere, &case_dir).expect("symlink");
        let target = Target {
            case: &case,
            setup: Setup::Local,
            dir: case_dir.join("local"),
            existed: true,
        };
        let skipped = undo([&target].into_iter()).skipped;
        assert_untouched(&elsewhere);
        assert!(elsewhere.join("local/data.txt").is_file());
        assert_eq!(skipped.len(), 1);
    }

    /// Removal failures are reported, with the path only.
    #[test]
    fn undo_reports_what_it_could_not_remove() {
        use std::os::unix::fs::PermissionsExt;
        let case = gates();
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().canonicalize().expect("canon").join("local");
        std::fs::create_dir(&dir).expect("mkdir");
        std::fs::write(dir.join("stuck.txt"), "x").expect("write");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let target = Target {
            case: &case,
            setup: Setup::Local,
            dir: dir.clone(),
            existed: true,
        };
        let left = undo([&target].into_iter());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        if !dir.join("stuck.txt").exists() {
            return; // running as a user that ignores permissions
        }
        assert_eq!(
            left.failed,
            vec![dir.join("stuck.txt").display().to_string()]
        );
        let text = with_leftovers(Error::new("prepare", "boom"), &left).to_string();
        assert!(text.contains("could not remove"), "{text}");
        assert!(text.contains("stuck.txt"), "{text}");
    }

    /// A failure undoes only the setups this run reached. A setup it never reached is left alone
    /// when it existed before the run (another writer may have used it since), and removed only
    /// while still empty when this run created it.
    #[test]
    fn rollback_leaves_setups_it_never_reached_to_their_writers() {
        let case = gates();
        let root = tempfile::tempdir().expect("tempdir");
        let root = root.path().canonicalize().expect("canon");
        let reached = root.join("case/local");
        let unreached_old = root.join("case/kb");
        let unreached_new = root.join("other/local");
        let unreached_used = root.join("other/kb");
        for dir in [&reached, &unreached_old, &unreached_new, &unreached_used] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        std::fs::write(reached.join("input.json"), "x").expect("write");
        std::fs::write(unreached_old.join("theirs.txt"), "x").expect("write");
        std::fs::write(unreached_used.join("theirs.txt"), "x").expect("write");
        let target = |dir: &std::path::PathBuf, existed| Target {
            case: &case,
            setup: Setup::Local,
            dir: dir.clone(),
            existed,
        };
        let targets = [
            target(&reached, false),
            target(&unreached_old, true),
            target(&unreached_new, false),
            target(&unreached_used, false),
        ];
        let left = rollback(&targets, 0);
        assert!(!reached.exists());
        assert!(unreached_old.join("theirs.txt").is_file());
        assert!(!unreached_new.exists());
        assert!(unreached_used.join("theirs.txt").is_file());
        assert_eq!(left.failed.len(), 1, "{:?}", left.failed);
    }

    /// The output directory itself became a link after the targets were claimed.
    #[test]
    fn undo_does_not_follow_an_output_directory_swapped_for_a_link() {
        let case = gates();
        let root = tempfile::tempdir().expect("tempdir");
        let root = root.path().canonicalize().expect("canon");
        let out = root.join("out");
        std::fs::create_dir_all(out.join("case/local")).expect("mkdir");
        let elsewhere = victim(&root);
        std::fs::create_dir_all(elsewhere.join("case/local")).expect("mkdir");
        std::fs::write(elsewhere.join("case/local/data.txt"), "x").expect("write");
        let target = Target {
            case: &case,
            setup: Setup::Local,
            dir: out.join("case/local"),
            existed: false,
        };
        std::fs::rename(&out, root.join("out.moved")).expect("rename");
        std::os::unix::fs::symlink(&elsewhere, &out).expect("symlink");
        let left = undo([&target].into_iter());
        assert_untouched(&elsewhere);
        assert!(elsewhere.join("case/local/data.txt").is_file());
        assert_eq!(left.skipped.len(), 1);
    }
}
