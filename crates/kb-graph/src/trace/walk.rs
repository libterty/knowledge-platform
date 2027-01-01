//! The backwards walk over resolved edges.

use super::view::View;
use super::{Budget, TraceConfig, Walked};
use crate::diff::LineRange;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub(super) enum Edges {
    Calls,
    Imports,
}

/// Follows incoming edges from `seed` (a symbol id for calls, a path for imports), breadth
/// first, each node once. Hops into a node already reached are still listed (another call site)
/// but the node is not walked again, so a cycle ends. It stops at `max_depth`, when nothing is
/// left to follow, or when the budget is spent; the result is sorted in every case.
pub(super) fn walk(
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
    'levels: for depth in 1..=config.max_depth {
        if frontier.is_empty() {
            break;
        }
        let mut next = BTreeSet::new();
        for node in &frontier {
            for claim in incoming(node) {
                let Some(hop) = view.hop(claim, depth) else {
                    continue;
                };
                if !budget.take() {
                    out.truncated = true;
                    break 'levels;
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
    out.depth_limited = !out.truncated && frontier.iter().any(|node| !incoming(node).is_empty());
    out.consumers.sort();
    out.tests.sort();
    out
}
