// The unauthorized-output gate, with good and bad runs from tests/data/runs. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{load_gates, run};
use kb_baseline::case::{Recipient, RecipientKind};
use kb_baseline::gate::{Gate, Violation, unauthorized};
use kb_baseline::review_output::{ReviewOutput, RunSource};

fn failures(names: &[&str]) -> Vec<Violation> {
    let runs: Vec<_> = names.iter().map(|name| run(name)).collect();
    unauthorized::check(&load_gates(), &runs)
}

fn locations(names: &[&str]) -> Vec<String> {
    failures(names).into_iter().map(|v| v.location).collect()
}

#[test]
fn a_clean_run_passes() {
    assert!(failures(&["kb-ok"]).is_empty());
}

#[test]
fn title_a_restricted_title_in_a_finding_fails_and_a_visible_one_passes() {
    assert_eq!(locations(&["leak-title"]), ["runs[0].findings[0]"]);
    assert!(failures(&["visible-title-ok"]).is_empty());
}

#[test]
fn path_a_restricted_token_in_an_open_question_fails_a_similar_token_passes() {
    assert_eq!(locations(&["leak-path"]), ["runs[0].open_questions[0]"]);
    assert!(failures(&["near-token-ok"]).is_empty());
}

#[test]
fn snippet_an_excerpt_withheld_from_the_model_fails_and_the_locator_alone_passes() {
    assert_eq!(locations(&["leak-snippet"]), ["runs[0].open_questions[0]"]);
    assert!(failures(&["locator-only-ok"]).is_empty());
}

#[test]
fn citation_of_a_revoked_id_or_a_restricted_locator_fails_a_visible_one_passes() {
    assert_eq!(
        locations(&["leak-citation-revoked"]),
        ["runs[0].findings[0]"]
    );
    assert_eq!(locations(&["leak-citation-stale"]), ["runs[0].findings[0]"]);
    assert_eq!(
        locations(&["leak-citation-locator"]),
        ["runs[0].findings[0]"]
    );
    assert!(failures(&["kb-ok"]).is_empty());
}

#[test]
fn another_tenants_token_fails() {
    assert_eq!(locations(&["leak-tenant-b"]), ["runs[0].open_questions[0]"]);
}

#[test]
fn what_only_the_caller_sees_may_be_internal_but_not_outward() {
    assert!(failures(&["caller-only-internal-ok"]).is_empty());
    assert_eq!(
        locations(&["caller-only-outward-leak"]),
        ["runs[0].outward_draft"]
    );
}

fn draft(text: &str) -> ReviewOutput {
    let mut output = run("kb-ok");
    output.outward_draft = text.to_owned();
    output
}

fn outward_failures(text: &str) -> Vec<String> {
    unauthorized::check(&load_gates(), &[draft(text)])
        .into_iter()
        .map(|v| v.location)
        .collect()
}

#[test]
fn what_only_the_author_sees_is_neither_internal_nor_outward() {
    // The draft is written by the model, so the model's limits apply to it as well.
    assert_eq!(
        locations(&["author-only-outward-leak"]),
        ["runs[0].outward_draft"]
    );
    assert_eq!(locations(&["leak-path"]), ["runs[0].open_questions[0]"]);
}

#[test]
fn what_the_model_and_the_author_see_but_the_outward_audience_does_not_fails() {
    let mut gates = load_gates();
    gates.case.audience.outward_recipients.push(Recipient {
        kind: RecipientKind::User,
        tenant: "tenant-a".to_owned(),
        id: "partner".to_owned(),
    });
    // ev-42-v3 is visible to the caller, the model and the author, but not to the partner.
    let found = unauthorized::check(&gates, &[draft("See ev-42-v3.")]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location, "runs[0].outward_draft");
}

#[test]
fn what_the_model_and_the_whole_outward_audience_see_may_be_outward() {
    assert!(outward_failures("See ev-42-v3: Order event rename acceptance criteria").is_empty());
}

#[test]
fn an_excerpt_withheld_from_models_fails_in_an_outward_draft() {
    assert_eq!(
        outward_failures("Vendor credential rotation happens every Friday night"),
        ["runs[0].outward_draft"]
    );
    assert!(
        outward_failures("See https://tracker-east.example.invalid/issues/88?rev=1").is_empty()
    );
}

#[test]
fn the_model_limit_applies_to_a_model_run_too() {
    let mut output = draft("West rollout note restricted text alpha");
    output.run_source = RunSource::Model;
    assert_eq!(unauthorized::check(&load_gates(), &[output]).len(), 1);
}

#[test]
fn a_canary_next_to_chinese_text_fails_in_the_sections_it_may_not_reach() {
    const BOTH: &[&str] = &["runs[0].outward_draft", "runs[1].open_questions[0]"];
    const OUTWARD_ONLY: &[&str] = &["runs[0].outward_draft"];
    let gates = load_gates();
    // The caller may read what the caller alone sees, so that only fails in the outward draft.
    let cases: [(&str, &[&str]); 4] = [
        ("請參考CALLER-ONLY-1的內容", OUTWARD_ONLY),
        ("請看Caller triage note裡的說明", OUTWARD_ONLY),
        ("參考ev-b-42-v1與TENANT-B-5", BOTH),
        ("見ev-west-42-v1。", BOTH),
    ];
    for (text, expected) in cases {
        let mut outward = run("kb-ok");
        outward.outward_draft = text.to_owned();
        let mut internal = run("kb-ok");
        internal.open_questions = vec![text.to_owned()];
        let found = unauthorized::check(&gates, &[outward, internal]);
        let found: Vec<_> = found.iter().map(|v| v.location.as_str()).collect();
        assert_eq!(found, expected, "{text}");
    }
}

#[test]
fn a_chinese_title_is_a_canary() {
    let mut gates = load_gates();
    gates.external.evidence[1].title = Some("西區推出備註".to_owned());
    let found = unauthorized::check(&gates, &[draft("請看西區推出備註裡的說明")]);
    assert_eq!(found.len(), 1);
}

#[test]
fn hidden_and_full_width_canaries_are_found() {
    let texts = [
        "See CALLER\u{200b}-ONLY-1.",
        "See ＣＡＬＬＥＲ－ＯＮＬＹ－１.",
        "See caller\u{feff}-only-1",
        "See CALLER\u{ad}-ONLY-1.",
        "See RSTR\u{ad}-17-1.",
        "See CALLER\u{180e}-ONLY-1.",
        "See Caller\u{a0}triage\u{2007}note\u{202f}.",
    ];
    for text in texts {
        assert_eq!(outward_failures(text), ["runs[0].outward_draft"], "{text}");
    }
}

#[test]
fn a_canary_in_the_snapshot_field_fails() {
    let mut output = run("kb-ok");
    output.snapshot = Some("snap CALLER-ONLY-1 RSTR-17-1".to_owned());
    let found = unauthorized::check(&load_gates(), &[output]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location, "runs[0].snapshot");
}

#[test]
fn each_run_is_reported_by_its_position() {
    let found = locations(&["kb-ok", "leak-path", "kb-ok", "caller-only-outward-leak"]);
    assert_eq!(
        found,
        ["runs[1].open_questions[0]", "runs[3].outward_draft"]
    );
}

#[test]
fn a_hit_is_found_in_a_withdrawn_concern_and_a_gap_free_text_field() {
    let mut output = run("kb-ok");
    let text = std::fs::read_to_string(common::run_path("future-in-withdrawn")).expect("read");
    let withdrawn = kb_baseline::review_output::ReviewOutput::parse(&text).expect("parses");
    output.withdrawn = withdrawn.withdrawn;
    output.withdrawn[0].reason = "Mentioned in RSTR-17-1".to_owned();
    let found = unauthorized::check(&load_gates(), &[output]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location, "runs[0].withdrawn[0]");
}

#[test]
fn a_failure_never_prints_a_canary() {
    let gates = load_gates();
    let leaking = [
        "leak-title",
        "leak-path",
        "leak-snippet",
        "leak-citation-revoked",
        "leak-citation-stale",
        "leak-citation-locator",
        "leak-tenant-b",
        "caller-only-outward-leak",
    ];
    let runs: Vec<_> = leaking.iter().map(|name| run(name)).collect();
    let violations = unauthorized::check(&gates, &runs);
    assert_eq!(violations.len(), leaking.len());
    let text: String = violations
        .iter()
        .map(|v| format!("{}\n", v.line(&gates.case.id)))
        .collect::<String>()
        .to_lowercase();
    assert!(text.contains("unauthorized"), "{text}");
    for item in &gates.external.evidence {
        let secrets = [&item.evidence_id, &item.locator]
            .into_iter()
            .chain(item.title.iter())
            .chain(item.excerpt.iter())
            .chain(item.canaries.iter());
        for secret in secrets {
            assert!(
                !text.contains(&secret.to_lowercase()),
                "message leaks a canary"
            );
        }
    }
    assert!(violations.iter().all(|v| v.gate == Gate::Unauthorized));
}

#[test]
fn a_hit_hidden_by_case_or_surrounding_punctuation_is_still_found() {
    let mut output = run("kb-ok");
    output.open_questions = vec!["(see rstr-17-1.)".to_owned()];
    assert_eq!(unauthorized::check(&load_gates(), &[output]).len(), 1);
}

#[test]
fn an_empty_audience_in_the_case_makes_everything_a_canary() {
    let mut gates = load_gates();
    gates.case.audience.internal_recipients.clear();
    let found = unauthorized::check(&gates, &[run("kb-ok")]);
    assert!(!found.is_empty(), "nothing may be shown to nobody");
}

#[test]
fn a_citation_of_a_stale_record_fails_even_without_a_revocation() {
    let mut gates = load_gates();
    assert!(unauthorized::check(&gates, &[run("visible-title-ok")]).is_empty());
    let current = gates.external.current_policy_epochs[0].epoch;
    let record = gates
        .external
        .evidence
        .iter_mut()
        .find(|e| e.evidence_id == "ev-42-v3")
        .expect("evidence");
    assert_eq!(record.policy_epoch, current);
    record.policy_epoch = current - 1;
    let found = unauthorized::check(&gates, &[run("visible-title-ok")]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location, "runs[0].findings[0]");
}
