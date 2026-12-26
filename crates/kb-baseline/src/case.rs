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
        if case.title.is_empty() {
            return Err("`title` must not be empty".to_owned());
        }
        Ok(case)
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
                    "`{field}` names step {name:?}, which history.json does not have"
                ));
            }
        }
        let head_date = self.history.step(&self.case.head).map(|step| &step.date);
        match head_date {
            Some(date) if *date > self.case.as_of => Err(format!(
                "`head` is dated {date}, after `as_of` {}",
                self.case.as_of
            )),
            _ => Ok(()),
        }
    }
}

fn read<T>(dir: &Path, file: &str, parse: fn(&str) -> Result<T, String>) -> Result<T, Error> {
    let path = dir.join(file);
    let text = std::fs::read_to_string(&path).map_err(|err| Error::new(path.display(), err))?;
    parse(&text).map_err(|reason| Error::new(path.display(), reason))
}
