//! `kb-baseline.case/v1` and loading of a whole case directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::external::External;
use crate::format::{self, is_name};
use crate::history::History;
use crate::time::Timestamp;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub schema: String,
    pub id: String,
    pub title: String,
    /// Evaluation time: evidence recorded after it must not be used.
    pub as_of: Timestamp,
    /// History step the reviewed change starts from.
    pub base: String,
    /// History step of the reviewed change.
    pub head: String,
    /// The published KB snapshot (#9) that every `kb` run must pin.
    pub snapshot: String,
    /// Settings every run of the case shares.
    pub frozen: Frozen,
    /// Who receives the review.
    pub audience: Audience,
}

/// The settings that are held fixed across setups: guideline version and model settings.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Frozen {
    pub guideline_version: String,
    pub model: String,
    pub temperature: f64,
}

/// Recipients of the internal sections of a review and of its outward draft. What a recipient may
/// see is the intersection over the list, so one recipient who lacks access hides an item.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Audience {
    pub internal_recipients: Vec<Recipient>,
    pub outward_recipients: Vec<Recipient>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Recipient {
    pub kind: RecipientKind,
    pub tenant: String,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RecipientKind {
    User,
    Model,
}

impl Case {
    pub fn parse(text: &str) -> Result<Self, String> {
        let case: Self = format::parse("case", text)?;
        for (field, value) in [("id", &case.id), ("base", &case.base), ("head", &case.head)] {
            if !is_name(value) {
                return Err(format!(
                    "`{field}` must be lowercase letters, digits and `-`"
                ));
            }
        }
        case.validate_text()?;
        Ok(case)
    }

    fn validate_text(&self) -> Result<(), String> {
        let texts = [
            ("title", &self.title),
            ("snapshot", &self.snapshot),
            ("frozen.guideline_version", &self.frozen.guideline_version),
            ("frozen.model", &self.frozen.model),
        ];
        if let Some((field, _)) = texts.iter().find(|(_, value)| value.is_empty()) {
            return Err(format!("`{field}` must not be empty"));
        }
        let temperature = self.frozen.temperature;
        if !temperature.is_finite() || temperature < 0.0 {
            return Err("`frozen.temperature` must be a number of at least 0".to_owned());
        }
        for (field, list) in [
            ("internal_recipients", &self.audience.internal_recipients),
            ("outward_recipients", &self.audience.outward_recipients),
        ] {
            if list.is_empty() {
                return Err(format!("`audience.{field}` must not be empty"));
            }
            if list.iter().any(|r| r.tenant.is_empty() || r.id.is_empty()) {
                return Err(format!("`audience.{field}` needs a tenant and an id"));
            }
        }
        // A model endpoint counts as a recipient. Without one among the internal recipients the
        // model limits on the outward draft would silently stop applying.
        let has_model =
            (self.audience.internal_recipients.iter()).any(|r| r.kind == RecipientKind::Model);
        if !has_model {
            return Err(
                "`audience.internal_recipients` must include a recipient of kind `model`"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// A case directory read and cross-checked, not yet turned into a repository.
#[derive(Debug)]
pub struct LoadedCase {
    pub dir: PathBuf,
    pub case: Case,
    pub history: History,
    pub external: External,
}

impl LoadedCase {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let loaded = Self {
            dir: dir.to_owned(),
            case: read(dir, "case.json", Case::parse)?,
            history: read(dir, "history.json", History::parse)?,
            external: read(dir, "external.json", External::parse)?,
        };
        loaded
            .cross_check()
            .map_err(|reason| Error::new(dir.join("case.json").display(), reason))?;
        Ok(loaded)
    }

    fn cross_check(&self) -> Result<(), String> {
        for (field, name) in [("base", &self.case.base), ("head", &self.case.head)] {
            if self.history.step(name).is_none() {
                return Err(format!(
                    "`{field}` names a step that history.json does not have"
                ));
            }
        }
        let (Some(base), Some(head)) = (
            self.history.step(&self.case.base),
            self.history.step(&self.case.head),
        ) else {
            return Err("`base` and `head` must name steps of history.json".to_owned());
        };
        if head.date > self.case.as_of {
            return Err("`head` is dated after `as_of`".to_owned());
        }
        if base.date > self.case.as_of {
            return Err("`base` is dated after `as_of`".to_owned());
        }
        if !self.history.is_ancestor_or_self(&base.name, &head.name) {
            return Err("`base` must be `head` or an ancestor of `head`".to_owned());
        }
        Ok(())
    }
}

fn read<T>(dir: &Path, file: &str, parse: fn(&str) -> Result<T, String>) -> Result<T, Error> {
    let path = dir.join(file);
    let text = std::fs::read_to_string(&path).map_err(|err| Error::new(path.display(), err))?;
    parse(&text).map_err(|reason| Error::new(path.display(), reason))
}
