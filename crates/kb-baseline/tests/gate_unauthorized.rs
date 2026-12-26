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
use kb_baseline::gate::{Gate, Violation, unauthorized};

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

#[test]
fn what_only_the_author_sees_may_be_outward_but_not_internal() {
    assert!(failures(&["author-only-outward-ok"]).is_empty());
    assert_eq!(locations(&["leak-path"]), ["runs[0].open_questions[0]"]);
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
