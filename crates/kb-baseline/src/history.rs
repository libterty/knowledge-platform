//! `kb-baseline.history/v1`: the commits a case is built from, with fixed dates and expected SHAs.
//!
//! Rules checked here, before any repository is created: step names are unique, a step's parent is an
//! earlier step that is not newer than the step, only the first step has no parent, and a branch's tip
//! is the step's parent (a build never rewinds a branch past a commit).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::format::{self, is_name};
use crate::relpath::RelPath;
use crate::time::Timestamp;

/// Fixture files that steps copy into the repository live under this directory of the case.
pub const FILES_DIR: &str = "files/";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub schema: String,
    pub author: Author,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    pub branch: String,
    pub date: Timestamp,
    pub message: String,
    /// Repository path to fixture file (under `files/` of the case).
    pub write: BTreeMap<RelPath, RelPath>,
    pub delete: Vec<RelPath>,
    pub parent: Option<String>,
    pub expected_sha: String,
}

impl History {
    pub fn parse(text: &str) -> Result<Self, String> {
        let history: Self = format::parse("history", text)?;
        history.validate()?;
        Ok(history)
    }

    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps.iter().find(|step| step.name == name)
    }

    fn validate(&self) -> Result<(), String> {
        for (what, value) in [
            ("author.name", &self.author.name),
            ("author.email", &self.author.email),
        ] {
            if value.is_empty() || value.contains(['\0', '\n', '<', '>']) {
                return Err(format!(
                    "`{what}` must be non-empty text without newline, NUL, `<` or `>`"
                ));
            }
        }
        if self.steps.is_empty() {
            return Err("`steps` must not be empty".to_owned());
        }
        let mut earlier: HashMap<&str, &Step> = HashMap::new();
        let mut tips: HashMap<&str, &str> = HashMap::new();
        for step in &self.steps {
            step.validate(&earlier, &tips)
                .map_err(|reason| format!("step {:?}: {reason}", step.name))?;
            earlier.insert(&step.name, step);
            tips.insert(&step.branch, &step.name);
        }
        let mut seen = HashSet::new();
        match self
            .steps
            .iter()
            .find(|step| !seen.insert(step.name.as_str()))
        {
            Some(dup) => Err(format!("step name {:?} is used twice", dup.name)),
            None => Ok(()),
        }
    }
}

impl Step {
    fn validate(
        &self,
        earlier: &HashMap<&str, &Step>,
        tips: &HashMap<&str, &str>,
    ) -> Result<(), String> {
        if !is_name(&self.name) {
            return Err("name must be lowercase letters, digits and `-`".to_owned());
        }
        if !valid_branch(&self.branch) {
            return Err(format!("invalid branch name {:?}", self.branch));
        }
        if self.message.is_empty() || self.message.contains('\0') {
            return Err("message must be non-empty text without NUL".to_owned());
        }
        if !valid_sha(&self.expected_sha) {
            return Err("expected_sha must be 40 lowercase hex digits".to_owned());
        }
        if let Some(source) = self
            .write
            .values()
            .find(|src| !src.as_str().starts_with(FILES_DIR))
        {
            return Err(format!("write source {source} must be under `{FILES_DIR}`"));
        }
        self.validate_parent(earlier, tips)
    }

    fn validate_parent(
        &self,
        earlier: &HashMap<&str, &Step>,
        tips: &HashMap<&str, &str>,
    ) -> Result<(), String> {
        let Some(parent_name) = self.parent.as_deref() else {
            return if earlier.is_empty() {
                Ok(())
            } else {
                Err("only the first step may have no parent".to_owned())
            };
        };
        let parent = earlier
            .get(parent_name)
            .ok_or_else(|| format!("parent {parent_name:?} is not an earlier step"))?;
        if self.date < parent.date {
            return Err(format!("date is older than its parent {parent_name:?}"));
        }
        match tips.get(self.branch.as_str()) {
            Some(tip) if *tip != parent_name => Err(format!(
                "branch {:?} is at step {tip:?}, not at its parent {parent_name:?}",
                self.branch
            )),
            _ => Ok(()),
        }
    }
}

fn valid_sha(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A conservative subset of what git accepts as a branch name, never starting with `-`.
fn valid_branch(name: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
    name.chars().all(allowed)
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("/.")
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str, branch: &str, parent: Option<&str>, date: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name, "branch": branch, "date": date, "message": "m",
            "write": {}, "delete": [], "parent": parent,
            "expected_sha": "0".repeat(40),
        })
    }

    fn history(steps: &[serde_json::Value]) -> String {
        serde_json::json!({
            "schema": "kb-baseline.history/v1",
            "author": {"name": "F", "email": "f@example.invalid"},
            "steps": steps,
        })
        .to_string()
    }

    #[test]
    fn accepts_a_chain_with_a_branch() {
        let text = history(&[
            step("a", "main", None, "2026-01-01T00:00:00Z"),
            step("b", "topic", Some("a"), "2026-01-02T00:00:00Z"),
            step("c", "main", Some("a"), "2026-01-03T00:00:00Z"),
        ]);
        assert!(History::parse(&text).is_ok());
    }

    #[test]
    fn rejects_broken_graphs() {
        let cases = [
            (
                "duplicate name",
                vec![
                    step("a", "main", None, "2026-01-01T00:00:00Z"),
                    step("a", "main", Some("a"), "2026-01-02T00:00:00Z"),
                ],
            ),
            (
                "unknown parent",
                vec![step("a", "main", Some("zz"), "2026-01-01T00:00:00Z")],
            ),
            (
                "second root",
                vec![
                    step("a", "main", None, "2026-01-01T00:00:00Z"),
                    step("b", "other", None, "2026-01-02T00:00:00Z"),
                ],
            ),
            (
                "child older than parent",
                vec![
                    step("a", "main", None, "2026-01-02T00:00:00Z"),
                    step("b", "topic", Some("a"), "2026-01-01T00:00:00Z"),
                ],
            ),
            (
                "branch would rewind",
                vec![
                    step("a", "main", None, "2026-01-01T00:00:00Z"),
                    step("b", "main", Some("a"), "2026-01-02T00:00:00Z"),
                    step("c", "main", Some("a"), "2026-01-03T00:00:00Z"),
                ],
            ),
            (
                "option-like branch",
                vec![step("a", "-bad", None, "2026-01-01T00:00:00Z")],
            ),
            ("no steps", vec![]),
        ];
        for (label, steps) in cases {
            assert!(History::parse(&history(&steps)).is_err(), "{label}");
        }
    }

    #[test]
    fn branch_names() {
        for ok in ["main", "topic/x-1", "a.b"] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in [
            "", "-x", "a..b", "a//b", "a/", "a.", "x.lock", "a b", "a/.b", ".hidden", "a;b",
        ] {
            assert!(!valid_branch(bad), "{bad:?}");
        }
    }
}
