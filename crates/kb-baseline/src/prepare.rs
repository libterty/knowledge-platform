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
    let mut cases = Vec::new();
    for dir in case_dirs(request.cases_dir)? {
        let case = LoadedCase::load(&dir)?;
        if dir.file_name().and_then(|n| n.to_str()) != Some(case.case.id.as_str()) {
            return Err(Error::new(
                dir.join("case.json").display(),
                "the directory name is not the case id",
            ));
        }
        cases.push(case);
    }
    let mut targets = Vec::new();
    for case in &cases {
        for setup in request.setups {
            let case_dir = request.out_dir.join(&case.case.id);
            ensure_real_dir(&case_dir)?;
            let dir = case_dir.join(setup.dir_name());
            let existed = ensure_free(&dir)?;
            targets.push((case, *setup, dir, existed));
        }
    }
    for (at, (case, setup, dir, _)) in targets.iter().enumerate() {
        if let Err(err) = prepare_one(case, *setup, dir) {
            // Best effort: undo every setup this run wrote, so a rerun is not refused. A directory
            // that existed (empty) before the run is left empty, not removed.
            for (_, _, written, existed) in targets.iter().take(at + 1) {
                let _ = std::fs::remove_dir_all(written);
                if *existed {
                    let _ = std::fs::create_dir(written);
                }
            }
            return Err(err);
        }
    }
    Ok(Summary {
        cases: cases.iter().map(|c| c.case.id.clone()).collect(),
        setups: request.setups.to_vec(),
    })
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
    let built = gitbuild::build_for_review(case, dir)?;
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
    write(dir, "diff.patch", &diff)?;
    write(dir, "input.json", &json(&prepared)?)?;
    write(dir, "run.template.json", &json(&template(case, setup))?)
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
