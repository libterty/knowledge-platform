//! One build, indexed for tracing backwards: who calls a symbol, who imports a module, which
//! unresolved calls name something, and which symbols a range of lines touches.

use crate::Build;
use crate::diff::{FileChange, LineRange};
use crate::trace::{Hop, Node, Possible, Side};
use kb_contract::{RelationClaim, Resolution};
use std::collections::{BTreeMap, BTreeSet};

/// A definition with its lines.
pub(super) struct Def<'a> {
    pub id: &'a str,
    /// With the attributes and doc comments right above it.
    pub range: LineRange,
    /// A `mod x;` declaration.
    pub module_decl: bool,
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
    /// Unresolved `calls` to a `name` or `external` node, by the last segment of that target.
    unknown_by_name: Incoming<'a>,
    /// Inferred `publishes` and `subscribes` by the symbol they come from.
    events_from: Incoming<'a>,
    /// Inferred `publishes` and `subscribes` by relation and event node id.
    events_by_name: BTreeMap<(&'a str, &'a str), Vec<&'a RelationClaim>>,
    /// `publishes` and `subscribes` whose event name is not a literal, by relation.
    unknown_events: Incoming<'a>,
    /// Inferred `references` to a contract, by its path.
    contract_refs_in: Incoming<'a>,
    /// The same edges by the node they come from (a symbol, a file or a contract).
    contract_refs_out: Incoming<'a>,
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

/// `inner` is a definition inside `outer`: on fewer lines, or, in a script, when they share all
/// their lines (`class C { m() {} }` on one line), a member named under it. A qualified name is
/// no proof of nesting in Rust (`Id::get` of an `impl` is a sibling of `struct Id`), so there
/// `class_members` is false.
fn nested_in(inner: &Def, outer: &Def, class_members: bool) -> bool {
    strictly_inside(inner.range, outer.range)
        || (class_members
            && inner.range == outer.range
            && inner
                .id
                .strip_prefix(outer.id)
                .is_some_and(|rest| rest.starts_with("::")))
}

/// The last `::` segment: the name of a symbol id or of an unresolved call target.
pub(super) fn last_segment(text: &str) -> &str {
    text.rsplit("::").next().unwrap_or(text)
}

/// The events a symbol is on one side of: the relation to look for, and the event node id.
pub(super) type EventSet = BTreeSet<(&'static str, String)>;

/// The relation on the other side of an event edge.
fn other_side(claim: &RelationClaim) -> &'static str {
    match claim.relation_type.as_str() {
        "publishes" => "subscribes",
        _ => "publishes",
    }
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
            events_from: Incoming::new(),
            events_by_name: BTreeMap::new(),
            unknown_events: Incoming::new(),
            contract_refs_in: Incoming::new(),
            contract_refs_out: Incoming::new(),
            defs: BTreeMap::new(),
        };
        for claims in build.claims.values() {
            for claim in claims {
                view.index(claim);
            }
        }
        for (path, shape) in &build.shapes {
            let defs = shape.symbols.iter().map(|e| Def {
                id: e.symbol.as_str(),
                range: e.range,
                module_decl: e.module_decl,
            });
            view.defs.insert(path.as_str(), defs.collect());
        }
        view
    }

    fn index(&mut self, claim: &'a RelationClaim) {
        if range_of(claim).is_none() {
            return;
        }
        let (kind, to) = (claim.to.kind.as_str(), claim.to.id.as_str());
        match (claim.relation_type.as_str(), claim.resolution, kind) {
            ("calls", Resolution::Resolved, "symbol") => {
                self.calls_in.entry(to).or_default().push(claim);
            }
            ("imports", Resolution::Resolved, "module") => {
                self.imports_in.entry(to).or_default().push(claim);
            }
            // `external`: a path that starts outside the crate, which is where an integration
            // test, a binary next to a library, or another crate of the workspace calls from.
            ("calls", Resolution::Unknown, "name" | "external") => {
                let key = last_segment(to);
                self.unknown_by_name.entry(key).or_default().push(claim);
            }
            (rel @ ("publishes" | "subscribes"), Resolution::Inferred, "event") => {
                self.events_from
                    .entry(claim.from.id.as_str())
                    .or_default()
                    .push(claim);
                self.events_by_name
                    .entry((rel, to))
                    .or_default()
                    .push(claim);
            }
            // The only `references` edges are those to a contract, which is the `file` node of its
            // path (its `method` says it is a contract's).
            ("references", Resolution::Inferred, "file") => {
                self.contract_refs_in.entry(to).or_default().push(claim);
                self.contract_refs_out
                    .entry(claim.from.id.as_str())
                    .or_default()
                    .push(claim);
            }
            (rel @ ("publishes" | "subscribes"), Resolution::Unknown, "name") => {
                self.unknown_events.entry(rel).or_default().push(claim);
            }
            _ => {}
        }
    }

    /// Adds to `out` the other side of each event `symbol` publishes or subscribes in this
    /// build: `("subscribes", event id)` for a publish, and the reverse.
    pub(super) fn own_events(&self, symbol: &str, out: &mut EventSet) {
        for own in self.events_from.get(symbol).into_iter().flatten() {
            out.insert((other_side(own), own.to.id.as_str().to_owned()));
        }
    }

    /// At most `limit` edges on the other side of `wanted` events, in sorted order, not from
    /// `symbol` itself. It stops as soon as it has enough, so a popular event costs no more than
    /// the budget.
    pub(super) fn event_peers(
        &self,
        wanted: &EventSet,
        symbol: &str,
        limit: usize,
    ) -> Vec<&'a RelationClaim> {
        wanted
            .iter()
            .flat_map(|(rel, id)| {
                self.events_by_name
                    .get(&(*rel, id.as_str()))
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .filter(|peer| peer.from.id.as_str() != symbol)
            .take(limit)
            .collect()
    }

    /// At most `limit` unknown edges that may be the other side of `wanted`: the dynamic
    /// subscribes for a publish, and the reverse.
    pub(super) fn event_unknowns(
        &self,
        wanted: &EventSet,
        symbol: &str,
        limit: usize,
    ) -> Vec<&'a RelationClaim> {
        let relations: BTreeSet<&str> = wanted.iter().map(|(rel, _)| *rel).collect();
        relations
            .into_iter()
            .flat_map(|rel| self.unknown_events.get(rel).into_iter().flatten().copied())
            .filter(|claim| claim.from.id.as_str() != symbol)
            .take(limit)
            .collect()
    }

    /// At most `limit` edges that name the contract at `path`, in claim order:
    /// by path, then by position. It stops as soon as it has enough.
    pub(super) fn contract_consumers(&self, path: &str, limit: usize) -> Vec<&'a RelationClaim> {
        let all = self
            .contract_refs_in
            .get(path)
            .map_or(&[][..], Vec::as_slice);
        all.iter().take(limit).copied().collect()
    }

    /// The edges from `node` to a contract.
    pub(super) fn contracts_named_by(&self, node: &str) -> &[&'a RelationClaim] {
        self.contract_refs_out.get(node).map_or(&[], Vec::as_slice)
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

    /// Test code by path (a `tests` or `__tests__` directory, a file named `tests.rs`, a script
    /// named `x.test.ts` or `x.spec.js`) or by lines (inside a `#[test]` or `#[cfg(test)]` item,
    /// or a `describe`, `it` or `test` block at the top of a script).
    pub(super) fn is_test(&self, path: &str, range: LineRange) -> bool {
        let mut parts = path.split('/');
        let file = parts.next_back().unwrap_or_default();
        let script = crate::Language::of(file).is_some_and(crate::Language::is_script);
        let in_dir = parts.any(|part| part == "tests" || (script && part == "__tests__"));
        in_dir
            || file == "tests.rs"
            || is_script_test_name(file)
            || self
                .build
                .shapes
                .get(path)
                .is_some_and(|s| s.tests.iter().any(|span| span.overlaps(range)))
    }

    /// The symbols of `path` with a changed line of their own: one not inside a definition
    /// nested in it (a method inside an `impl` is its own symbol, and so is a module's function,
    /// so a change in a function is not a change of the module around it). A definition's lines
    /// include the attributes and doc comments above it. A changed `impl` header (the type, the
    /// trait, the generics, an attribute of the block) changes every definition inside it.
    pub(super) fn changed_symbols(&self, path: &str) -> Vec<&Def<'a>> {
        let Some(defs) = self.defs.get(path) else {
            return Vec::new();
        };
        let file = path.rsplit('/').next().unwrap_or(path);
        let script = crate::Language::of(file).is_some_and(crate::Language::is_script);
        let headers: Vec<LineRange> = self
            .build
            .shapes
            .get(path)
            .into_iter()
            .flat_map(|shape| &shape.impls)
            .filter(|i| self.ranges(path).iter().any(|r| r.overlaps(i.header)))
            .map(|i| i.whole)
            .collect();
        defs.iter()
            .filter(|def| {
                let mut left: Vec<LineRange> = self
                    .ranges(path)
                    .iter()
                    .filter_map(|r| clip(*r, def.range))
                    .collect();
                for inner in defs.iter().filter(|d| nested_in(d, def, script)) {
                    left = subtract(left, inner.range);
                }
                !left.is_empty() || headers.iter().any(|h| strictly_inside(def.range, *h))
            })
            .collect()
    }

    /// Changed lines of `path` on this side that are inside no definition.
    pub(super) fn unattributed(&self, path: &str) -> Vec<LineRange> {
        let mut left = self.ranges(path).to_vec();
        for def in self.defs.get(path).into_iter().flatten() {
            left = subtract(left, def.range);
        }
        left
    }

    /// The file a `mod x;` declaration of `decl_path` names, if it is in the build: the
    /// conventional `x.rs` or `x/mod.rs` next to (or under) the declaring file. A `#[path]`
    /// module is not followed.
    pub(super) fn module_file(&self, decl_path: &str, symbol: &str) -> Option<String> {
        let qname = symbol.strip_prefix(decl_path)?.strip_prefix("::")?;
        let (dir, file) = decl_path.rsplit_once('/').unwrap_or(("", decl_path));
        let base = match file {
            "lib.rs" | "main.rs" | "mod.rs" => dir.to_owned(),
            _ if dir.is_empty() => file.strip_suffix(".rs")?.to_owned(),
            _ => format!("{dir}/{}", file.strip_suffix(".rs")?),
        };
        let rel = qname.replace("::", "/");
        let join = |tail: &str| {
            if base.is_empty() {
                format!("{rel}{tail}")
            } else {
                format!("{base}/{rel}{tail}")
            }
        };
        [join(".rs"), join("/mod.rs")]
            .into_iter()
            .find(|candidate| self.build.claims.contains_key(candidate))
    }

    /// Unresolved calls whose target ends in `name`, in a fixed order, from a file of the same
    /// language family as `path` (Rust, or JavaScript and TypeScript): a method name says nothing
    /// about a call across languages. Never followed further.
    pub(super) fn possible_calls<'s>(
        &'s self,
        name: &str,
        path: &'s str,
    ) -> impl Iterator<Item = &'s &'a RelationClaim> + 's {
        let script = is_script_path(path);
        self.unknown_by_name
            .get(name)
            .into_iter()
            .flatten()
            .filter(move |claim| {
                let from = claim.location.as_ref().map(|l| l.path.as_str());
                from.is_some_and(|p| is_script_path(p) == script)
            })
    }

    pub(super) fn possible_of(&self, claim: &RelationClaim) -> Option<Possible> {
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

    /// A hop over an edge found by text (an event name, a string that names a contract): inferred.
    pub(super) fn inferred_hop(&self, claim: &RelationClaim) -> Option<Hop> {
        self.hop(claim, 1).map(|hop| Hop {
            resolution: "inferred",
            ..hop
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

/// Whether `path` is a JavaScript or TypeScript file.
fn is_script_path(path: &str) -> bool {
    crate::Language::of(path).is_some_and(crate::Language::is_script)
}

/// `x.test.ts`, `x.spec.js`: a test file by the name the common runners look for.
fn is_script_test_name(file: &str) -> bool {
    let mut parts = file.rsplit('.');
    let extension = parts.next().unwrap_or_default();
    let marker = parts.next().unwrap_or_default();
    parts.next().is_some()
        && matches!(marker, "test" | "spec")
        && matches!(extension, "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx")
}
