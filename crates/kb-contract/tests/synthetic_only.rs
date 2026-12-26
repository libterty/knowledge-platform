//! Guard for CLAUDE.md rule 1: the contracts directory holds synthetic data only.
//!
//! Every http(s) URL in a JSON file under `contracts/` must point at a host that cannot be real
//! (`.invalid` or `.example`). The one other host allowed is `github.com`, and only under
//! `example-org/` without a `..` segment. The `$schema` URL of JSON Schema itself is the single fixed exception.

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

fn is_slash(c: char) -> bool {
    c == '/' || c == '\\'
}

fn is_url_end(c: char) -> bool {
    c.is_whitespace() || c == '"' || c == '\''
}

/// `(host, path)` for the text that follows a scheme or a `//`: `rest` starts at the authority.
///
/// A backslash in the authority makes the URL ambiguous (browsers read `\` as `/`), so the whole
/// authority is returned as the host and `allowed` refuses it.
fn split_url(rest: &str) -> (String, String) {
    let end = rest.find(is_url_end).unwrap_or(rest.len());
    let url = &rest[..end];
    let split = url.find(['/', '?', '#']).unwrap_or(url.len());
    let authority = &url[..split];
    let host = if authority.contains('\\') {
        authority
    } else {
        let host = authority.rsplit('@').next().unwrap_or(authority);
        host.split(':').next().unwrap_or(host)
    };
    (host.to_ascii_lowercase(), url[split..].to_owned())
}

/// A string that can start a host name: letters, digits, `-`, `.`, and what can wrap it.
fn looks_like_host(rest: &str) -> bool {
    let end = rest.find(|c: char| is_url_end(c) || is_slash(c) || c == '?' || c == '#');
    let name = &rest[..end.unwrap_or(rest.len())];
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'@' | b':'))
}

/// `(host, path)` of every URL inside `text`: `http:` or `https:` followed by any run of `/` and
/// `\` (a browser accepts `https:/x`, `https:\\x` and `https:x` too), and a protocol-relative
/// host after any two slashes or backslashes (`//host`, `\\host`, `/\host`, `\/host`).
///
/// The scheme is matched without regard to case.
fn urls(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    // ASCII lowercasing keeps every byte offset, so offsets found here index `text` too.
    let lowered = text.to_ascii_lowercase();
    for (at, _) in lowered.match_indices("http") {
        let after = &text[at + 4..];
        let after = after.strip_prefix(['s', 'S']).unwrap_or(after);
        let Some(after) = after.strip_prefix(':') else {
            continue;
        };
        let rest = after.trim_start_matches(is_slash);
        // "https:" at the end of a sentence names no host.
        if rest.is_empty() || rest.starts_with(is_url_end) {
            continue;
        }
        found.push(split_url(rest));
    }
    let bytes = text.as_bytes();
    for at in 0..bytes.len().saturating_sub(1) {
        let pair = bytes.get(at..at + 2).unwrap_or_default();
        if !pair.iter().all(|b| matches!(b, b'/' | b'\\')) {
            continue;
        }
        let before = text[..at].chars().next_back();
        // `https://` is the case above, `a//b` and `///` are paths, not a new authority. Only an
        // ASCII letter or digit before the slashes makes a path: after `請看` they start a host.
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '\\' | '.'))
        {
            continue;
        }
        let rest = &text[at + 2..];
        if looks_like_host(rest) {
            found.push(split_url(rest));
        }
    }
    found
}

/// A value in a field that names a host without a scheme, such as `provider_instance`.
///
/// It must end in `.invalid` or `.example`, which cannot resolve to a public host. A bare name
/// such as `acme-prod` could be a customer's internal host. Only letters, digits, `-` and `.` are
/// allowed, so a path, port or credentials cannot hide a real name.
fn synthetic_hostname(value: &str) -> bool {
    let name = value.to_ascii_lowercase();
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    plain && (name.ends_with(".invalid") || name.ends_with(".example"))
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

/// Whether `path` has a dot segment: a whole segment that is `..`, written with or without
/// percent-encoding (`%2e%2e`, `.%2e`, `%2e.`, in any case). A backslash counts as `/`, as it does
/// in a browser. Query and fragment are not part of the path.
fn climbs_out(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('\\', "/");
    let path = path.split(['?', '#']).next().unwrap_or_default();
    path.split('/')
        .any(|segment| matches!(segment, ".." | "%2e%2e" | ".%2e" | "%2e."))
}

/// A host is allowed when it cannot be real. Dot segments only change the path (RFC 3986 section
/// 5.2.4), never the host, so they matter only where the path is what is checked: on `github.com`,
/// whose `/example-org/` prefix a `..` segment would climb out of.
fn allowed(host: &str, path: &str) -> bool {
    if host.contains('\\') {
        return false;
    }
    host.ends_with(".invalid")
        || host.ends_with(".example")
        || (host == "github.com"
            && path.to_ascii_lowercase().starts_with("/example-org/")
            && !climbs_out(path))
}

#[test]
fn the_scanner_flags_a_host_after_any_pair_of_slashes() {
    // A browser reads `\\host`, `/\host` and `\/host` as `//host` on an http(s) page, and a
    // non-ASCII letter before `//` does not make it a path.
    for bad in [
        r"\\real-customer.com\x",
        r"/\real-customer.com/x",
        r"\/real-customer.com/x",
        "請看//real-customer.com/x",
    ] {
        assert!(urls(bad).iter().any(|(h, p)| !allowed(h, p)), "{bad}");
    }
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
        // Backslashes and a single slash: a browser reads all of these as `https://host/`.
        r"https:\\real-customer.com\x",
        "https:/real-customer.com/x",
        "https:///real-customer.com/x",
        r"https:/\real-customer.com/x",
        "https:real-customer.com/x",
        // Protocol-relative: the page's scheme is used, the host is still the customer's.
        "//real-customer.com/x",
        "see //real-customer.com/x for details",
        r#"{"url": "//real-customer.com/x"}"#,
        "https://github.com/example-org/a\\..\\acme",
        "https://github.com/example-org/demo/..",
        "https://github.com/example-org/demo/%2E%2e",
        "https://github.com/example-org/.%2E/acme",
        "https://github.com/example-org/%2e./acme",
    ] {
        assert!(urls(bad).iter().any(|(h, p)| !allowed(h, p)), "{bad}");
    }
    for ok in [
        "https://github.com/example-org/demo/pull/1",
        // Dot segments only change the path, never the host (RFC 3986 section 5.2.4), so on a host
        // that cannot be real they cannot reach a real one. Three dots, `%2E` in a file name and a
        // `..` inside a longer segment are not dot segments at all.
        "https://github.com/example-org/repo/compare/aaa...bbb",
        "https://scm.example.invalid/o/r/compare/a...b",
        "https://tracker.example.invalid/files/report%2Epdf",
        "https://tracker.example.invalid/../../real",
        "https://github.com/example-org/demo/blob/main/a..b.txt",
        "https://github.com/example-org/demo?next=..",
        // `//` inside a path or after a scheme is not a protocol-relative URL.
        "https://tracker.example.invalid/a//b.example.invalid",
        "src//main.rs and a//b",
    ] {
        assert!(urls(ok).iter().all(|(h, p)| allowed(h, p)), "{ok}");
    }
}

#[test]
fn the_hostname_rule_flags_what_it_should() {
    for ok in [
        "scm.example.invalid",
        "tracker-east.example.invalid",
        "SCM.EXAMPLE.INVALID",
        "git.corp.example",
    ] {
        assert!(synthetic_hostname(ok), "{ok}");
    }
    for bad in [
        "",
        // A name without a dot can be a customer's internal host.
        "acme-prod",
        "git-a",
        "git",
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
