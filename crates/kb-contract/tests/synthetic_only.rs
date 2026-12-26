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
///
/// The scheme is matched without regard to case. A backslash in the authority makes the URL
/// ambiguous (browsers read `\` as `/`), so the whole authority is returned as the host and
/// `allowed` refuses it.
fn urls(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    // ASCII lowercasing keeps every byte offset, so offsets found here index `text` too.
    let lowered = text.to_ascii_lowercase();
    for scheme in ["https://", "http://"] {
        for (at, _) in lowered.match_indices(scheme) {
            // "https://" does not contain "http://", so each URL is counted once.
            let rest = &text[at + scheme.len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            let url = &rest[..end];
            let split = url.find(['/', '?', '#']).unwrap_or(url.len());
            let authority = &url[..split];
            let host = if authority.contains('\\') {
                authority
            } else {
                let host = authority.rsplit('@').next().unwrap_or(authority);
                host.split(':').next().unwrap_or(host)
            };
            found.push((host.to_ascii_lowercase(), url[split..].to_owned()));
        }
    }
    found
}

/// A value in a field that names a host without a scheme, such as `provider_instance`.
///
/// Every host in the examples ends in `.invalid`. The rule also allows `.example` and a bare name
/// without a dot (`git-a`), which cannot resolve to a public host. Only letters, digits, `-` and
/// `.` are allowed, so a path, port or credentials cannot hide a real name.
fn synthetic_hostname(value: &str) -> bool {
    let name = value.to_ascii_lowercase();
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    plain && (name.ends_with(".invalid") || name.ends_with(".example") || !name.contains('.'))
}

/// Fields whose value is a host name with no scheme, so the URL scan never sees it.
const HOSTNAME_KEYS: [&str; 2] = ["provider_instance", "instance"];

/// Every string value stored under a hostname key, at any depth.
fn hostname_values(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| hostname_values(v, out)),
        Value::Object(map) => {
            for (key, v) in map {
                match v {
                    Value::String(s) if HOSTNAME_KEYS.contains(&key.as_str()) => {
                        out.push(s.clone())
                    }
                    _ => hostname_values(v, out),
                }
            }
        }
        _ => {}
    }
}

/// A host is allowed when it cannot be real. A path that climbs out of its directory (`..`, also
/// percent-encoded) could land anywhere, so it is refused whatever the host is.
fn allowed(host: &str, path: &str) -> bool {
    if host.contains('\\') {
        return false;
    }
    let path = path.to_ascii_lowercase();
    if path.contains("..") || path.contains("%2e") {
        return false;
    }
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
        // The scanner must read a URL the way a client does, not the way it looks.
        r"https://real-customer.com\@x.invalid/a",
        r"https://real-customer.com\x.invalid/a",
        "HTTPS://real-customer.com/x",
        "Https://real-customer.com/x",
        "hTtP://real-customer.com/x",
        "https://github.com/example-org/../acme",
        "https://github.com/example-org/%2e%2e/acme",
        "https://github.com/example-org/%2E./acme",
        "https://tracker.example.invalid/../../real",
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
fn the_hostname_rule_flags_what_it_should() {
    for ok in [
        "scm.example.invalid",
        "tracker-east.example.invalid",
        "SCM.EXAMPLE.INVALID",
        "git.corp.example",
        "git-a",
        "git",
    ] {
        assert!(synthetic_hostname(ok), "{ok}");
    }
    for bad in [
        "",
        "github.com",
        "real-customer.com",
        "scm.example.invalid.attacker.net",
        "example.invalid.com",
        "real.com/x.invalid",
        r"real.com\x.invalid",
        "user@real.com.invalid",
        "real.com:8080.invalid",
        "real.com .invalid",
        ".",
        "a.b",
    ] {
        assert!(!synthetic_hostname(bad), "{bad:?}");
    }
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

#[test]
fn every_hostname_field_in_contracts_is_synthetic() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts");
    let mut files = Vec::new();
    json_files(&root, &mut files);
    let mut checked = 0;
    for file in files {
        let value: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let mut hosts = Vec::new();
        hostname_values(&value, &mut hosts);
        for host in hosts {
            checked += 1;
            assert!(synthetic_hostname(&host), "{}: {host:?}", file.display());
        }
    }
    assert!(checked > 20, "only {checked} hostname fields were checked");
}

#[test]
fn the_hostname_walk_finds_nested_fields_and_ignores_schema_definitions() {
    let doc: Value = serde_json::from_str(
        r#"{"scope": {"provider_instance": "a.invalid"}, "items": [{"source": {"instance": "b"}}],
            "properties": {"instance": {"type": "string"}}}"#,
    )
    .unwrap();
    let mut found = Vec::new();
    hostname_values(&doc, &mut found);
    found.sort();
    assert_eq!(found, ["a.invalid", "b"]);
}
