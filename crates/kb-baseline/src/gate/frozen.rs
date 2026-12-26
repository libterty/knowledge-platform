//! Every run of a case must use the settings the case froze, or its comparison means nothing.
//!
//! A run whose `frozen`, `as_of` or `diff` differ from `case.json`, that names another case, or a
//! `kb` run that does not pin the case's snapshot, is `run_invalid`.

use super::{Gate, Violation};
use crate::case::Case;
use crate::review_output::{Diff, ReviewOutput, Setup};

pub fn check(case: &Case, runs: &[ReviewOutput]) -> Vec<Violation> {
    let diff = Diff {
        base: case.base.clone(),
        head: case.head.clone(),
    };
    let mut found = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let snapshot_ok = run.setup != Setup::Kb || run.snapshot.as_deref() == Some(&case.snapshot);
        let checks = [
            ("case", run.case == case.id),
            ("frozen", run.frozen == case.frozen),
            ("as_of", run.as_of == case.as_of),
            ("diff", run.diff == diff),
            ("snapshot", snapshot_ok),
        ];
        for (field, holds) in checks {
            if !holds {
                found.push(Violation::new(
                    Gate::Frozen,
                    format!("runs[{index}].{field}"),
                ));
            }
        }
    }
    found
}
