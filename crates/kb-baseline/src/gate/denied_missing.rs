//! A record the caller may not see and a record that does not exist must look the same.
//!
//! The two outputs answer the same query. Apart from `measurements` (latency and cost differ from run
//! to run) they must be equal, field by field: items, gaps, counts and text. Any difference tells the
//! reader which case they are in.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::{Gate, Violation};
use crate::review_output::ReviewOutput;

/// Fields that may differ between two runs of the same query.
const IGNORED: [&str; 1] = ["measurements"];

/// `denied_at` is the position of the denied run. A violation is reported at it, once per field that
/// differs.
pub fn check(denied_at: usize, denied: &ReviewOutput, missing: &ReviewOutput) -> Vec<Violation> {
    let (Some(denied), Some(missing)) = (fields(denied), fields(missing)) else {
        return vec![Violation::new(
            Gate::DeniedMissing,
            format!("runs[{denied_at}]"),
        )];
    };
    let names: BTreeSet<&String> = denied.keys().chain(missing.keys()).collect();
    names
        .into_iter()
        .filter(|name| denied.get(*name) != missing.get(*name))
        .map(|name| Violation::new(Gate::DeniedMissing, format!("runs[{denied_at}].{name}")))
        .collect()
}

fn fields(output: &ReviewOutput) -> Option<Map<String, Value>> {
    let Value::Object(mut map) = serde_json::to_value(output).ok()? else {
        return None;
    };
    for name in IGNORED {
        map.remove(name);
    }
    Some(map)
}
