// Denied and missing look the same (#73). For every corpus case that holds a record the internal
// recipients may not see, `prepare` writes the same files whether the record exists (denied) or was
// deleted from the case (missing), and the loopback stub answers both states with the same bytes.
// The stub check is `scripts/kb_stub.py --denied-missing`; with KB_SELFTEST_RCR_CHECKOUT set it also
// runs the real transport script and `kb-check` of a repo-context-review test build.
// Helpers outside the test function are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use common::{case_dir, copy_dir_to, crate_dir, edit_json, run_bin, tempdir};
use kb_baseline::case::LoadedCase;
use kb_baseline::visibility::can_see;

/// The evidence ids the internal recipients of the case may not see.
fn denied_ids(id: &str) -> BTreeSet<String> {
    let case = LoadedCase::load(&case_dir(id)).expect("loads");
    let internal = &case.case.audience.internal_recipients;
    case.external
        .evidence
        .iter()
        .filter(|record| !can_see(record, case.external.epoch_of(record), internal))
        .map(|record| record.evidence_id.clone())
        .collect()
}

fn prepare(cases: &Path, out: &Path) {
    let result = run_bin(&["prepare", cases.to_str().unwrap(), out.to_str().unwrap()]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

// Denied and missing look the same (#73). For every corpus case that holds a record the internal
// recipients may not see, `prepare` writes the same files whether the record exists (denied) or was
// deleted from the case (missing), and the loopback stub answers both states with the same bytes.
// The stub check is `scripts/kb_stub.py --denied-missing`; with KB_SELFTEST_RCR_CHECKOUT set it also
// runs the real transport script and `kb-check` of a repo-context-review test build.
// Helpers outside /// Writes the denied copy of every case that has a denied record and a missing copy without it;
/// returns those cases with the denied ids.
fn write_pairs(root: &Path) -> Vec<(String, BTreeSet<String>)> {
    let cases = crate_dir().join("fixtures/cases");
    let mut pairs = Vec::new();
    for entry in std::fs::read_dir(&cases).expect("read_dir") {
        let id = entry
            .expect("entry")
            .file_name()
            .into_string()
            .expect("utf8");
        let denied = denied_ids(&id);
        if denied.is_empty() {
            continue;
        }
        copy_dir_to(&case_dir(&id), &root.join("denied-cases").join(&id));
        let missing_case = root.join("missing-cases").join(&id);
        copy_dir_to(&case_dir(&id), &missing_case);
        edit_json(&missing_case.join("external.json"), |external| {
            external["evidence"]
                .as_array_mut()
                .expect("evidence")
                .retain(|record| !denied.contains(record["evidence_id"].as_str().expect("id")));
        });
        pairs.push((id, denied));
    }
    pairs
}

/// The stub (and with KB_SELFTEST_RCR_CHECKOUT the real transport) answers both states alike.
fn stub_answers_alike(id: &str, denied_input: &Path, missing_input: &Path) {
    let done = Command::new("python3")
        .arg("-I")
        .arg(crate_dir().join("scripts/kb_stub.py"))
        .arg("--denied-missing")
        .arg(denied_input)
        .arg(missing_input)
        .output()
        .expect("spawn python3");
    assert!(
        done.status.success(),
        "{id}: {}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
    // Shown with --nocapture, so a run with KB_SELFTEST_RCR_CHECKOUT can confirm the real level ran.
    print!("{}", String::from_utf8_lossy(&done.stdout));
}

#[test]
fn a_denied_record_and_a_missing_one_get_the_same_prepared_files_and_stub_answers() {
    let (_guard, root) = tempdir();
    let pairs = write_pairs(&root);
    // A corpus without such a case would pass without checking anything.
    assert!(!pairs.is_empty(), "no corpus case has a denied record");
    prepare(&root.join("denied-cases"), &root.join("denied-out"));
    prepare(&root.join("missing-cases"), &root.join("missing-out"));
    for (id, denied) in &pairs {
        let denied_dir = root.join("denied-out").join(id).join("kb");
        let missing_dir = root.join("missing-out").join(id).join("kb");
        for name in ["input.json", "diff.patch", "run.template.json"] {
            assert_eq!(
                std::fs::read(denied_dir.join(name)).expect("read denied"),
                std::fs::read(missing_dir.join(name)).expect("read missing"),
                "{id}: {name} tells a denied record ({denied:?}) from a missing one"
            );
        }
        stub_answers_alike(
            id,
            &denied_dir.join("input.json"),
            &missing_dir.join("input.json"),
        );
    }
}
