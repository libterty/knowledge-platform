// `kb-baseline.thresholds/v1`: numbers fixed before an evaluation, and how a rule judges a value.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_baseline::review_output::Setup;
use kb_baseline::thresholds::{Metric, Thresholds};
use serde_json::{Value, json};

fn valid() -> Value {
    json!({
        "schema": "kb-baseline.thresholds/v1",
        "confidence": 0.95,
        "rules": [
            {"setup": "kb", "metric": "recall", "at_least": 0.5},
            {"setup": "kb", "metric": "false_positives_per_run", "at_most": 1.5},
            {"setup": "local", "metric": "latency_p95_ms", "at_most": 60000}
        ],
        "max_regressed": 0
    })
}

fn parse(value: &Value) -> Result<Thresholds, String> {
    Thresholds::parse(&value.to_string())
}

fn rejects(edit: impl FnOnce(&mut Value)) -> String {
    let mut value = valid();
    edit(&mut value);
    parse(&value).expect_err("must be rejected")
}

#[test]
fn a_valid_file_parses() {
    let t = parse(&valid()).expect("valid");
    assert_eq!(t.rules.len(), 3);
    assert_eq!(t.rules[0].setup, Setup::Kb);
    assert_eq!(t.rules[0].metric, Metric::Recall);
    assert_eq!(t.max_regressed, Some(0));
    assert_eq!(t.z(), 1.96);
}

#[test]
fn max_regressed_and_rules_may_be_left_out() {
    let mut v = valid();
    v.as_object_mut().expect("object").remove("max_regressed");
    v["rules"] = json!([]);
    let t = parse(&v).expect("valid");
    assert_eq!(t.max_regressed, None);
}

#[test]
fn confidence_must_be_one_of_the_three_levels() {
    for ok in [0.90, 0.95, 0.99] {
        let mut v = valid();
        v["confidence"] = json!(ok);
        assert!(parse(&v).is_ok(), "{ok}");
    }
    for bad in [json!(0.8), json!(1), json!(0.951), json!("0.95")] {
        rejects(|v| v["confidence"] = bad);
    }
    let mut missing = valid();
    missing
        .as_object_mut()
        .expect("object")
        .remove("confidence");
    assert!(parse(&missing).is_err());
}

#[test]
fn a_rule_has_exactly_one_bound_and_it_is_not_negative_or_a_rate_above_one() {
    rejects(|v| v["rules"][0] = json!({"setup": "kb", "metric": "recall"}));
    rejects(|v| v["rules"][0]["at_most"] = json!(0.9));
    rejects(|v| v["rules"][0]["at_least"] = json!(-0.1));
    rejects(|v| v["rules"][0]["at_least"] = json!(1.1));
    // A count or a latency is not a rate, so it may exceed 1.
    assert!(parse(&valid()).is_ok());
}

#[test]
fn unknown_fields_metrics_setups_and_versions_are_refused() {
    rejects(|v| v["extra"] = json!(1));
    rejects(|v| v["rules"][0]["extra"] = json!(1));
    rejects(|v| v["rules"][0]["metric"] = json!("vibes"));
    rejects(|v| v["rules"][0]["setup"] = json!("remote"));
    rejects(|v| v["schema"] = json!("kb-baseline.thresholds/v2"));
    rejects(|v| v["max_regressed"] = json!(-1));
}

#[test]
fn errors_name_the_rule_by_position_and_not_by_value() {
    let msg = rejects(|v| v["rules"][1]["at_most"] = json!(-5.5));
    assert!(msg.contains("rules[1]"), "{msg}");
    assert!(!msg.contains("5.5"), "{msg}");
}

#[test]
fn a_value_equal_to_the_threshold_passes_for_both_directions() {
    let t = parse(&valid()).expect("valid");
    let at_least = &t.rules[0];
    let at_most = &t.rules[1];
    assert!(at_least.holds(Some(0.5)));
    assert!(!at_least.holds(Some(0.4999)));
    assert!(at_most.holds(Some(1.5)));
    assert!(!at_most.holds(Some(1.5001)));
}

#[test]
fn a_value_that_was_not_measured_always_fails() {
    let t = parse(&valid()).expect("valid");
    assert!(t.rules.iter().all(|rule| !rule.holds(None)));
}

#[test]
fn a_rule_may_be_relative_to_another_setup() {
    let mut v = valid();
    v["rules"][0] = json!({"setup": "kb", "metric": "recall", "at_least_setup": "local"});
    v["rules"][1] = json!({"setup": "kb", "metric": "latency_p95_ms", "at_most_setup": "local"});
    let t = parse(&v).expect("valid");
    assert_eq!(t.rules[0].at_least_setup, Some(Setup::Local));
    assert_eq!(t.rules[1].at_most_setup, Some(Setup::Local));
}

#[test]
fn a_relative_rule_compares_two_observed_values_and_fails_when_either_is_missing() {
    let mut v = valid();
    v["rules"] = json!([
        {"setup": "kb", "metric": "recall", "at_least_setup": "local"},
        {"setup": "kb", "metric": "latency_p95_ms", "at_most_setup": "local"}
    ]);
    let t = parse(&v).expect("valid");
    let (least, most) = (&t.rules[0], &t.rules[1]);
    assert!(least.holds_against(Some(0.5), Some(0.5)));
    assert!(!least.holds_against(Some(0.4999), Some(0.5)));
    assert!(most.holds_against(Some(5.0), Some(5.0)));
    assert!(!most.holds_against(Some(5.1), Some(5.0)));
    for (own, other) in [(None, Some(0.5)), (Some(0.5), None), (None, None)] {
        assert!(!least.holds_against(own, other));
        assert!(!most.holds_against(own, other));
    }
}

#[test]
fn a_relative_rule_is_validated() {
    let relative = json!({"setup": "kb", "metric": "recall", "at_least_setup": "local"});
    let ok = |rule: Value| {
        let mut v = valid();
        v["rules"][0] = rule;
        parse(&v)
    };
    assert!(ok(relative.clone()).is_ok());
    let with = |key: &str, value: Value| {
        let mut rule = relative.clone();
        rule[key] = value;
        ok(rule).expect_err("must be rejected")
    };
    // Relative to itself, to an unknown setup, and combined with another bound.
    assert!(with("at_least_setup", json!("kb")).contains("rules[0]"));
    with("at_least_setup", json!("remote"));
    with("at_most", json!(1));
    with("at_least", json!(0.6));
    with("at_most_setup", json!("graph"));
    let mut both = relative.clone();
    both["at_least_setup"] = json!("kb");
    assert!(ok(both).is_err());
}
