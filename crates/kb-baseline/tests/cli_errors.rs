// A broken case fixture is reported by file and position, never by the text that is broken: that
// text may be restricted. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod common;

use common::{copy_dir_to, data_case_dir, edit_json, run_bin, run_path, tempdir};
use serde_json::{Value, json};

/// A restricted token that a broken fixture puts into a value, a name or a tag. It is a valid name,
/// so it also gets past the checks that only accept lowercase letters, digits and `-`.
const CANARY: &str = "caller-only-1";

type Edit = (&'static str, fn(&mut Value));

fn case_edits() -> Vec<Edit> {
    vec![
        ("as_of", |v| v["as_of"] = json!(CANARY)),
        ("schema", |v| v["schema"] = json!(CANARY)),
        ("schema major", |v| {
            v["schema"] = json!(format!("kb-baseline.case/v{CANARY}"))
        }),
        ("unknown field", |v| v[CANARY] = json!(1)),
        ("temperature type", |v| {
            v["frozen"]["temperature"] = json!(CANARY)
        }),
        ("recipient kind", |v| {
            v["audience"]["internal_recipients"][0]["kind"] = json!(CANARY)
        }),
        ("id", |v| v["id"] = json!(CANARY.to_uppercase())),
        ("base names no step", |v| v["base"] = json!(CANARY)),
        ("head names no step", |v| v["head"] = json!(CANARY)),
    ]
}

fn history_edits() -> Vec<Edit> {
    vec![
        ("date", |v| v["steps"][0]["date"] = json!(CANARY)),
        ("schema", |v| v["schema"] = json!(CANARY)),
        ("unknown field", |v| v["steps"][0][CANARY] = json!(1)),
        ("step name", |v| {
            v["steps"][0]["name"] = json!(CANARY.to_uppercase())
        }),
        ("parent", |v| v["steps"][1]["parent"] = json!(CANARY)),
        ("branch", |v| {
            v["steps"][0]["branch"] = json!(format!("{CANARY}..x"))
        }),
        ("write path", |v| {
            v["steps"][0]["write"] = json!({format!("../{CANARY}"): "files/producer.v1.py"})
        }),
        ("write source", |v| {
            v["steps"][0]["write"] = json!({"a.py": format!("{CANARY}.py")})
        }),
        ("paths differing in case", |v| {
            v["steps"][0]["write"] = json!({
                format!("{CANARY}/x.py"): "files/producer.v1.py",
                format!("{}/x.py", CANARY.to_uppercase()): "files/producer.v1.py",
            })
        }),
        ("older than its parent", |v| {
            v["steps"][0]["name"] = json!(CANARY);
            v["steps"][1]["parent"] = json!(CANARY);
            v["steps"][1]["date"] = json!("2025-01-01T00:00:00Z");
        }),
        ("name used twice", |v| {
            v["steps"][0]["name"] = json!(CANARY);
            v["steps"][1]["name"] = json!(CANARY);
            v["steps"][1]["parent"] = json!(CANARY);
        }),
        ("expected_sha", |v| {
            v["steps"][0]["expected_sha"] = json!(CANARY)
        }),
        ("author", |v| {
            v["author"]["name"] = json!(format!("<{CANARY}>"))
        }),
    ]
}

fn external_edits() -> Vec<Edit> {
    vec![
        ("schema", |v| v["schema"] = json!(CANARY)),
        ("evidence schema", |v| {
            v["evidence"][0]["schema"] = json!(CANARY)
        }),
        ("recorded_at", |v| {
            v["evidence"][0]["recorded_at"] = json!(CANARY)
        }),
        ("unknown field", |v| v[CANARY] = json!(1)),
        ("epochs type", |v| {
            v["current_policy_epochs"] = json!(CANARY)
        }),
        ("epoch type", |v| {
            v["current_policy_epochs"][0]["epoch"] = json!(CANARY)
        }),
        ("object type", |v| {
            v["evidence"][0]["object"] = json!(CANARY)
        }),
        ("visible_to type", |v| {
            v["evidence"][0]["visible_to"] = json!(CANARY)
        }),
        ("evidence_id used twice", |v| {
            v["evidence"][0]["evidence_id"] = json!(CANARY);
            v["evidence"][1]["evidence_id"] = json!(CANARY);
        }),
    ]
}

fn check_with_broken(file: &str, edit: fn(&mut Value)) -> std::process::Output {
    let (_dir, root) = tempdir();
    let case = root.join("case");
    copy_dir_to(&data_case_dir("gates"), &case);
    edit_json(&case.join(file), edit);
    run_bin(&[
        "check",
        case.to_str().expect("utf8"),
        run_path("kb-ok").to_str().expect("utf8"),
    ])
}

#[test]
fn a_broken_fixture_is_reported_by_file_and_never_by_content() {
    let groups = [
        ("case.json", case_edits()),
        ("history.json", history_edits()),
        ("external.json", external_edits()),
    ];
    for (file, edits) in groups {
        for (label, edit) in edits {
            let out = check_with_broken(file, edit);
            let text = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{file} {label}: {text}");
            assert!(out.stdout.is_empty(), "{file} {label}");
            assert!(text.contains(file), "{file} {label}: {text}");
            assert!(
                !text.to_lowercase().contains(CANARY),
                "{file} {label}: stderr repeats fixture content: {text}"
            );
        }
    }
}
