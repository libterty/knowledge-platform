//! One build, indexed for tracing backwards: who calls a symbol, who imports a module, which
//! unresolved calls name something, and which symbols a range of lines touches.

use crate::Build;
use crate::diff::{FileChange, LineRange};
use crate::trace::{Hop, Node, Possible, Side};
use kb_contract::{RelationClaim, Resolution};
use std::collections::BTreeMap;

/// A definition with its lines.
pub(super) struct Def<'a> {
    pub id: &'a str,
    pub range: LineRange,
}

type Incoming<'a> = BTreeMap<&'a str, Vec<&'a RelationClaim>>;

pub(super) struct View<'a> {
    pub side: Side,
    pub build: &'a Build,
    pub changes: &'a BTreeMap<String, FileChange>,
    /// Resolved `calls` by the symbol they reach.
    calls_in: Incoming<'a>,
    /// Resolved `imports` by the module (file) they reach.
    imports_in: Incoming<'a>,
    /// Unresolved `calls` to a `name` node, by the last segment of that name.
    unknown_by_name: Incoming<'a>,
    /// `defines` by path, in file order.
    pub defs: BTreeMap<&'a str, Vec<Def<'a>>>,
}

fn range_of(claim: &RelationClaim) -> Option<LineRange> {
    let at = claim.location.as_ref()?;
    Some(LineRange {
        start: at.line_start.get(),
        end: at.line_end.get(),
    })
}

/// Lines of `ranges` inside `whole`, minus `cut`.
fn subtract(ranges: Vec<LineRange>, cut: LineRange) -> Vec<LineRange> {
    let mut out = Vec::new();
    for range in ranges {
        if !range.overlaps(cut) {
            out.push(range);
            continue;
        }
        if range.start < cut.start {
            out.push(LineRange {
                start: range.start,
                end: cut.start.saturating_sub(1),
            });
        }
        if range.end > cut.end {
            out.push(LineRange {
                start: cut.end.saturating_add(1),
                end: range.end,
            });
        }
    }
    out
}

fn clip(range: LineRange, whole: LineRange) -> Option<LineRange> {
    let clipped = LineRange {
        start: range.start.max(whole.start),
        end: range.end.min(whole.end),
    };
    (clipped.start <= clipped.end).then_some(clipped)
}

fn strictly_inside(inner: LineRange, outer: LineRange) -> bool {
    inner != outer && outer.start <= inner.start && inner.end <= outer.end
}

/// The last `::` segment: the name of a symbol id or of an unresolved call target.
pub(super) fn last_segment(text: &str) -> &str {
    text.rsplit("::").next().unwrap_or(text)
}

impl<'a> View<'a> {
    pub(super) fn new(
        side: Side,
        build: &'a Build,
        changes: &'a BTreeMap<String, FileChange>,
    ) -> Self {
        let mut view = Self {
            side,
            build,
            changes,
            calls_in: Incoming::new(),
            imports_in: Incoming::new(),
            unknown_by_name: Incoming::new(),
            defs: BTreeMap::new(),
        };
        for (path, claims) in &build.claims {
            for claim in claims {
                view.index(path, claim);
            }
        }
        view
    }

    fn index(&mut self, path: &'a str, claim: &'a RelationClaim) {
        let Some(range) = range_of(claim) else { return };
        let (kind, to) = (claim.to.kind.as_str(), claim.to.id.as_str());
        match (
            claim.relation_type.as_str(),
            claim.resolution,
            kind,
            claim.from.kind.as_str(),
        ) {
            ("defines", Resolution::Resolved, "symbol", _) => {
                self.defs
                    .entry(path)
                    .or_default()
                    .push(Def { id: to, range });
            }
            ("calls", Resolution::Resolved, "symbol", _) => {
                self.calls_in.entry(to).or_default().push(claim);
            }
            ("imports", Resolution::Resolved, "module", _) => {
                self.imports_in.entry(to).or_default().push(claim);
            }
            ("calls", Resolution::Unknown, "name", _) => {
                let key = last_segment(to);
                self.unknown_by_name.entry(key).or_default().push(claim);
            }
            _ => {}
        }
    }

    pub(super) fn calls_into(&self, symbol: &str) -> &[&'a RelationClaim] {
        self.calls_in.get(symbol).map_or(&[], Vec::as_slice)
    }

    pub(super) fn imports_of(&self, module: &str) -> &[&'a RelationClaim] {
        self.imports_in.get(module).map_or(&[], Vec::as_slice)
    }

    /// The changed lines of `path` on this side.
    pub(super) fn ranges(&self, path: &str) -> &[LineRange] {
        self.changes
            .get(path)
            .map_or(&[], |change| match self.side {
                Side::Base => change.base.as_slice(),
                Side::Head => change.head.as_slice(),
            })
    }

    pub(super) fn touched(&self, path: &str, range: LineRange) -> bool {
        self.ranges(path).iter().any(|r| r.overlaps(range))
    }

    /// Test code by path (a `tests` directory, a file named `tests.rs`) or by lines (inside a
    /// `#[test]` or `#[cfg(test)]` item).
    pub(super) fn is_test(&self, path: &str, range: LineRange) -> bool {
        let mut parts = path.split('/');
        let file = parts.next_back().unwrap_or_default();
        let in_dir = parts.any(|part| part == "tests");
        in_dir
            || file == "tests.rs"
            || self
                .build
                .test_spans
                .get(path)
                .is_some_and(|spans| spans.iter().any(|span| span.overlaps(range)))
    }

    /// The symbols of `path` with a changed line of their own: one not inside a definition
    /// nested in it (a method inside an `impl` is its own symbol, and so is a module's function,
    /// so a change in a function is not a change of the module around it).
    pub(super) fn changed_symbols(&self, path: &str) -> Vec<&Def<'a>> {
        let Some(defs) = self.defs.get(path) else {
            return Vec::new();
        };
        defs.iter()
            .filter(|def| {
                let mut left: Vec<LineRange> = self
                    .ranges(path)
                    .iter()
                    .filter_map(|r| clip(*r, def.range))
                    .collect();
                for inner in defs.iter().filter(|d| strictly_inside(d.range, def.range)) {
                    left = subtract(left, inner.range);
                }
                !left.is_empty()
            })
            .collect()
    }

    /// Unresolved calls whose target ends in `name`. Never followed further.
    pub(super) fn possible(&self, name: &str) -> Vec<Possible> {
        let claims = self
            .unknown_by_name
            .get(name)
            .map_or(&[][..], Vec::as_slice);
        claims.iter().filter_map(|c| self.possible_of(c)).collect()
    }

    fn possible_of(&self, claim: &RelationClaim) -> Option<Possible> {
        let at = claim.location.as_ref()?;
        let range = range_of(claim)?;
        Some(Possible {
            from: Node::of(&claim.from),
            target: claim.to.id.as_str().to_owned(),
            relation: claim.relation_type.as_str().to_owned(),
            path: at.path.as_str().to_owned(),
            line_start: range.start,
            line_end: range.end,
            revision: at.revision.as_str().to_owned(),
            method: claim.method.as_ref().map(|m| m.as_str().to_owned()),
            resolution: "unknown",
            test: self.is_test(at.path.as_str(), range),
            touched_by_diff: self.touched(at.path.as_str(), range),
        })
    }

    pub(super) fn hop(&self, claim: &RelationClaim, depth: u32) -> Option<Hop> {
        let at = claim.location.as_ref()?;
        let range = range_of(claim)?;
        Some(Hop {
            depth,
            consumer: Node::of(&claim.from),
            consumes: Node::of(&claim.to),
            relation: claim.relation_type.as_str().to_owned(),
            path: at.path.as_str().to_owned(),
            line_start: range.start,
            line_end: range.end,
            revision: at.revision.as_str().to_owned(),
            method: claim.method.as_ref().map(|m| m.as_str().to_owned()),
            resolution: "resolved",
            touched_by_diff: self.touched(at.path.as_str(), range),
        })
    }
}
