//! The trace itself: pick the changed symbols and files, walk backwards from each.

use super::view::{Def, View, last_segment};
use super::{
    Budget, Change, ChangedFile, ChangedSymbol, Gap, Possible, Side, TRACE_FORMAT, Trace,
    TraceConfig, TraceInput, Walked,
};
use crate::Build;
use crate::diff::LineRange;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
enum Edges {
    Calls,
    Imports,
}

/// Follows incoming edges from `seed` (a symbol id for calls, a path for imports), breadth
/// first, each node once. Hops into a node already reached are still listed (another call site)
/// but the node is not walked again, so a cycle ends.
fn walk(
    view: &View,
    seed: &str,
    edges: Edges,
    config: &TraceConfig,
    budget: &mut Budget,
) -> Walked {
    let incoming = |id: &str| match edges {
        Edges::Calls => view.calls_into(id),
        Edges::Imports => view.imports_of(id),
    };
    let followed = match edges {
        Edges::Calls => "symbol",
        Edges::Imports => "file",
    };
    let mut out = Walked::default();
    let mut seen = BTreeSet::from([seed.to_owned()]);
    let mut frontier = vec![seed.to_owned()];
    for depth in 1..=config.max_depth {
        let mut next = BTreeSet::new();
        for node in &frontier {
            for claim in incoming(node) {
                let Some(hop) = view.hop(claim, depth) else {
                    continue;
                };
                if !budget.take() {
                    out.truncated = true;
                    return out;
                }
                if seen.insert(hop.consumer.id.clone()) && hop.consumer.kind == followed {
                    next.insert(hop.consumer.id.clone());
                }
                let range = LineRange {
                    start: hop.line_start,
                    end: hop.line_end,
                };
                if view.is_test(&hop.path, range) {
                    out.tests.push(hop);
                } else {
                    out.consumers.push(hop);
                }
            }
        }
        frontier = next.into_iter().collect();
    }
    out.depth_limited = frontier.iter().any(|node| !incoming(node).is_empty());
    out.consumers.sort();
    out.tests.sort();
    out
}

/// A symbol to trace, and where.
struct Seed<'a> {
    id: &'a str,
    path: &'a str,
    range: LineRange,
    side: Side,
    change: Change,
}

/// Whether `build` has a definition `id` in `path`.
fn find<'a, 'b>(view: &'b View<'a>, path: &str, id: &str) -> Option<&'b Def<'a>> {
    view.defs.get(path)?.iter().find(|def| def.id == id)
}

/// A symbol whose definition holds a changed head line. Traced at head.
fn head_seed<'a>(base: &View, path: &'a str, def: &Def<'a>) -> Seed<'a> {
    let known = base.build.claims.contains_key(path) || base.ranges(path).is_empty();
    let change = if find(base, path, def.id).is_some() || !known {
        Change::Modified
    } else {
        Change::Added
    };
    Seed {
        id: def.id,
        path,
        range: def.range,
        side: Side::Head,
        change,
    }
}

/// A symbol whose definition holds a changed base line and none at head. It is still at head
/// (only lines were deleted from it), or it is gone: deleted, renamed or moved. When head has no
/// claims for the path, a missing definition is not a deletion: the file did not build.
fn base_seed<'a>(head: &View, path: &'a str, def: &Def<'a>) -> Option<Seed<'a>> {
    let (range, side, change) = match find(head, path, def.id) {
        Some(now) => (now.range, Side::Head, Change::Modified),
        None if head.build.claims.contains_key(path) || head.ranges(path).is_empty() => {
            (def.range, Side::Base, Change::Removed)
        }
        None => return None,
    };
    Some(Seed {
        id: def.id,
        path,
        range,
        side,
        change,
    })
}

fn seeds<'a>(base: &'a View, head: &'a View) -> BTreeMap<&'a str, Seed<'a>> {
    let mut seeds = BTreeMap::new();
    for path in head.changes.keys().map(String::as_str) {
        for def in head.changed_symbols(path) {
            seeds.insert(def.id, head_seed(base, path, def));
        }
        for def in base.changed_symbols(path) {
            if !seeds.contains_key(def.id)
                && let Some(seed) = base_seed(head, path, def)
            {
                seeds.insert(def.id, seed);
            }
        }
    }
    seeds
}

fn symbol_entry(
    seed: &Seed,
    views: (&View, &View),
    config: &TraceConfig,
    budget: &mut Budget,
) -> ChangedSymbol {
    let view = match seed.side {
        Side::Head => views.1,
        Side::Base => views.0,
    };
    let walked = walk(view, seed.id, Edges::Calls, config, budget);
    let mut truncated = walked.truncated;
    let mut possible: Vec<Possible> = Vec::new();
    for found in view.possible(last_segment(seed.id)) {
        if budget.take() {
            possible.push(found);
        } else {
            truncated = true;
            break;
        }
    }
    possible.sort();
    ChangedSymbol {
        symbol: seed.id.to_owned(),
        name: last_segment(seed.id).to_owned(),
        path: seed.path.to_owned(),
        change: seed.change,
        traced_in: seed.side,
        revision: view.build.revision.as_str().to_owned(),
        line_start: seed.range.start,
        line_end: seed.range.end,
        consumers: walked.consumers,
        tests: walked.tests,
        possible,
        depth_limited: walked.depth_limited,
        truncated,
    }
}

fn file_entry(
    path: &str,
    views: (&View, &View),
    config: &TraceConfig,
    budget: &mut Budget,
) -> Option<ChangedFile> {
    let (base, head) = views;
    let in_base = base.build.claims.contains_key(path);
    let (side, change) = match (head.build.claims.contains_key(path), in_base) {
        (true, true) => (Side::Head, Change::Modified),
        (true, false) if base.ranges(path).is_empty() => (Side::Head, Change::Added),
        (true, false) => (Side::Head, Change::Modified),
        (false, true) if head.ranges(path).is_empty() => (Side::Base, Change::Removed),
        (false, _) => return None,
    };
    let view = if side == Side::Head { head } else { base };
    let walked = walk(view, path, Edges::Imports, config, budget);
    Some(ChangedFile {
        path: path.to_owned(),
        change,
        traced_in: side,
        revision: view.build.revision.as_str().to_owned(),
        importers: walked.consumers,
        tests: walked.tests,
        depth_limited: walked.depth_limited,
        truncated: walked.truncated,
    })
}

/// Why `build` has no claims for `path`.
fn why(build: &Build, path: &str) -> String {
    let report = &build.report;
    if let Some(error) = report.parse_errors.iter().find(|e| e.path == path) {
        format!("the file did not parse ({:?})", error.reason)
    } else if report.skipped_too_large.iter().any(|p| p == path) {
        "the file is over the size limit".to_owned()
    } else if report.overflow.iter().any(|p| p == path) {
        "the file has more claims than one item may hold".to_owned()
    } else {
        "the file was not built".to_owned()
    }
}

fn gaps(input: &TraceInput) -> Vec<Gap> {
    let mut found = input.gaps.clone();
    for (path, change) in input.changes {
        for (side, build, lines) in [
            (Side::Base, input.base, &change.base),
            (Side::Head, input.head, &change.head),
        ] {
            if !lines.is_empty() && !build.claims.contains_key(path) {
                found.push(Gap {
                    path: path.clone(),
                    side: Some(side),
                    reason: why(build, path),
                });
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Traces `input.changes` to their consumers. See the module documentation of [`crate::trace`].
#[must_use]
pub fn trace(input: &TraceInput, config: &TraceConfig) -> Trace {
    let base = View::new(Side::Base, input.base, input.changes);
    let head = View::new(Side::Head, input.head, input.changes);
    let mut budget = Budget(config.max_hops);
    let views = (&base, &head);
    let changed_symbols = seeds(&base, &head)
        .values()
        .map(|seed| symbol_entry(seed, views, config, &mut budget))
        .collect();
    let changed_files = input
        .changes
        .keys()
        .filter_map(|path| file_entry(path, views, config, &mut budget))
        .collect();
    Trace {
        format: TRACE_FORMAT,
        base: input.base.revision.as_str().to_owned(),
        head: input.head.revision.as_str().to_owned(),
        max_depth: config.max_depth,
        max_hops: config.max_hops,
        changed_symbols,
        changed_files,
        unanalyzed: gaps(input),
    }
}
