//! The trace itself: pick the changed symbols and files, walk backwards from each, then fill in
//! the unknown calls from what is left of the budget.

use super::view::{Def, EventSet, View, last_segment};
use super::walk::{Edges, walk};
use super::{
    Budget, Change, ChangedContract, ChangedFile, ChangedSymbol, Gap, MAX_DEPTH, Side,
    TRACE_FORMAT, Trace, TraceConfig, TraceInput, Unattributed,
};
use crate::Build;
use crate::diff::LineRange;
use std::collections::{BTreeMap, BTreeSet};

/// A symbol to trace, and where.
struct Seed<'a> {
    id: &'a str,
    path: &'a str,
    range: LineRange,
    side: Side,
    change: Change,
    module_decl: bool,
}

type Views<'a, 'b> = (&'b View<'a>, &'b View<'a>);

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
        module_decl: def.module_decl,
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
        module_decl: def.module_decl,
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

fn pick<'a, 'b>(views: Views<'a, 'b>, side: Side) -> &'b View<'a> {
    match side {
        Side::Base => views.0,
        Side::Head => views.1,
    }
}

fn symbol_entry(
    seed: &Seed,
    views: Views,
    config: &TraceConfig,
    budget: &mut Budget,
) -> ChangedSymbol {
    let view = pick(views, seed.side);
    let walked = walk(view, seed.id, Edges::Calls, config, budget);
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
        contracts: Vec::new(),
        possible: Vec::new(),
        depth_limited: walked.depth_limited,
        truncated: walked.truncated,
    }
}

/// The events a changed symbol is on one side of. A symbol that exists at head also counts the
/// events it had at base: if it dropped or renamed one, the subscribers (or publishers) of the
/// old event are still at head and are what the change may break.
fn event_set(entry: &ChangedSymbol, views: Views) -> EventSet {
    let mut wanted = EventSet::new();
    pick(views, entry.traced_in).own_events(&entry.symbol, &mut wanted);
    if entry.traced_in == Side::Head {
        views.0.own_events(&entry.symbol, &mut wanted);
    }
    wanted
}

/// The other side of the events the symbol publishes or subscribes. Inferred, one hop, and not
/// followed further: a handler is registered, not called. Nothing at depth 0, like any hop.
fn add_event_hops(entry: &mut ChangedSymbol, views: Views, budget: &mut Budget) {
    let view = pick(views, entry.traced_in);
    let wanted = event_set(entry, views);
    // One more than the budget, to know whether there was more.
    let limit = budget.0.saturating_add(1);
    for claim in view.event_peers(&wanted, &entry.symbol, limit) {
        let Some(hop) = view.inferred_hop(claim) else {
            continue;
        };
        if !budget.take() {
            entry.truncated = true;
            break;
        }
        let range = LineRange {
            start: hop.line_start,
            end: hop.line_end,
        };
        if view.is_test(&hop.path, range) {
            entry.tests.push(hop);
        } else {
            entry.consumers.push(hop);
        }
    }
    entry.consumers.sort();
    entry.tests.sort();
}

/// The contracts a changed symbol names. A symbol that exists at head also lists the ones it
/// named at base and no longer names: the contract is what the change may have cut it from.
/// One hop, inferred, not followed.
fn add_contract_hops(entry: &mut ChangedSymbol, views: Views, budget: &mut Budget) {
    let view = pick(views, entry.traced_in);
    let mut sources = vec![(view, false)];
    if entry.traced_in == Side::Head {
        sources.push((views.0, true));
    }
    let mut named: BTreeSet<String> = BTreeSet::new();
    'sources: for (source, only_dropped) in sources {
        for claim in source.contracts_named_by(&entry.symbol) {
            let to = claim.to.id.as_str();
            if only_dropped && named.contains(to) {
                continue;
            }
            let Some(hop) = source.inferred_hop(claim) else {
                continue;
            };
            if !budget.take() {
                entry.truncated = true;
                break 'sources;
            }
            if !only_dropped {
                named.insert(to.to_owned());
            }
            entry.contracts.push(hop);
        }
    }
    entry.contracts.sort();
}

/// The contracts named on a changed line of a file, outside any symbol: a `const` or `static`
/// (module-level or associated) is no symbol here, so its reference is an edge from the file.
/// As for a symbol, the ones named on a changed base line and no longer at head count too. One
/// hop, inferred, not followed.
fn add_file_contract_hops(entry: &mut ChangedFile, views: Views, budget: &mut Budget) {
    let view = pick(views, entry.traced_in);
    let mut sources = vec![(view, false)];
    if entry.traced_in == Side::Head {
        sources.push((views.0, true));
    }
    let mut named: BTreeSet<String> = BTreeSet::new();
    'sources: for (source, only_dropped) in sources {
        for claim in source.contracts_named_by(&entry.path) {
            let to = claim.to.id.as_str();
            if only_dropped && named.contains(to) {
                continue;
            }
            let Some(hop) = source.inferred_hop(claim).filter(|h| h.touched_by_diff) else {
                continue;
            };
            if !budget.take() {
                entry.truncated = true;
                break 'sources;
            }
            if !only_dropped {
                named.insert(to.to_owned());
            }
            entry.contracts.push(hop);
        }
    }
    entry.contracts.sort();
}

/// Where a changed contract file is traced, and how it changed. A path that is a contract in
/// neither build (plain JSON, or a file that did not parse, which is a gap) is not traced.
fn contract_change(path: &str, views: Views) -> Option<(Side, Change)> {
    let (base, head) = views;
    let (in_base, in_head) = (
        base.build.contracts.contains(path),
        head.build.contracts.contains(path),
    );
    match (in_head, in_base) {
        (true, true) => Some((Side::Head, Change::Modified)),
        (true, false) => Some((Side::Head, Change::Added)),
        (false, true) if !unread_at(head, path) => Some((Side::Base, Change::Removed)),
        _ => None,
    }
}

/// Head has changed lines in `path` but built nothing from it and did not read it as plain JSON:
/// it may still be a contract that head cannot show.
fn unread_at(head: &View, path: &str) -> bool {
    let plain = head
        .build
        .report
        .not_contracts
        .binary_search_by(|p| p.as_str().cmp(path))
        .is_ok();
    !head.ranges(path).is_empty() && !head.build.claims.contains_key(path) && !plain
}

fn changed_contracts(input: &TraceInput, views: Views) -> Vec<ChangedContract> {
    input
        .changes
        .keys()
        .filter_map(|path| {
            let (side, change) = contract_change(path, views)?;
            Some(ChangedContract {
                path: path.clone(),
                change,
                traced_in: side,
                revision: pick(views, side).build.revision.as_str().to_owned(),
                consumers: Vec::new(),
                tests: Vec::new(),
                truncated: false,
            })
        })
        .collect()
}

/// The code and the contracts that name a changed contract, one hop, inferred. A contract that
/// is at head also lists what named it at base and no longer reaches it: a literal of its old
/// `$id` still names the old id, so the edge is gone at head while the code is not.
fn add_contract_consumers(entry: &mut ChangedContract, views: Views, budget: &mut Budget) {
    let view = pick(views, entry.traced_in);
    let mut sources = vec![(view, false)];
    if entry.traced_in == Side::Head {
        sources.push((views.0, true));
    }
    let mut named: BTreeSet<String> = BTreeSet::new();
    'sources: for (source, only_dropped) in sources {
        // One more than the budget, to know whether there was more.
        let limit = budget.0.saturating_add(1);
        for claim in source.contract_consumers(&entry.path, limit) {
            let from = claim.from.id.as_str();
            if only_dropped && named.contains(from) {
                continue;
            }
            let Some(hop) = source.inferred_hop(claim) else {
                continue;
            };
            if !budget.take() {
                entry.truncated = true;
                break 'sources;
            }
            if !only_dropped {
                named.insert(from.to_owned());
            }
            let range = LineRange {
                start: hop.line_start,
                end: hop.line_end,
            };
            if source.is_test(&hop.path, range) {
                entry.tests.push(hop);
            } else {
                entry.consumers.push(hop);
            }
        }
    }
    entry.consumers.sort();
    entry.tests.sort();
}

/// Lists the unresolved calls that may reach the symbol, as far as the budget goes.
fn fill_possible(entry: &mut ChangedSymbol, views: Views, budget: &mut Budget) {
    let view = pick(views, entry.traced_in);
    for claim in view.possible_calls(&entry.name, &entry.path) {
        if !budget.take() {
            entry.truncated = true;
            break;
        }
        entry.possible.extend(view.possible_of(claim));
    }
    let wanted = event_set(entry, views);
    let limit = budget.0.saturating_add(1);
    for claim in view.event_unknowns(&wanted, &entry.symbol, limit) {
        if !budget.take() {
            entry.truncated = true;
            break;
        }
        entry.possible.extend(view.possible_of(claim));
    }
    entry.possible.sort();
}

/// A file to trace importers of, and why.
struct FileSeed {
    side: Side,
    change: Change,
    /// The `mod x;` declaration that named it, for a file that is not itself in the diff.
    declared_by: Option<String>,
}

/// Which build a changed file is traced in, and how it changed.
fn classify(path: &str, views: Views) -> Option<(Side, Change)> {
    let (base, head) = views;
    let in_base = base.build.claims.contains_key(path);
    match (head.build.claims.contains_key(path), in_base) {
        (true, true) => Some((Side::Head, Change::Modified)),
        (true, false) if base.ranges(path).is_empty() => Some((Side::Head, Change::Added)),
        (true, false) => Some((Side::Head, Change::Modified)),
        (false, true) if head.ranges(path).is_empty() => Some((Side::Base, Change::Removed)),
        (false, _) => None,
    }
}

/// The changed files, and the files that changed `mod x;` declarations name.
fn file_seeds(
    views: Views,
    changes: &BTreeMap<String, crate::FileChange>,
    seeds: &BTreeMap<&str, Seed>,
) -> BTreeMap<String, FileSeed> {
    let mut targets = BTreeMap::new();
    for path in changes.keys() {
        // A contract file is traced as a contract, not as a Rust file.
        if views.0.build.contracts.contains(path) || views.1.build.contracts.contains(path) {
            continue;
        }
        if let Some((side, change)) = classify(path, views) {
            let seed = FileSeed {
                side,
                change,
                declared_by: None,
            };
            targets.insert(path.clone(), seed);
        }
    }
    for seed in seeds.values().filter(|s| s.module_decl) {
        let declared = pick(views, seed.side).module_file(seed.path, seed.id);
        if let Some(file) = declared {
            targets.entry(file).or_insert(FileSeed {
                side: seed.side,
                change: seed.change,
                declared_by: Some(seed.id.to_owned()),
            });
        }
    }
    targets
}

/// Changed lines that sit in no definition, on each side that was built.
fn unattributed(path: &str, views: Views) -> Vec<Unattributed> {
    let mut found = Vec::new();
    for (side, view) in [(Side::Base, views.0), (Side::Head, views.1)] {
        if !view.build.claims.contains_key(path) {
            continue;
        }
        found.extend(view.unattributed(path).into_iter().map(|r| Unattributed {
            side,
            line_start: r.start,
            line_end: r.end,
        }));
    }
    found
}

fn file_entry(
    path: &str,
    target: &FileSeed,
    views: Views,
    config: &TraceConfig,
    budget: &mut Budget,
) -> ChangedFile {
    let view = pick(views, target.side);
    let walked = walk(view, path, Edges::Imports, config, budget);
    ChangedFile {
        path: path.to_owned(),
        change: target.change,
        traced_in: target.side,
        revision: view.build.revision.as_str().to_owned(),
        declared_by: target.declared_by.clone(),
        unattributed: unattributed(path, views),
        importers: walked.consumers,
        contracts: Vec::new(),
        tests: walked.tests,
        depth_limited: walked.depth_limited,
        truncated: walked.truncated,
    }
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
            let plain_json = build.report.is_plain_json(path);
            if !lines.is_empty() && !build.claims.contains_key(path) && !plain_json {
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
/// `config.max_depth` is clamped to [`MAX_DEPTH`].
#[must_use]
pub fn trace(input: &TraceInput, config: &TraceConfig) -> Trace {
    let config = TraceConfig {
        max_depth: config.max_depth.min(MAX_DEPTH),
        ..*config
    };
    let base = View::new(Side::Base, input.base, input.changes);
    let head = View::new(Side::Head, input.head, input.changes);
    let mut budget = Budget(config.max_hops);
    let views = (&base, &head);
    let seeds = seeds(&base, &head);
    // Resolved edges first: the unknown ones get what is left.
    let mut changed_symbols: Vec<ChangedSymbol> = seeds
        .values()
        .map(|seed| symbol_entry(seed, views, &config, &mut budget))
        .collect();
    let mut changed_files: Vec<ChangedFile> = file_seeds(views, input.changes, &seeds)
        .iter()
        .map(|(path, target)| file_entry(path, target, views, &config, &mut budget))
        .collect();
    // Event hops are inferred: they get what the resolved walks left, and come before the
    // unknown ones.
    let mut changed_contracts = changed_contracts(input, views);
    if config.max_depth > 0 {
        for entry in &mut changed_symbols {
            add_event_hops(entry, views, &mut budget);
        }
        // Contract hops are inferred too: the same place in the budget, after the events.
        for entry in &mut changed_symbols {
            add_contract_hops(entry, views, &mut budget);
        }
        for entry in &mut changed_files {
            add_file_contract_hops(entry, views, &mut budget);
        }
        for entry in &mut changed_contracts {
            add_contract_consumers(entry, views, &mut budget);
        }
    }
    for entry in &mut changed_symbols {
        fill_possible(entry, views, &mut budget);
    }
    Trace {
        format: TRACE_FORMAT,
        base: input.base.revision.as_str().to_owned(),
        head: input.head.revision.as_str().to_owned(),
        max_depth: config.max_depth,
        max_hops: config.max_hops,
        changed_symbols,
        changed_files,
        changed_contracts,
        unanalyzed: gaps(input),
    }
}
