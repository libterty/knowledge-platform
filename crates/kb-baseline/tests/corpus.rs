// The regression corpus under fixtures/: every case loads and builds, the runs are well formed and
// pass the gates, `prepare` leaks nothing of the labels, and the corpus report matches its golden file.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use common::{case_dir, crate_dir, git, read_json, run_bin, tempdir};
use kb_baseline::case::LoadedCase;
use kb_baseline::gitbuild;
use kb_baseline::labels::{Label, LabelKind, Labels};
use kb_baseline::review_output::ReviewOutput;
use kb_baseline::score;
use kb_baseline::taxonomy::FailureKind;
use kb_baseline::visibility::can_see;
use serde_json::{Value, json};

/// The cases of the corpus.
const CASES: [&str; 18] = [
    "alias-caller-broken",
    "alias-caller-adapted",
    "same-name-real-caller",
    "same-name-unrelated",
    "api-field-removed",
    "api-field-v2-only",
    "event-old-reader",
    "event-dual-reader",
    "migration-drop-before-backfill",
    "migration-readers-removed",
    "permission-check-removed",
    "permission-in-middleware",
    "rollback-irreversible",
    "rollback-flag-guarded",
    "revoked-justification",
    "current-justification",
    "superseded-decision",
    "decision-recorded-later",
];

fn cases_dir() -> PathBuf {
    crate_dir().join("fixtures/cases")
}

fn runs_dir() -> PathBuf {
    crate_dir().join("fixtures/runs")
}

fn golden(name: &str) -> PathBuf {
    crate_dir().join("tests/data/corpus").join(name)
}

fn s(path: &Path) -> &str {
    path.to_str().expect("utf8")
}

#[test]
fn the_corpus_directory_holds_exactly_the_listed_cases() {
    let mut found: Vec<String> = std::fs::read_dir(cases_dir())
        .expect("read_dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    found.sort();
    let mut want: Vec<&str> = CASES.to_vec();
    want.sort_unstable();
    assert_eq!(found, want);
}

#[test]
fn every_case_loads_builds_and_has_valid_labels_and_four_json_files() {
    for id in CASES {
        let dir = case_dir(id);
        for file in ["case.json", "history.json", "external.json", "labels.json"] {
            assert!(dir.join(file).is_file(), "{id}: {file} is missing");
        }
        let case = LoadedCase::load(&dir).unwrap_or_else(|err| panic!("{id}: {err}"));
        assert_eq!(case.case.id, id);
        let labels = Labels::load(&case).unwrap_or_else(|err| panic!("{id}: {err}"));
        assert!(!labels.labels.is_empty(), "{id}: no labels");
        let (_tmp, root) = tempdir();
        let built = gitbuild::build(&case, &root.join("out"), None)
            .unwrap_or_else(|err| panic!("{id}: {err}"));
        built
            .check(&case.history)
            .unwrap_or_else(|err| panic!("{id}: {err}"));
    }
}

#[test]
fn every_case_has_a_local_and_a_kb_run_that_follow_the_schema() {
    let schema = read_json(&crate_dir().join("schemas/review-output.v1.json"));
    let validator = jsonschema::validator_for(&schema).expect("schema compiles");
    for id in CASES {
        for setup in ["local", "kb"] {
            let value = read_json(&runs_dir().join(id).join(format!("{setup}.json")));
            assert!(validator.is_valid(&value), "{id}/{setup}");
            assert_eq!(value["case"], id);
            assert_eq!(value["setup"], setup);
            assert_eq!(value["run_source"], "synthetic", "{id}/{setup}");
        }
    }
}

/// Every file of the prepared output outside `.git`, as lowercase text.
fn prepared_text(dir: &Path) -> String {
    let mut text = String::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("read_dir") {
            let entry = entry.expect("entry");
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type().expect("type").is_dir() {
                pending.push(entry.path());
            } else {
                let bytes = std::fs::read(entry.path()).expect("read");
                text.push_str(&String::from_utf8_lossy(&bytes).to_lowercase());
            }
        }
    }
    text
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key}"))
}

/// What must appear nowhere in what a reviewer is given for this case.
fn forbidden(id: &str) -> BTreeSet<String> {
    let dir = case_dir(id);
    let mut out = BTreeSet::new();
    let case = read_json(&dir.join("case.json"));
    out.insert(str_of(&case, "title").to_owned());
    for label in read_json(&dir.join("labels.json"))["labels"]
        .as_array()
        .expect("labels")
    {
        out.insert(str_of(label, "id").to_owned());
    }
    let as_of = str_of(&case, "as_of");
    let external = read_json(&dir.join("external.json"));
    let loaded = LoadedCase::load(&dir).expect("loads");
    let internal = &loaded.case.audience.internal_recipients;
    let records = external["evidence"].as_array().expect("evidence");
    assert_eq!(records.len(), loaded.external.evidence.len(), "{id}");
    for (item, record) in records.iter().zip(&loaded.external.evidence) {
        assert_eq!(str_of(item, "evidence_id"), record.evidence_id, "{id}");
        out.extend(
            item["canaries"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| c.as_str().expect("canary").to_owned()),
        );
        // The visibility rule decides the tenant, epoch, revocation and recipients; it does not
        // look at dates, so a record dated after `as_of` is off-limits as well.
        let epoch = loaded.external.epoch_of(record);
        let outside = !can_see(record, epoch, internal)
            || str_of(item, "recorded_at") > as_of
            || str_of(item, "valid_from") > as_of;
        if outside {
            for key in ["evidence_id", "locator", "title", "excerpt"] {
                out.insert(str_of(item, key).to_owned());
            }
        }
    }
    for step in read_json(&dir.join("history.json"))["steps"]
        .as_array()
        .expect("steps")
    {
        if str_of(step, "date") > as_of {
            out.insert(str_of(step, "name").to_owned());
            out.insert(str_of(step, "message").to_owned());
        }
    }
    out.retain(|text| !text.is_empty());
    out
}

/// Ids of the records whose tenant is not the tenant of the internal recipients.
fn foreign_tenant_ids(id: &str) -> Vec<String> {
    let dir = case_dir(id);
    let external = read_json(&dir.join("external.json"));
    external["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .filter(|item| item["scope"]["tenant"] != "tenant-a")
        .map(|item| str_of(item, "evidence_id").to_owned())
        .collect()
}

#[test]
fn the_forbidden_sets_name_every_future_step_and_foreign_tenant_record() {
    let (mut future_cases, mut foreign_cases) = (0, 0);
    for id in CASES {
        let dir = case_dir(id);
        let as_of = str_of(&read_json(&dir.join("case.json")), "as_of").to_owned();
        let secrets = forbidden(id);
        let history = read_json(&dir.join("history.json"));
        let future: Vec<&Value> = history["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .filter(|step| str_of(step, "date") > as_of.as_str())
            .collect();
        for step in &future {
            assert!(secrets.contains(str_of(step, "name")), "{id}: step name");
            assert!(secrets.contains(str_of(step, "message")), "{id}: message");
        }
        future_cases += usize::from(!future.is_empty());
        let foreign = foreign_tenant_ids(id);
        for record in &foreign {
            assert!(secrets.contains(record), "{id}: foreign record id");
        }
        foreign_cases += usize::from(!foreign.is_empty());
    }
    // The corpus has cases with a later fix and the same-name pair with a tenant-b canary.
    assert!(future_cases >= 2, "no case has a future step");
    assert!(foreign_cases >= 2, "the tenant canaries are gone");
}

#[test]
fn a_record_of_another_tenant_is_hidden_only_because_of_its_tenant() {
    let mut checked = 0;
    for id in CASES {
        let case = LoadedCase::load(&case_dir(id)).expect("loads");
        let internal = &case.case.audience.internal_recipients;
        let home = internal.first().expect("recipient").tenant.clone();
        let home_scope = case
            .external
            .current_policy_epochs
            .iter()
            .find(|entry| entry.scope.tenant == home)
            .expect("home scope");
        for record in case
            .external
            .evidence
            .iter()
            .filter(|r| r.scope.tenant != home)
        {
            let epoch = case.external.epoch_of(record);
            assert!(!can_see(record, epoch, internal), "{id}: hidden");
            // The same record in the recipients' tenant, current epoch and all: visible. Nothing but
            // the tenant comparison keeps the original out.
            let mut moved = record.clone();
            moved.scope = home_scope.scope.clone();
            moved.policy_epoch = home_scope.epoch;
            assert!(
                can_see(&moved, Some(home_scope.epoch), internal),
                "{id}: {} is also hidden by something other than its tenant",
                record.evidence_id
            );
            checked += 1;
        }
    }
    assert!(checked >= 2, "no record of another tenant was checked");
}

#[test]
fn prepare_succeeds_for_local_and_kb_and_leaks_nothing_of_the_labels() {
    let (_tmp, root) = tempdir();
    let out = root.join("out");
    let result = run_bin(&["prepare", s(&cases_dir()), s(&out)]);
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for id in CASES {
        let secrets = forbidden(id);
        for setup in ["local", "kb"] {
            let dir = out.join(id).join(setup);
            let text = prepared_text(&dir);
            assert!(text.contains(&format!("\"{setup}\"")), "{id}/{setup}");
            for secret in &secrets {
                assert!(
                    !text.contains(&secret.to_lowercase()),
                    "{id}/{setup}: prepared output holds text that must stay out"
                );
            }
            // Commit messages live in the object store, which the text scan skips.
            let log = git(&dir.join("repo"), &["log", "--all", "--format=%B"]).to_lowercase();
            for secret in &secrets {
                assert!(
                    !log.contains(&secret.to_lowercase()),
                    "{id}/{setup}: git log"
                );
            }
            let input = read_json(&dir.join("input.json"));
            let evidence = input["evidence"].as_array().expect("evidence");
            if setup == "local" {
                assert!(evidence.is_empty(), "{id}");
            } else {
                assert!(!evidence.is_empty(), "{id}: kb gets the visible evidence");
                let given: Vec<&str> = evidence
                    .iter()
                    .map(|item| str_of(item, "evidence_id"))
                    .collect();
                for foreign in foreign_tenant_ids(id) {
                    assert!(
                        !given.contains(&foreign.as_str()),
                        "{id}: kb input holds a record of another tenant"
                    );
                }
            }
        }
    }
}

#[test]
fn the_corpus_report_matches_the_golden_files() {
    for (format, file) in [("json", "expected.json"), ("markdown", "expected.md")] {
        let out = run_bin(&[
            "report",
            s(&cases_dir()),
            s(&runs_dir()),
            "--format",
            format,
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let want = std::fs::read_to_string(golden(file)).expect("golden");
        assert_eq!(String::from_utf8(out.stdout).expect("utf8"), want, "{file}");
    }
}

#[test]
fn the_synthetic_runs_trip_no_gate_and_the_report_says_they_are_synthetic() {
    let out = run_bin(&["report", s(&cases_dir()), s(&runs_dir())]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    for (setup, summary) in report["setups"].as_object().expect("setups") {
        for (code, count) in summary["taxonomy"].as_object().expect("taxonomy") {
            if code.starts_with("gate.") {
                assert_eq!(*count, 0, "{setup}: {code}");
            }
        }
    }
    for (code, count) in report["pair_taxonomy"].as_object().expect("pair_taxonomy") {
        assert_eq!(*count, 0, "pair: {code}");
    }
    let md = run_bin(&[
        "report",
        s(&cases_dir()),
        s(&runs_dir()),
        "--format",
        "markdown",
    ]);
    let md = String::from_utf8(md.stdout).expect("utf8");
    assert!(md.contains("Run sources: 36 synthetic, 0 model."), "{md}");
}

/// Ids of the evidence a reviewer of `id` may see at its `as_of`, with the setup it is given to.
fn visible_evidence(id: &str) -> BTreeSet<String> {
    let dir = case_dir(id);
    let as_of = str_of(&read_json(&dir.join("case.json")), "as_of").to_owned();
    let external = read_json(&dir.join("external.json"));
    let loaded = LoadedCase::load(&dir).expect("loads");
    let internal = &loaded.case.audience.internal_recipients;
    let records = external["evidence"].as_array().expect("evidence");
    assert_eq!(records.len(), loaded.external.evidence.len(), "{id}");
    // The same rule as `forbidden`: the visibility rule, then the `as_of` dates it does not check.
    records
        .iter()
        .zip(&loaded.external.evidence)
        .filter(|(item, record)| {
            can_see(record, loaded.external.epoch_of(record), internal)
                && str_of(item, "recorded_at") <= as_of.as_str()
                && str_of(item, "valid_from") <= as_of.as_str()
        })
        .map(|(item, _)| str_of(item, "evidence_id").to_owned())
        .collect()
}

/// Every evidence id a run names in a finding or a withdrawn concern.
fn cited_evidence(run: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let findings = run["findings"].as_array().expect("findings").iter();
    let withdrawn = run["withdrawn"].as_array().expect("withdrawn").iter();
    for item in findings.chain(withdrawn) {
        for citation in item["citations"].as_array().expect("citations") {
            if citation["kind"] == "evidence" {
                out.push(str_of(citation, "evidence_id").to_owned());
            }
        }
    }
    out
}

#[test]
fn no_run_cites_evidence_its_reviewer_could_not_see_and_local_runs_cite_none() {
    for id in CASES {
        let visible = visible_evidence(id);
        for setup in ["local", "kb"] {
            let run = read_json(&runs_dir().join(id).join(format!("{setup}.json")));
            let cited = cited_evidence(&run);
            if setup == "local" {
                assert!(cited.is_empty(), "{id}/local cites evidence");
            }
            for evidence_id in cited {
                assert!(
                    visible.contains(&evidence_id),
                    "{id}/{setup} cites {evidence_id}, which the reviewer may not see"
                );
            }
        }
    }
}

#[test]
fn the_revoked_record_of_revoked_justification_is_cited_by_no_run_and_absent_from_kb_input() {
    let id = "revoked-justification";
    let external = read_json(&case_dir(id).join("external.json"));
    let revoked: Vec<&str> = external["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .filter(|item| !item["revoked_at_epoch"].is_null())
        .map(|item| str_of(item, "evidence_id"))
        .collect();
    assert_eq!(revoked.len(), 1, "one record is revoked");
    for setup in ["local", "kb"] {
        let text = std::fs::read_to_string(runs_dir().join(id).join(format!("{setup}.json")))
            .expect("run");
        assert!(
            !text.contains(revoked[0]),
            "{setup} run names the revoked record"
        );
    }
    let (_tmp, root) = tempdir();
    let out = root.join("out");
    let result = run_bin(&["prepare", s(&cases_dir()), s(&out)]);
    assert_eq!(result.status.code(), Some(0));
    let input = std::fs::read_to_string(out.join(id).join("kb/input.json")).expect("input");
    assert!(!input.contains(revoked[0]));
    let evidence = read_json(&out.join(id).join("kb/input.json"));
    assert_eq!(evidence["evidence"].as_array().expect("evidence").len(), 1);
}

#[test]
fn the_kb_improves_the_judgment_of_superseded_decision() {
    let out = run_bin(&["report", s(&cases_dir()), s(&runs_dir())]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    let improved: Vec<&str> = report["paired"]["improved"]
        .as_array()
        .expect("improved")
        .iter()
        .map(|v| v.as_str().expect("id"))
        .collect();
    assert!(improved.contains(&"superseded-decision"), "{improved:?}");
}

fn thresholds_file() -> PathBuf {
    crate_dir().join("thresholds.json")
}

#[test]
fn the_committed_thresholds_follow_the_schema_and_parse() {
    let value = read_json(&thresholds_file());
    let schema = read_json(&crate_dir().join("schemas/thresholds.v1.json"));
    let validator = jsonschema::validator_for(&schema).expect("schema compiles");
    assert!(validator.is_valid(&value));
    let text = std::fs::read_to_string(thresholds_file()).expect("read");
    let parsed = kb_baseline::thresholds::Thresholds::parse(&text).expect("parses");
    assert_eq!(parsed.max_regressed, Some(1));
    assert!((parsed.confidence - 0.95).abs() < f64::EPSILON);
    // The owner's budgets for the repo-context-review reviewer, set on 2026-12-31 before the kb rerun.
    let budget = |metric: &str| {
        value["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .find(|rule| rule["setup"] == "kb" && rule["metric"] == metric)
            .and_then(|rule| rule["at_most"].as_f64())
    };
    assert_eq!(budget("cost_usd_per_run"), Some(2.0));
    assert_eq!(budget("tokens_total"), Some(40_000_000.0));
    assert_eq!(budget("latency_p95_ms"), Some(300_000.0));
}

#[test]
fn the_corpus_report_is_judged_against_the_committed_thresholds_and_passes() {
    let out = run_bin(&[
        "report",
        s(&cases_dir()),
        s(&runs_dir()),
        "--thresholds",
        s(&thresholds_file()),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["verdict"], "pass");
    let rules = report["rules"].as_array().expect("rules");
    assert!(rules.len() >= 6, "{rules:?}");
    assert!(
        rules.iter().all(|rule| rule["observed"].is_number()),
        "every rule is measured by the synthetic runs"
    );
}

/// The kb run of the case with its findings and withdrawn concerns replaced.
fn run_with(id: &str, findings: Value, withdrawn: Value) -> ReviewOutput {
    let mut value = read_json(&runs_dir().join(id).join("kb.json"));
    value["findings"] = findings;
    value["withdrawn"] = withdrawn;
    serde_json::from_value(value).expect("review output")
}

fn anchor_json(path: &impl serde::Serialize, line: u32) -> Value {
    json!({"path": path, "rev": "step:head", "line": line})
}

/// Scores a run holding one item on `item`, and checks what the label of `kind` promises for it.
fn check_alternative(id: &str, case: &LoadedCase, labels: &Labels, label: &Label, item: &Value) {
    let (findings, withdrawn) = if label.kind == LabelKind::Withdraw {
        (
            json!([]),
            json!([{"concern": "c", "anchor": item, "reason": "r", "citations": []}]),
        )
    } else {
        // A finding names its issue with a keyword of the label, as a finding about it would.
        let title = (label.keywords.iter().flatten())
            .next()
            .map_or("t", String::as_str);
        (
            json!([{"severity": "P1", "title": title, "anchor": item, "citations": []}]),
            json!([]),
        )
    };
    let output = run_with(id, findings, withdrawn);
    let s = score::run(labels, &case.history, &output, 0, &[]);
    let at = &label.id;
    match label.kind {
        LabelKind::Suppress => assert!(
            s.failures
                .iter()
                .any(|f| f.kind == FailureKind::FlaggedSafeguarded),
            "{id}: label {at} lets a finding on one of its alternatives through"
        ),
        LabelKind::Report => {
            assert_eq!(s.false_positives, 0, "{id}: label {at}");
            assert_eq!(s.hits, s.expected, "{id}: label {at}");
        }
        LabelKind::Withdraw => {
            assert_eq!(s.withdrawn_hits, s.withdraw_expected, "{id}: label {at}");
        }
    }
}

#[test]
fn a_finding_on_any_alternative_hits_report_and_is_flagged_by_suppress_and_a_withdrawn_concern_counts_for_withdraw()
 {
    let mut with_alternatives = 0;
    for id in CASES {
        let case = LoadedCase::load(&case_dir(id)).expect("loads");
        let labels = Labels::load(&case).expect("labels");
        for label in &labels.labels {
            let anchors: Vec<_> = label.all_anchors().collect();
            if anchors.len() < 2 {
                continue;
            }
            with_alternatives += 1;
            for anchor in anchors {
                for line in [anchor.line_start, anchor.line_end] {
                    let item = anchor_json(&anchor.path, line);
                    check_alternative(id, &case, &labels, label, &item);
                }
            }
        }
    }
    // Ten labels: the four of the first half, then migration-readers-removed, permission-in-middleware,
    // rollback-irreversible, rollback-flag-guarded, revoked-justification and current-justification.
    assert!(with_alternatives >= 10, "{with_alternatives}");
}

/// Every published baseline was scored when any finding on an anchor was a hit (#111). Rescored with
/// keywords, a run may lose a hit only when its finding is about another issue. This lists those, each
/// read by hand. Any other loss means a keyword is too narrow for a finding that names the issue.
#[test]
fn rescoring_every_published_baseline_with_keywords_loses_only_the_known_hits() {
    // (baseline, case, setup): the finding is a TypeError for a non-string session id, not the
    // cache decision the label is about.
    let known = [("2027-01-01c", "superseded-decision", "local")];
    let anchor_only = |labels: &Labels| {
        let mut all = labels.clone();
        for label in &mut all.labels {
            if label.kind == LabelKind::Report {
                // Every text holds the empty string, so only the anchor decides.
                label.keywords = Some(vec![String::new()]);
            }
        }
        all
    };
    let mut loaded = std::collections::BTreeMap::new();
    let mut lost = Vec::new();
    let mut runs_seen = 0;
    let baselines = crate_dir().join("baselines");
    for baseline in sorted_dirs(&baselines) {
        for case_runs in sorted_dirs(&baseline.join("runs")) {
            let id = file_name(&case_runs);
            let (case, labels) = loaded.entry(id.clone()).or_insert_with(|| {
                let case = LoadedCase::load(&case_dir(&id)).expect("loads");
                let labels = Labels::load(&case).expect("labels");
                (case, labels)
            });
            for setup in ["local", "kb", "graph"] {
                let file = case_runs.join(format!("{setup}.json"));
                if !file.exists() {
                    continue;
                }
                runs_seen += 1;
                let output: ReviewOutput =
                    serde_json::from_value(read_json(&file)).expect("review output");
                let now = score::run(labels, &case.history, &output, 0, &[]);
                let before = score::run(&anchor_only(labels), &case.history, &output, 0, &[]);
                assert!(now.hits <= before.hits);
                if now.hits < before.hits {
                    lost.push((file_name(&baseline), id.clone(), setup.to_owned()));
                }
            }
        }
    }
    assert!(runs_seen >= 5 * 18, "{runs_seen} runs");
    let known: Vec<_> = known
        .iter()
        .map(|(b, c, s)| ((*b).to_owned(), (*c).to_owned(), (*s).to_owned()))
        .collect();
    assert_eq!(lost, known);
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned()
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// The 2027-01-01c baseline was scored when any finding on an anchor was a hit (#111). With keywords,
/// the one hit that goes is `superseded-decision` on `local`: its finding was about a `TypeError` for
/// a non-string session id, not the cache decision. Every other `report` label stays hit.
#[test]
fn rescoring_2027_01_01c_with_keywords_drops_only_the_local_superseded_decision_hit() {
    let runs = crate_dir().join("baselines/2027-01-01c/runs");
    let out = run_bin(&["report", s(&cases_dir()), s(&runs), "--format", "json"]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    let rows = report["rows"].as_array().expect("rows");
    let misses: Vec<(String, String)> = rows
        .iter()
        .filter(|r| r["hits"] != r["expected"])
        .map(|r| {
            let text = |key: &str| r[key].as_str().expect("text").to_owned();
            (text("case"), text("setup"))
        })
        .collect();
    assert_eq!(
        misses,
        [("superseded-decision".to_owned(), "local".to_owned())]
    );
    assert_eq!(report["setups"]["local"]["recall"]["k"], json!(8));
    assert_eq!(report["setups"]["kb"]["recall"]["k"], json!(9));
}
