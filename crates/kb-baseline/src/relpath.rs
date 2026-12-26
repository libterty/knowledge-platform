//! Repository-relative paths that fixtures may write to.
//!
//! Accepted: non-empty, `/`-separated, no empty, `.` or `..` component, no `.git` component (any case),
//! no backslash or control character. Anything else could leave the sandbox or touch repository internals.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelPath(String);

impl RelPath {
    pub fn parse(text: &str) -> Result<Self, String> {
        match reject_reason(text) {
            None => Ok(Self(text.to_owned())),
            Some(reason) => Err(format!("invalid path {text:?}: {reason}")),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn reject_reason(text: &str) -> Option<&'static str> {
    if text.is_empty() {
        return Some("empty");
    }
    if text.starts_with('/') {
        return Some("absolute");
    }
    if text.contains('\\') {
        return Some("backslash");
    }
    if text.chars().any(char::is_control) {
        return Some("control character");
    }
    text.split('/').find_map(|part| match part {
        "" => Some("empty component"),
        "." | ".." => Some("`.` or `..` component"),
        _ if part.eq_ignore_ascii_case(".git") => Some("`.git` component"),
        _ => None,
    })
}

impl TryFrom<String> for RelPath {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<RelPath> for String {
    fn from(path: RelPath) -> String {
        path.0
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::RelPath;

    #[test]
    fn accepts_plain_relative_paths() {
        for ok in [
            "orders/events.py",
            "a",
            "docs/adr/004-payment.md",
            "測試/檔案.txt",
        ] {
            assert_eq!(RelPath::parse(ok).expect("valid").as_str(), ok);
        }
    }

    #[test]
    fn rejects_paths_that_escape_or_touch_git() {
        for bad in [
            "../x",
            "a/../x",
            "./x",
            "a/./x",
            "/etc/x",
            "a\\b",
            ".git/config",
            "a/.git/config",
            ".GIT/config",
            ".git",
            "a//b",
            "a/",
            "",
            "a\0b",
            "a\nb",
        ] {
            assert!(RelPath::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn keeps_dotfiles_that_are_not_git() {
        assert!(RelPath::parse(".gitignore").is_ok());
        assert!(RelPath::parse("a/.env.example").is_ok());
    }

    #[test]
    fn deserializes_only_valid_values() {
        assert!(serde_json::from_str::<RelPath>("\"orders/events.py\"").is_ok());
        assert!(serde_json::from_str::<RelPath>("\"../evil\"").is_err());
    }
}
