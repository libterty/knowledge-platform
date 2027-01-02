//! Which lines of a file changed between two revisions, from a line diff.
//!
//! Pure and in memory, so the caller needs no `git diff` (which can run a repository's external
//! diff driver or textconv). Only the line numbers are wanted, not a patch, and an
//! over-approximation is safe: a line reported as changed that was not only adds a symbol to the
//! trace. The diff is Myers' (the `similar` crate): two edits far apart in a file give two
//! ranges, not everything between them.

use crate::facts::Lines;
use crate::{Language, Tree};
use serde::Serialize;
use similar::{Algorithm, DiffTag};
use std::collections::BTreeMap;

/// Myers' diff is O(ND). Past this many lines on either side the diff could take too long, so
/// the whole file counts as changed: an over-approximation that is the same on every machine,
/// unlike a time limit.
pub const MAX_DIFF_LINES: usize = 20_000;

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

impl LineRange {
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

impl From<&Lines> for LineRange {
    fn from(lines: &Lines) -> Self {
        Self {
            start: lines.start.get(),
            end: lines.end.get(),
        }
    }
}

/// The changed lines of one path: removed or rewritten lines in the base file, added or rewritten
/// lines in the head file. A pure deletion has a base range and no head range. Blank lines are
/// never counted: adding or removing one changes nothing a trace can follow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileChange {
    pub base: Vec<LineRange>,
    pub head: Vec<LineRange>,
}

fn to_ranges(lines: &[&str], changed: &[bool]) -> Vec<LineRange> {
    let mut ranges: Vec<LineRange> = Vec::new();
    for (index, (flag, text)) in changed.iter().zip(lines).enumerate() {
        if !flag || text.trim().is_empty() {
            continue;
        }
        let line = u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX);
        match ranges.last_mut() {
            Some(last) if last.end.saturating_add(1) == line => last.end = line,
            _ => ranges.push(LineRange {
                start: line,
                end: line,
            }),
        }
    }
    ranges
}

fn mark(flags: &mut [bool], range: std::ops::Range<usize>) {
    if let Some(slice) = flags.get_mut(range) {
        slice.fill(true);
    }
}

/// The lines that differ between two texts. An unchanged file gives empty ranges. Lines are
/// compared without their line ending (`\n` or `\r\n`).
#[must_use]
pub fn changed_lines(base: &str, head: &str) -> FileChange {
    let a: Vec<&str> = base.lines().collect();
    let b: Vec<&str> = head.lines().collect();
    let (mut in_a, mut in_b) = (vec![false; a.len()], vec![false; b.len()]);
    if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        in_a.fill(true);
        in_b.fill(true);
    } else {
        for op in similar::capture_diff_slices(Algorithm::Myers, &a, &b) {
            let (tag, old, new) = op.as_tag_tuple();
            if tag != DiffTag::Equal {
                mark(&mut in_a, old);
                mark(&mut in_b, new);
            }
        }
    }
    FileChange {
        base: to_ranges(&a, &in_a),
        head: to_ranges(&b, &in_b),
    }
}

/// The bytes of each Rust and JSON file by path; `None` for a path listed twice.
fn contents(tree: &Tree) -> BTreeMap<&str, Option<&[u8]>> {
    let mut files: BTreeMap<&str, Option<&[u8]>> = BTreeMap::new();
    for file in tree
        .files
        .iter()
        .filter(|f| Language::of(&f.path).is_some())
    {
        files
            .entry(file.path.as_str())
            .and_modify(|slot| *slot = None)
            .or_insert(Some(file.bytes.as_slice()));
    }
    files
}

/// Every non-blank line of `bytes`, as ranges.
fn whole(bytes: &[u8]) -> Vec<LineRange> {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    to_ranges(&lines, &vec![true; lines.len()])
}

/// The changed Rust and JSON files between two trees, by path. A file only in `base` is removed (all its
/// lines are changed on the base side), a file only in `head` is added, and a file with the same
/// bytes on both sides is left out without being decoded. A path listed twice in one tree is left
/// out: the build gives it no claims and reports it.
#[must_use]
pub fn changes_between(base: &Tree, head: &Tree) -> BTreeMap<String, FileChange> {
    let (old, new) = (contents(base), contents(head));
    let mut changes = BTreeMap::new();
    for (path, before) in &old {
        match (before, new.get(path)) {
            (Some(x), Some(Some(y))) if x != y => {
                let (x, y) = (String::from_utf8_lossy(x), String::from_utf8_lossy(y));
                changes.insert((*path).to_owned(), changed_lines(&x, &y));
            }
            (Some(x), None) => {
                let removed = FileChange {
                    base: whole(x),
                    head: Vec::new(),
                };
                changes.insert((*path).to_owned(), removed);
            }
            _ => {}
        }
    }
    for (path, after) in &new {
        if let (Some(y), None) = (after, old.get(path)) {
            let added = FileChange {
                base: Vec::new(),
                head: whole(y),
            };
            changes.insert((*path).to_owned(), added);
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(start: u32, end: u32) -> LineRange {
        LineRange { start, end }
    }

    #[test]
    fn equal_texts_have_no_changes() {
        assert_eq!(changed_lines("a\nb\n", "a\nb\n"), FileChange::default());
        assert_eq!(changed_lines("", ""), FileChange::default());
    }

    #[test]
    fn a_rewritten_line_is_changed_on_both_sides() {
        let got = changed_lines("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!((got.base, got.head), (vec![r(2, 2)], vec![r(2, 2)]));
    }

    #[test]
    fn an_insertion_shifts_later_lines_without_marking_them() {
        let got = changed_lines("a\nb\nc\n", "a\nx\ny\nb\nc\n");
        assert_eq!((got.base, got.head), (vec![], vec![r(2, 3)]));
    }

    #[test]
    fn a_deletion_has_no_head_range() {
        let got = changed_lines("a\nb\nc\nd\n", "a\nd\n");
        assert_eq!((got.base, got.head), (vec![r(2, 3)], vec![]));
    }

    #[test]
    fn separate_hunks_are_separate_ranges_and_line_endings_do_not_count() {
        let got = changed_lines("a\r\nb\nc\nd\ne\n", "A\nb\nc\nd\nE\n");
        assert_eq!(got.head, vec![r(1, 1), r(5, 5)]);
        assert_eq!(got.base, vec![r(1, 1), r(5, 5)]);
    }

    #[test]
    fn moved_lines_are_reported_on_the_side_they_moved_from_and_to() {
        let got = changed_lines("a\nb\nc\nd\n", "b\nc\nd\na\n");
        assert_eq!((got.base, got.head), (vec![r(1, 1)], vec![r(4, 4)]));
    }

    #[test]
    fn blank_lines_are_not_changes() {
        let got = changed_lines("a\n\nb\n", "a\n\n\n  \nb\n");
        assert_eq!(got, FileChange::default());
    }

    #[test]
    fn two_edits_far_apart_do_not_mark_everything_between() {
        let text = |first: &str, last: &str| {
            let mut out = format!("{first}\n");
            out.extend((1..5000).map(|i| format!("line {i}\n")));
            out + last + "\n"
        };
        let got = changed_lines(&text("one", "two"), &text("ONE", "TWO"));
        assert_eq!(got.base, vec![r(1, 1), r(5001, 5001)]);
        assert_eq!(got.head, vec![r(1, 1), r(5001, 5001)]);
    }

    #[test]
    fn a_file_with_nothing_in_common_is_changed_in_full() {
        let base: String = (0..2100).map(|i| format!("a{i}\n")).collect();
        let head: String = (0..2100).map(|i| format!("b{i}\n")).collect();
        let got = changed_lines(&base, &head);
        assert_eq!((got.base, got.head), (vec![r(1, 2100)], vec![r(1, 2100)]));
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;

    #[test]
    fn a_file_over_the_line_cap_counts_as_wholly_changed() {
        let base: String = (0..=MAX_DIFF_LINES).map(|i| format!("l{i}\n")).collect();
        let head = base.replacen("l0\n", "x\n", 1);
        let change = changed_lines(&base, &head);
        assert_eq!(change.head.len(), 1);
        assert_eq!(change.head[0].start, 1);
        assert_eq!(change.head[0].end as usize, MAX_DIFF_LINES + 1);
    }
}
