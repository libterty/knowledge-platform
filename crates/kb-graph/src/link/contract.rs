//! Contracts in the linker. Which names reach a contract file is a question about the whole tree,
//! so it is answered here and never cached with a file's facts.
//!
//! A string literal of a Rust or script file reaches the contract whose repo-relative path equals it; else the one
//! whose `$id` equals it; else the one whose file name equals it, when exactly one contract has
//! that file name. An `$id` or a file name that more than one contract has reaches nothing. The
//! argument of `include_str!` or `include_bytes!`, and a relative module specifier or `$ref` of a
//! script, is a path relative to the file: it is resolved
//! against the file's directory and must stay inside the tree. A `$ref` reaches a contract the
//! same way, as a path relative to the file that has it or as an `$id`, but never a URL that no
//! contract's `$id` names: nothing is fetched and nothing outside the tree is followed.

use super::Facts;
use crate::claim::{Target, make_claim, node_ref, rule, sort_key};
use crate::facts::{FileFacts, Literal};
use kb_contract::{CodeRevision, RelationClaim};
use std::collections::BTreeMap;

pub(super) struct Contracts<'a> {
    files: &'a Facts,
    by_name: BTreeMap<&'a str, Vec<&'a str>>,
    by_id: BTreeMap<&'a str, Vec<&'a str>>,
}

pub(super) fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// `rel` against `dir`, with `.` and `..` folded. `None` when it is absolute or leaves the tree.
pub(super) fn resolve(dir: &str, rel: &str) -> Option<String> {
    fold(dir, rel).filter(|path| !path.is_empty())
}

/// Like [`resolve`], but the repository root is the empty path.
pub(super) fn fold(dir: &str, rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// `scheme:` in front, as in `https://..` or `urn:..`.
fn has_scheme(target: &str) -> bool {
    target.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

fn single<'a>(paths: &[&'a str]) -> Option<&'a str> {
    match paths {
        [one] => Some(one),
        _ => None,
    }
}

impl<'a> Contracts<'a> {
    pub(super) fn new(files: &'a Facts) -> Self {
        let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut by_id: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (path, facts) in files {
            let name = path.rsplit('/').next().unwrap_or(path);
            by_name.entry(name).or_default().push(path);
            if let Some(id) = facts.contract.as_ref().and_then(|c| c.id.as_deref()) {
                by_id.entry(id).or_default().push(path);
            }
        }
        Self {
            files,
            by_name,
            by_id,
        }
    }

    /// The contract at exactly `path`.
    fn at(&self, path: &str) -> Option<&'a str> {
        self.files.get_key_value(path).map(|(key, _)| key.as_str())
    }

    fn named(&self, text: &str) -> Option<&'a str> {
        if let Some(path) = self.at(text) {
            return Some(path);
        }
        if let Some(ids) = self.by_id.get(text) {
            return single(ids);
        }
        if text.contains('/') {
            return None;
        }
        self.by_name.get(text).and_then(|paths| single(paths))
    }

    /// The contract a literal of the Rust file `from` names.
    fn of_literal(&self, from: &str, literal: &Literal) -> Option<&'a str> {
        if literal.include {
            self.at(&resolve(dir_of(from), &literal.text)?)
        } else {
            self.named(&literal.text)
        }
    }

    /// The contract a `$ref` of the contract `from` names, other than `from` itself.
    fn of_ref(&self, from: &str, target: &str) -> Option<&'a str> {
        let target = target.split('#').next().unwrap_or_default();
        if target.is_empty() {
            return None;
        }
        let by_path = if has_scheme(target) {
            None
        } else {
            resolve(dir_of(from), target).and_then(|path| self.at(&path))
        };
        let found = by_path.or_else(|| self.by_id.get(target).and_then(|ids| single(ids)));
        found.filter(|path| *path != from)
    }

    /// The `references` claims of the literals of one Rust file.
    pub(super) fn literal_claims(
        &self,
        path: &str,
        facts: &FileFacts,
        revision: &CodeRevision,
    ) -> Vec<RelationClaim> {
        facts
            .literals
            .iter()
            .filter_map(|literal| {
                let to = self.of_literal(path, literal)?;
                let from = match literal.caller.and_then(|id| facts.callers.get(id)) {
                    Some(qname) => node_ref("symbol", &format!("{path}::{qname}")),
                    None => node_ref("file", path),
                };
                make_claim(
                    path,
                    revision,
                    "references",
                    from,
                    &Target::contract(to, rule::CONTRACT_LITERAL),
                    literal.lines,
                )
            })
            .collect()
    }

    /// The claims of every contract file, by path: the `$ref`s that reach another contract. A
    /// contract without one has an empty list.
    pub(super) fn own_claims(
        &self,
        revision: &CodeRevision,
    ) -> BTreeMap<String, Vec<RelationClaim>> {
        self.files
            .iter()
            .map(|(path, facts)| {
                let refs = facts.contract.iter().flat_map(|c| c.refs.iter());
                let mut claims: Vec<RelationClaim> = refs
                    .filter_map(|r| {
                        let to = self.of_ref(path, &r.target)?;
                        make_claim(
                            path,
                            revision,
                            "references",
                            node_ref("file", path),
                            &Target::contract(to, rule::CONTRACT_REF),
                            r.lines,
                        )
                    })
                    .collect();
                claims.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
                claims.dedup_by(|a, b| sort_key(a) == sort_key(b));
                (path.clone(), claims)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_path_is_folded_and_cannot_leave_the_tree() {
        assert_eq!(resolve("a/b", "c.json").as_deref(), Some("a/b/c.json"));
        assert_eq!(resolve("a/b", "../c.json").as_deref(), Some("a/c.json"));
        assert_eq!(
            resolve("a/b", "./x/../c.json").as_deref(),
            Some("a/b/c.json")
        );
        assert_eq!(resolve("", "c.json").as_deref(), Some("c.json"));
        assert_eq!(resolve("a", "../../c.json"), None);
        assert_eq!(resolve("a", "/c.json"), None);
        assert_eq!(resolve("a", ".."), None);
        assert_eq!(resolve("a", ""), None);
    }

    #[test]
    fn a_scheme_marks_a_uri() {
        assert!(has_scheme("https://example.invalid/a"));
        assert!(has_scheme("urn:a:b"));
        assert!(!has_scheme("a/b:c.json"));
        assert!(!has_scheme("schemas/a.json"));
        assert!(!has_scheme(":a"));
    }
}
