//! Shared reading of the versioned baseline formats (`kb-baseline.<kind>/v<major>`).

use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::error::Category;

/// Where and what kind of JSON error this is, without its message. serde's own message repeats the
/// value it refused (an unknown variant, a field name, the text of a bad date), and a file may hold
/// restricted text, so only the position and the category are reported.
pub fn describe(err: &serde_json::Error) -> String {
    let what = match err.classify() {
        Category::Io => "could not be read",
        Category::Syntax => "is not valid JSON",
        Category::Data => "does not match the format",
        Category::Eof => "ends too early",
    };
    format!(
        "line {}, column {}: the file {what}",
        err.line(),
        err.column()
    )
}

/// Checks the `schema` marker first, so an unknown major version gets its own message
/// instead of a confusing complaint about fields, then reads the strict type.
pub fn parse<T: DeserializeOwned>(kind: &str, text: &str) -> Result<T, String> {
    let value: Value = serde_json::from_str(text).map_err(|err| describe(&err))?;
    let found = value
        .get("schema")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string field `schema`".to_owned())?;
    check_version(kind, found)?;
    serde_json::from_str(text).map_err(|err| describe(&err))
}

fn check_version(kind: &str, found: &str) -> Result<(), String> {
    let expected = format!("kb-baseline.{kind}/v1");
    if found == expected {
        return Ok(());
    }
    match found.strip_prefix(&format!("kb-baseline.{kind}/v")) {
        Some(major) if !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()) => {
            Err(format!(
                "unsupported major version {major} in `schema`; this build reads major version 1 only"
            ))
        }
        _ => Err(format!("schema must be {expected:?}")),
    }
}

/// Names of cases and steps: lowercase letters, digits and `-`, starting with a letter or digit.
pub fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_name("event-dual-reader"));
        assert!(is_name("a1"));
        for bad in ["", "-a", "A", "a_b", "a b", "a/b", "é"] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn version_messages() {
        assert!(check_version("case", "kb-baseline.case/v1").is_ok());
        let v2 = check_version("case", "kb-baseline.case/v2").expect_err("v2");
        assert!(v2.contains("major version 2"), "{v2}");
        let other = check_version("case", "evidence/v1").expect_err("other");
        assert!(other.contains("schema must be"), "{other}");
        assert!(check_version("case", "kb-baseline.case/v").is_err());
        assert!(check_version("case", "kb-baseline.case/v1.1").is_err());
    }
}
