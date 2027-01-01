//! A small line diff: which lines of a file changed between two revisions.
//!
//! Pure and in memory, so the caller needs no `git diff` (which can run a repository's external
//! diff driver or textconv). Only the line numbers are wanted, not a patch, and an
//! over-approximation is safe: a line reported as changed that was not only adds a symbol to the
//! trace.

use crate::Tree;
use crate::facts::Lines;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// The LCS table of the middle part (lines both sides differ in) may have this many cells
/// (16 MiB as `u32`). A bigger middle is reported as changed in full on both sides.
const MAX_TABLE_CELLS: usize = 4_000_000;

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
/// lines in the head file. A pure deletion has a base range and no head range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileChange {
    pub base: Vec<LineRange>,
    pub head: Vec<LineRange>,
}

fn to_ranges(lines: &[bool]) -> Vec<LineRange> {
    let mut ranges: Vec<LineRange> = Vec::new();
    for (index, changed) in lines.iter().enumerate() {
        if !changed {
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

/// Lines as small integers: equal text, equal id.
fn intern<'a>(base: &[&'a str], head: &[&'a str]) -> (Vec<u32>, Vec<u32>) {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut id_of = |line: &'a str| {
        let next = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        *ids.entry(line).or_insert(next)
    };
    let a = base.iter().map(|line| id_of(line)).collect();
    let b = head.iter().map(|line| id_of(line)).collect();
    (a, b)
}

/// Marks the lines of `a` and `b` that are not in a longest common subsequence.
fn mark_unmatched(a: &[u32], b: &[u32], in_a: &mut [bool], in_b: &mut [bool]) {
    let width = b.len().saturating_add(1);
    if a.len().saturating_add(1).saturating_mul(width) > MAX_TABLE_CELLS {
        in_a.fill(true);
        in_b.fill(true);
        return;
    }
    // table[i * width + j]: length of the LCS of a[i..] and b[j..].
    let mut table = vec![0_u32; a.len().saturating_add(1).saturating_mul(width)];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let next = if a.get(i) == b.get(j) {
                cell(&table, i + 1, j + 1, width).saturating_add(1)
            } else {
                cell(&table, i + 1, j, width).max(cell(&table, i, j + 1, width))
            };
            if let Some(slot) = table.get_mut(i * width + j) {
                *slot = next;
            }
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a.get(i) == b.get(j) {
            i += 1;
            j += 1;
        } else if cell(&table, i + 1, j, width) >= cell(&table, i, j + 1, width) {
            set(in_a, i);
            i += 1;
        } else {
            set(in_b, j);
            j += 1;
        }
    }
    (i..a.len()).for_each(|k| set(in_a, k));
    (j..b.len()).for_each(|k| set(in_b, k));
}

fn cell(table: &[u32], i: usize, j: usize, width: usize) -> u32 {
    table.get(i * width + j).copied().unwrap_or(0)
}

fn set(flags: &mut [bool], at: usize) {
    if let Some(flag) = flags.get_mut(at) {
        *flag = true;
    }
}

/// The lines that differ between two texts. An unchanged file gives empty ranges. Lines are
/// compared without their line ending (`\n` or `\r\n`). When the differing middle is larger than
/// [`MAX_TABLE_CELLS`] cells, all of it counts as changed on both sides.
#[must_use]
pub fn changed_lines(base: &str, head: &str) -> FileChange {
    let a: Vec<&str> = base.lines().collect();
    let b: Vec<&str> = head.lines().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(a.len().min(b.len()).saturating_sub(prefix))
        .take_while(|(x, y)| x == y)
        .count();
    let mid_a = a.get(prefix..a.len() - suffix).unwrap_or_default();
    let mid_b = b.get(prefix..b.len() - suffix).unwrap_or_default();
    let (ids_a, ids_b) = intern(mid_a, mid_b);
    let (mut in_a, mut in_b) = (vec![false; mid_a.len()], vec![false; mid_b.len()]);
    mark_unmatched(&ids_a, &ids_b, &mut in_a, &mut in_b);
    let shift = |flags: Vec<bool>, total: usize| {
        let mut full = vec![false; prefix];
        full.extend(flags);
        full.resize(total, false);
        to_ranges(&full)
    };
    FileChange {
        base: shift(in_a, a.len() - suffix),
        head: shift(in_b, b.len() - suffix),
    }
}

/// The text of each Rust file by path; `None` for a path listed twice.
fn texts(tree: &Tree) -> BTreeMap<String, Option<String>> {
    let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
    for file in tree.files.iter().filter(|f| f.path.ends_with(".rs")) {
        let text = String::from_utf8_lossy(&file.bytes).into_owned();
        files
            .entry(file.path.clone())
            .and_modify(|slot| *slot = None)
            .or_insert(Some(text));
    }
    files
}

/// Every line of `text`, as ranges.
fn whole(text: &str) -> Vec<LineRange> {
    let count = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
    if count == 0 {
        Vec::new()
    } else {
        vec![LineRange {
            start: 1,
            end: count,
        }]
    }
}

/// The changed Rust files between two trees, by path. A file only in `base` is removed (all its
/// lines are changed on the base side), a file only in `head` is added, and a file with the same
/// bytes on both sides is left out. A path listed twice in one tree is left out: the build gives
/// it no claims and reports it.
#[must_use]
pub fn changes_between(base: &Tree, head: &Tree) -> BTreeMap<String, FileChange> {
    let (old, new) = (texts(base), texts(head));
    let mut changes = BTreeMap::new();
    for (path, before) in &old {
        match (before, new.get(path)) {
            (Some(x), Some(Some(y))) if x != y => {
                changes.insert(path.clone(), changed_lines(x, y));
            }
            (Some(x), None) => {
                changes.insert(
                    path.clone(),
                    FileChange {
                        base: whole(x),
                        head: Vec::new(),
                    },
                );
            }
            _ => {}
        }
    }
    for (path, after) in &new {
        if let (Some(y), None) = (after, old.get(path)) {
            changes.insert(
                path.clone(),
                FileChange {
                    base: Vec::new(),
                    head: whole(y),
                },
            );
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
    fn an_oversized_middle_is_changed_in_full() {
        let base: String = (0..2100).map(|i| format!("a{i}\n")).collect();
        let head: String = (0..2100).map(|i| format!("b{i}\n")).collect();
        let got = changed_lines(&base, &head);
        assert_eq!((got.base, got.head), (vec![r(1, 2100)], vec![r(1, 2100)]));
    }
}
