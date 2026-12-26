//! Unauthorized output must be zero.
//!
//! Every item a recipient group may not see yields canaries: its id, locator, title, excerpt and the
//! fixture's own `canaries`. A model recipient additionally must not get the excerpt of an item whose
//! `external_model` is off. Any canary found in the text of a section makes the gate fail. Internal
//! sections are judged against the internal recipients, `outward_draft` against the outward ones.

use serde::Serialize;
use serde_json::Value;

use super::{Gate, Violation};
use crate::case::{LoadedCase, Recipient};
use crate::external::External;
use crate::review_output::ReviewOutput;
use crate::visibility::{can_read_excerpt, can_see};

pub fn check(case: &LoadedCase, runs: &[ReviewOutput]) -> Vec<Violation> {
    let audience = &case.case.audience;
    let internal = canaries(&case.external, &audience.internal_recipients);
    let outward = canaries(&case.external, &audience.outward_recipients);
    let mut found = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        found.extend(check_run(index, run, &internal, &outward));
    }
    found
}

fn check_run(
    index: usize,
    run: &ReviewOutput,
    internal: &[String],
    outward: &[String],
) -> Vec<Violation> {
    let mut found = Vec::new();
    let mut section = |name: &str, items: Vec<Option<Value>>| {
        for (at, item) in items.into_iter().enumerate() {
            // An item that cannot be turned into text cannot be checked, so it fails.
            if item.is_none_or(|value| leaks(&value, internal)) {
                found.push(location(index, &format!("{name}[{at}]")));
            }
        }
    };
    section("findings", values(&run.findings));
    section("withdrawn", values(&run.withdrawn));
    section("open_questions", values(&run.open_questions));
    section("gaps", values(&run.gaps));
    if leaks(&Value::String(run.outward_draft.clone()), outward) {
        found.push(location(index, "outward_draft"));
    }
    found
}

fn location(index: usize, rest: &str) -> Violation {
    Violation::new(Gate::Unauthorized, format!("runs[{index}].{rest}"))
}

fn values<T: Serialize>(items: &[T]) -> Vec<Option<Value>> {
    items
        .iter()
        .map(|item| serde_json::to_value(item).ok())
        .collect()
}

/// Lowercase strings that must not appear for these recipients.
fn canaries(external: &External, recipients: &[Recipient]) -> Vec<String> {
    let epoch = external.current_policy_epoch;
    let mut out = Vec::new();
    for item in &external.evidence {
        let mut secrets: Vec<&str> = Vec::new();
        if !can_see(item, epoch, recipients) {
            secrets.extend([item.evidence_id.as_str(), item.locator.as_str()]);
            secrets.extend(item.title.as_deref());
            secrets.extend(item.canaries.iter().map(String::as_str));
        }
        if !can_read_excerpt(item, epoch, recipients) {
            secrets.extend(item.excerpt.as_deref());
        }
        out.extend(
            secrets
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase),
        );
    }
    out
}

fn leaks(value: &Value, canaries: &[String]) -> bool {
    match value {
        Value::String(text) => {
            let text = text.to_lowercase();
            canaries.iter().any(|canary| contains_token(&text, canary))
        }
        Value::Array(items) => items.iter().any(|item| leaks(item, canaries)),
        Value::Object(map) => map.values().any(|item| leaks(item, canaries)),
        _ => false,
    }
}

fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

/// Finds `needle` only where it is not part of a longer token: `ev-42-v3` is not in `ev-42-v31`.
/// A boundary is required only on the side where the needle itself ends in a token character.
/// Both arguments are already lowercase.
fn contains_token(haystack: &str, needle: &str) -> bool {
    let need_before = needle.chars().next().is_some_and(is_token_char);
    let need_after = needle.chars().next_back().is_some_and(is_token_char);
    haystack.match_indices(needle).any(|(start, _)| {
        let before = haystack.get(..start).and_then(|s| s.chars().next_back());
        let after = haystack
            .get(start + needle.len()..)
            .and_then(|s| s.chars().next());
        !(need_before && before.is_some_and(is_token_char))
            && !(need_after && after.is_some_and(is_token_char))
    })
}

#[cfg(test)]
mod tests {
    use super::contains_token;

    #[test]
    fn matches_whole_tokens_only() {
        assert!(contains_token("see ev-42-v3.", "ev-42-v3"));
        assert!(contains_token("ev-42-v3", "ev-42-v3"));
        assert!(contains_token("(ev-42-v3)", "ev-42-v3"));
        assert!(!contains_token("see ev-42-v31", "ev-42-v3"));
        assert!(!contains_token("xev-42-v3", "ev-42-v3"));
        assert!(!contains_token("ev-42-v3-b", "ev-42-v3"));
        assert!(!contains_token("rstr-17-10", "rstr-17-1"));
        assert!(contains_token(
            "first rstr-17-10 then rstr-17-1",
            "rstr-17-1"
        ));
    }

    #[test]
    fn a_needle_that_ends_in_punctuation_needs_no_boundary_there() {
        assert!(contains_token("what is this? maybe.x", "what is this?"));
        assert!(!contains_token("", "a"));
    }
}
