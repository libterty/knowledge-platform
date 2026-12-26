//! Guard for CLAUDE.md rule 1: the contracts directory holds synthetic data only.
//!
//! Every http(s) URL in a JSON file under `contracts/` must point at a host that cannot be real
//! (`.invalid` or `.example`). The one other host allowed is `github.com`, and only under
//! `example-org/`. The `$schema` URL of JSON Schema itself is the single fixed exception.

// Test code. clippy.toml's allow-*-in-tests covers #[test] functions but not the helper functions
// of an integration test, so the same lints are relaxed for this file only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const DRAFT_URL: &str = "https://json-schema.org/draft/2020-12/schema";

fn json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            json_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
}

fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => {
            for (key, v) in map {
                out.push(key.clone());
                strings(v, out);
            }
        }
        _ => {}
    }
}

/// `(host, path)` of every `http://` or `https://` URL inside `text`.
fn urls(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for scheme in ["https://", "http://"] {
        for (at, _) in text.match_indices(scheme) {
            // "https://" also contains no "http://", so each URL is counted once.
            let rest = &text[at + scheme.len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            let url = &rest[..end];
            let split = url.find(['/', '?', '#']).unwrap_or(url.len());
            let authority = &url[..split];
            let host = authority.rsplit('@').next().unwrap_or(authority);
            let host = host.split(':').next().unwrap_or(host);
            found.push((host.to_ascii_lowercase(), url[split..].to_owned()));
        }
    }
    found
}

fn allowed(host: &str, path: &str) -> bool {
    host.ends_with(".invalid")
        || host.ends_with(".example")
        || (host == "github.com" && path.starts_with("/example-org/"))
}

#[test]
fn the_scanner_flags_what_it_should() {
    assert!(
        !urls("see https://tracker.example.invalid/issues/42")
            .iter()
            .any(|(h, p)| !allowed(h, p))
    );
    for bad in [
        "https://tracker.example.com/x",
        "http://github.com/acme/repo",
        "https://github.com/example-org-evil/x",
        "https://user@real.test/x",
        "https://real.invalid.com/x",
        "https://example.invalid.attacker.net/",
    ] {
        assert!(urls(bad).iter().any(|(h, p)| !allowed(h, p)), "{bad}");
    }
    assert!(
        urls("https://github.com/example-org/demo/pull/1")
            .iter()
            .all(|(h, p)| allowed(h, p))
    );
}

#[test]
fn every_url_in_contracts_is_synthetic() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts");
    let mut files = Vec::new();
    json_files(&root, &mut files);
    assert!(
        files.len() > 20,
        "found only {} JSON files under contracts/",
        files.len()
    );
    let mut checked = 0;
    for file in files {
        let value: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let mut texts = Vec::new();
        strings(&value, &mut texts);
        for text in texts.iter().filter(|t| t.as_str() != DRAFT_URL) {
            for (host, path) in urls(text) {
                checked += 1;
                assert!(
                    allowed(&host, &path),
                    "{}: https?://{host}{path}",
                    file.display()
                );
            }
        }
    }
    assert!(checked > 10, "only {checked} URLs were checked");
}
