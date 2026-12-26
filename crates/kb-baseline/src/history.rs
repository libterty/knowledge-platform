//! `kb-baseline.history/v1`: the commits a case is built from, with fixed dates and expected SHAs.
//!
//! Rules checked here, before any repository is created: step names are unique, a step's parent is an
//! earlier step that is not newer than the step, only the first step has no parent, and a branch's tip
//! is the step's parent (a build never rewinds a branch past a commit), and no two paths of the whole
//! history differ only in case (nor do two fixture sources).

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
    /// Required in the file (the schema says so); `null` for the root step.
    #[serde(deserialize_with = "Option::deserialize")]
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

    /// Whether `ancestor` is `step` or lies on its chain of parents.
    pub fn is_ancestor_or_self(&self, ancestor: &str, step: &str) -> bool {
        let mut current = self.step(step);
        // Parents are earlier steps (see `validate`), so the walk ends; the bound is only a guard.
        for _ in 0..=self.steps.len() {
            let Some(found) = current else {
                return false;
            };
            if found.name == ancestor {
                return true;
            }
            current = found.parent.as_deref().and_then(|name| self.step(name));
        }
        false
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
        if !has_ident_char(&self.author.name) {
            return Err(
                "`author.name` needs a character git accepts in a name (not only spaces, control characters or `,:;<>\"\\'`)"
                    .to_owned(),
            );
        }
        self.check_case_collisions()?;
        self.check_branch_collisions()?;
        let mut earlier: HashMap<&str, &Step> = HashMap::new();
        let mut tips: HashMap<&str, &str> = HashMap::new();
        for (index, step) in self.steps.iter().enumerate() {
            step.validate(&earlier, &tips)
                .map_err(|reason| format!("steps[{index}]: {reason}"))?;
            earlier.insert(&step.name, step);
            tips.insert(&step.branch, &step.name);
        }
        let mut seen = HashSet::new();
        match self
            .steps
            .iter()
            .position(|step| !seen.insert(step.name.as_str()))
        {
            Some(index) => Err(format!("steps[{index}]: `name` is used twice")),
            None => Ok(()),
        }
    }
}

impl History {
    /// Rejects two paths (or directories) of the whole history that differ only in case, in the
    /// repository and, separately, among the fixture sources the steps copy from. On a
    /// case-insensitive disk (macOS default) they are one entry, so the tree would differ from Linux.
    /// Paths are ASCII (see `RelPath`), so ASCII lowercase is a complete comparison.
    fn check_case_collisions(&self) -> Result<(), String> {
        let mut targets = CaseIndex::default();
        let mut sources = CaseIndex::default();
        for (index, step) in self.steps.iter().enumerate() {
            let paths = step.write.keys().chain(&step.delete).map(RelPath::as_str);
            if paths.into_iter().any(|path| targets.clashes(path)) {
                return Err(format!("steps[{index}]: two paths differ only in case"));
            }
            if step
                .write
                .values()
                .any(|source| sources.clashes(source.as_str()))
            {
                return Err(format!(
                    "steps[{index}]: two fixture sources differ only in case"
                ));
            }
        }
        Ok(())
    }
}

/// The first spelling seen of every path and directory, by lowercase.
#[derive(Default)]
struct CaseIndex(HashMap<String, String>);

impl CaseIndex {
    /// Records the path and its directories; true when one is already known with another spelling.
    fn clashes(&mut self, path: &str) -> bool {
        let ends = path.match_indices('/').map(|(at, _)| at);
        ends.chain([path.len()])
            .filter_map(|end| path.get(..end))
            .any(|prefix| {
                let first = self
                    .0
                    .entry(prefix.to_ascii_lowercase())
                    .or_insert_with(|| prefix.to_owned());
                first != prefix
            })
    }
}

impl History {
    /// Rejects branch names that would share a ref on a case-insensitive disk, and a branch that is
    /// also the directory of another (`a` and `a/b`): git cannot create both. Repeating the exact same
    /// branch in several steps is normal.
    fn check_branch_collisions(&self) -> Result<(), String> {
        let mut spelling: HashMap<String, &str> = HashMap::new();
        let mut leaves: HashSet<String> = HashSet::new();
        let mut dirs: HashSet<String> = HashSet::new();
        for (index, step) in self.steps.iter().enumerate() {
            let branch = step.branch.as_str();
            let ends = branch.match_indices('/').map(|(at, _)| at);
            for end in ends.chain([branch.len()]) {
                let Some(prefix) = branch.get(..end) else {
                    continue;
                };
                let key = prefix.to_ascii_lowercase();
                let first = *spelling.entry(key.clone()).or_insert(prefix);
                if first != prefix {
                    return Err(format!("steps[{index}]: two branches differ only in case"));
                }
                let is_leaf = end == branch.len();
                let clash = if is_leaf {
                    dirs.contains(&key)
                } else {
                    leaves.contains(&key)
                };
                if clash {
                    return Err(format!(
                        "steps[{index}]: a branch is also the directory of another branch"
                    ));
                }
                if is_leaf {
                    leaves.insert(key)
                } else {
                    dirs.insert(key)
                };
            }
        }
        Ok(())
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
            return Err("invalid branch name".to_owned());
        }
        if self.message.is_empty() || self.message.contains('\0') {
            return Err("message must be non-empty text without NUL".to_owned());
        }
        if !valid_sha(&self.expected_sha) {
            return Err("expected_sha must be 40 lowercase hex digits".to_owned());
        }
        if self
            .write
            .values()
            .any(|src| !src.as_str().starts_with(FILES_DIR))
        {
            return Err(format!("a write source must be under `{FILES_DIR}`"));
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
            .ok_or_else(|| "`parent` is not an earlier step".to_owned())?;
        if self.date < parent.date {
            return Err("`date` is older than its parent's".to_owned());
        }
        match tips.get(self.branch.as_str()) {
            Some(tip) if *tip != parent_name => {
                Err("the branch is at another step than the parent".to_owned())
            }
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
        && name != "HEAD"
        && !name.split('/').any(|part| part.ends_with(".lock"))
}

/// Git refuses an ident name made only of bytes up to space and `,:;<>"\\'`. `<` and `>` are already
/// rejected for the author, so only the rest matters here.
fn has_ident_char(name: &str) -> bool {
    name.chars()
        .any(|c| c > ' ' && !matches!(c, ',' | ':' | ';' | '<' | '>' | '"' | '\\' | '\''))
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

    fn with_writes(
        mut steps: Vec<serde_json::Value>,
        at: usize,
        write: serde_json::Value,
        delete: serde_json::Value,
    ) -> String {
        steps[at]["write"] = write;
        steps[at]["delete"] = delete;
        history(&steps)
    }

    #[test]
    fn rejects_paths_that_differ_only_in_case_anywhere_in_the_history() {
        let src = serde_json::json!("files/a.py");
        let two = || {
            vec![
                step("a", "main", None, "2026-01-01T00:00:00Z"),
                step("b", "main", Some("a"), "2026-01-02T00:00:00Z"),
            ]
        };
        let same_step = with_writes(
            two(),
            0,
            serde_json::json!({"A.md": src, "a.md": src}),
            serde_json::json!([]),
        );
        assert!(History::parse(&same_step).is_err(), "same step");
        let mut steps = two();
        steps[0]["write"] = serde_json::json!({"README.md": src});
        let across_steps = with_writes(
            steps,
            1,
            serde_json::json!({"readme.md": src}),
            serde_json::json!([]),
        );
        assert!(History::parse(&across_steps).is_err(), "across steps");
        let dirs = with_writes(
            two(),
            0,
            serde_json::json!({"Docs/x.md": src, "docs/y.md": src}),
            serde_json::json!([]),
        );
        assert!(History::parse(&dirs).is_err(), "directories");
        let mut steps = two();
        steps[0]["write"] = serde_json::json!({"a.md": src});
        steps[1]["delete"] = serde_json::json!(["A.md"]);
        assert!(History::parse(&history(&steps)).is_err(), "delete");
        // Repeating the exact same path in two steps is how a file is changed.
        let mut steps = two();
        steps[0]["write"] = serde_json::json!({"a.md": src});
        steps[1]["write"] = serde_json::json!({"a.md": src});
        assert!(History::parse(&history(&steps)).is_ok());
    }

    #[test]
    fn rejects_fixture_sources_that_differ_only_in_case() {
        let two = || {
            vec![
                step("a", "main", None, "2026-01-01T00:00:00Z"),
                step("b", "main", Some("a"), "2026-01-02T00:00:00Z"),
            ]
        };
        let writes = |first: serde_json::Value, second: serde_json::Value| {
            let mut steps = two();
            steps[0]["write"] = first;
            steps[1]["write"] = second;
            history(&steps)
        };
        let none = || serde_json::json!({});
        let same_step = writes(
            serde_json::json!({"x.md": "files/foo", "y.md": "files/FOO"}),
            none(),
        );
        assert!(History::parse(&same_step).is_err(), "file, same step");
        let across = writes(
            serde_json::json!({"x.md": "files/foo"}),
            serde_json::json!({"y.md": "files/FOO"}),
        );
        assert!(History::parse(&across).is_err(), "file, across steps");
        let dirs = writes(
            serde_json::json!({"x.md": "files/Docs/a", "y.md": "files/docs/b"}),
            none(),
        );
        assert!(History::parse(&dirs).is_err(), "directory");
        // One source used by several steps and destinations is fine.
        let shared = writes(
            serde_json::json!({"x.md": "files/foo", "y.md": "files/foo"}),
            serde_json::json!({"x.md": "files/foo"}),
        );
        assert!(History::parse(&shared).is_ok(), "same source twice");
        // Sources and repository paths are different namespaces.
        let apart = writes(
            serde_json::json!({"Files/foo": "files/foo"}),
            serde_json::json!({"files/bar": "files/bar"}),
        );
        assert!(
            History::parse(&apart).is_err(),
            "destinations still collide"
        );
    }

    #[test]
    fn branch_names() {
        for ok in [
            "main",
            "topic/x-1",
            "a.b",
            "HEADS",
            "head",
            "a.locks/b",
            "lock/a",
        ] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "a..b",
            "a//b",
            "a/",
            "a.",
            "x.lock",
            "a b",
            "a/.b",
            ".hidden",
            "a;b",
            "HEAD",
            "a.lock/b",
            "x/a.lock/y",
        ] {
            assert!(!valid_branch(bad), "{bad:?}");
        }
    }

    #[test]
    fn rejects_branches_that_collide_on_a_case_insensitive_disk_or_as_file_and_directory() {
        let two = |first: &str, second: &str| {
            history(&[
                step("a", first, None, "2026-01-01T00:00:00Z"),
                step("b", second, Some("a"), "2026-01-02T00:00:00Z"),
            ])
        };
        for (label, first, second) in [
            ("case only", "main", "Main"),
            ("case only in a directory", "topic/x", "Topic/y"),
            ("file then directory", "a", "a/b"),
            ("directory then file", "a/b", "a"),
            ("file then directory, other case", "a", "A/b"),
            ("deeper", "a/b", "a/b/c"),
        ] {
            assert!(History::parse(&two(first, second)).is_err(), "{label}");
        }
        for (first, second) in [
            ("main", "main"),
            ("a/b", "a/c"),
            ("a", "ab"),
            ("a/b", "a/b"),
        ] {
            assert!(
                History::parse(&two(first, second)).is_ok(),
                "{first} {second}"
            );
        }
    }

    #[test]
    fn rejects_an_author_name_git_would_refuse() {
        for bad in [
            " ", "\t", " \t ", ",", ";", ":", "'", "\"", "\\", " ,; ", "\u{1}",
        ] {
            let text = history(&[step("a", "main", None, "2026-01-01T00:00:00Z")]);
            let mut value: serde_json::Value = serde_json::from_str(&text).expect("json");
            value["author"]["name"] = serde_json::json!(bad);
            assert!(History::parse(&value.to_string()).is_err(), "{bad:?}");
        }
        for ok in ["a", " a ", ".", "\u{a0}", "測試"] {
            let text = history(&[step("a", "main", None, "2026-01-01T00:00:00Z")]);
            let mut value: serde_json::Value = serde_json::from_str(&text).expect("json");
            value["author"]["name"] = serde_json::json!(ok);
            assert!(History::parse(&value.to_string()).is_ok(), "{ok:?}");
        }
    }
}
