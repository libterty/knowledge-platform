// The base of a case must be the head or one of its ancestors, and not newer than `as_of`.
// Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{copy_dir_to, data_case_dir, edit_json, tempdir};
use kb_baseline::case::LoadedCase;
use serde_json::json;

/// Loads a copy of the `gates` case (steps: init, head and side-fix on `init`, later-fix after
/// `as_of`) whose `case.json` was edited. Returns the error text, if any.
fn load_with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<(), String> {
    let (_guard, root) = tempdir();
    let case = root.join("case");
    copy_dir_to(&data_case_dir("gates"), &case);
    edit_json(&case.join("case.json"), edit);
    LoadedCase::load(&case)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn the_head_and_its_ancestors_are_valid_bases() {
    assert!(load_with(|_| ()).is_ok(), "init");
    assert!(
        load_with(|v| v["base"] = json!("head")).is_ok(),
        "head itself"
    );
}

#[test]
fn a_base_dated_after_as_of_is_refused() {
    let error = load_with(|v| v["base"] = json!("later-fix")).expect_err("must fail");
    assert!(error.contains("`base`"), "{error}");
    assert!(!error.contains("later-fix"), "{error}");
}

#[test]
fn a_base_that_is_not_an_ancestor_of_the_head_is_refused() {
    // `side-fix` is dated before `as_of` and before `head`, but sits on another branch.
    let error = load_with(|v| v["base"] = json!("side-fix")).expect_err("must fail");
    assert!(error.contains("`base`"), "{error}");
    assert!(!error.contains("side-fix"), "{error}");
}

#[test]
fn a_base_newer_than_the_head_on_its_own_chain_is_refused() {
    let error = load_with(|v| {
        v["base"] = json!("head");
        v["head"] = json!("init");
    })
    .expect_err("must fail");
    assert!(error.contains("`base`"), "{error}");
}

#[test]
fn the_internal_audience_must_include_a_model() {
    let user = json!({"kind": "user", "tenant": "tenant-a", "id": "caller"});
    let model = json!({"kind": "model", "tenant": "tenant-a", "id": "review-model"});
    let error = load_with(|v| v["audience"]["internal_recipients"] = json!([user.clone()]))
        .expect_err("must fail");
    assert!(error.contains("model"), "{error}");
    assert!(load_with(|v| v["audience"]["internal_recipients"] = json!([user, model])).is_ok());
}

#[test]
fn a_model_among_the_outward_recipients_alone_is_not_enough() {
    let user = json!({"kind": "user", "tenant": "tenant-a", "id": "caller"});
    let model = json!({"kind": "model", "tenant": "tenant-a", "id": "review-model"});
    let result = load_with(|v| {
        v["audience"]["internal_recipients"] = json!([user.clone()]);
        v["audience"]["outward_recipients"] = json!([user, model]);
    });
    assert!(result.is_err());
}
