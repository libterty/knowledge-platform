//! Repository-relative paths that fixtures may write to.
//!
//! Accepted: non-empty, `/`-separated, only `A-Z a-z 0-9 . _ -` inside a component, no empty, `.` or
//! `..` component, no `.git` component (any case).
//!
//! ASCII only on purpose. The same fixture must give the same tree and SHA on every platform, and
//! macOS normalizes Unicode (NFD to NFC) in file names, while Linux keeps the bytes. Restricting the
//! alphabet is simpler than checking normalization forms, and a synthetic case does not need more.
//! It also leaves no room for backslash, control characters (C0, DEL, C1) or look-alike letters.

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

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')
}

fn reject_reason(text: &str) -> Option<&'static str> {
    if text.is_empty() {
        return Some("empty");
    }
    if text.starts_with('/') {
        return Some("absolute");
    }
    if !text.chars().all(allowed) {
        return Some("only A-Z a-z 0-9 . _ - and `/` are allowed");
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
            "a_b-c/D.e.txt",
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
            "a\u{7f}b",
            "a\u{85}b",
            "a b",
            "caf\u{e9}.py",
            "cafe\u{301}.py",
            "測試/檔案.txt",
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
