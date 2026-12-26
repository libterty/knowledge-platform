//! The `schema` tag every record, request and response carries, and the entry points that read one.
//!
//! A tag is `<kind>/v<major>`. Only the major version is in the tag: minor changes add fields, and
//! readers ignore fields they do not know. A missing tag is an error, never a default to v1.

use crate::error::ContractError;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::marker::PhantomData;

/// A record type with a fixed schema tag.
pub trait Record {
    /// The tag this crate writes and reads, for example `evidence/v1`.
    const SCHEMA: &'static str;

    /// Rules that span several fields. [`decode`] runs it after the fields are read.
    ///
    /// # Errors
    /// Returns [`ContractError::Invalid`] when a rule is broken.
    fn validate(&self) -> Result<(), ContractError> {
        Ok(())
    }
}

/// A parsed `<kind>/v<major>` tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaTag {
    kind: String,
    major: u32,
}

impl SchemaTag {
    /// Parses the syntax only. Whether the kind and major are supported is [`SchemaTag::expect`].
    ///
    /// # Errors
    /// Returns [`ContractError::MalformedTag`] unless the text is `<kind>/v<major>`.
    pub fn parse(text: &str) -> Result<Self, ContractError> {
        let malformed = || ContractError::MalformedTag(text.to_owned());
        let (kind, version) = text.split_once('/').ok_or_else(malformed)?;
        let digits = version.strip_prefix('v').ok_or_else(malformed)?;
        let kind_ok = !kind.is_empty()
            && kind
                .split('-')
                .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()));
        let digits_ok = !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && (digits == "0" || !digits.starts_with('0'));
        if !kind_ok || !digits_ok {
            return Err(malformed());
        }
        let major = digits.parse::<u32>().map_err(|_| malformed())?;
        Ok(Self {
            kind: kind.to_owned(),
            major,
        })
    }

    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    #[must_use]
    pub fn major(&self) -> u32 {
        self.major
    }

    /// Checks that this tag is the one `T` reads.
    ///
    /// # Errors
    /// [`ContractError::WrongKind`] for another kind, [`ContractError::UnsupportedMajor`] for
    /// another major version.
    pub fn expect<T: Record>(&self) -> Result<(), ContractError> {
        let want = Self::parse(T::SCHEMA)?;
        if want.kind != self.kind {
            return Err(ContractError::WrongKind {
                expected: want.kind,
                found: self.kind.clone(),
            });
        }
        if want.major != self.major {
            return Err(ContractError::UnsupportedMajor {
                kind: self.kind.clone(),
                major: self.major,
            });
        }
        Ok(())
    }
}

/// The `schema` field of a record type `T`. Writes `T::SCHEMA` and refuses any other tag when read.
pub struct Tag<T>(PhantomData<fn() -> T>);

impl<T> Tag<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for Tag<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Clone for Tag<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Tag<T> {}

impl<T> PartialEq for Tag<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Tag<T> {}

impl<T> std::fmt::Debug for Tag<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tag")
    }
}

impl<T: Record> Serialize for Tag<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(T::SCHEMA)
    }
}

impl<'de, T: Record> Deserialize<'de> for Tag<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        SchemaTag::parse(&text)
            .and_then(|tag| tag.expect::<T>())
            .map_err(D::Error::custom)?;
        Ok(Self::new())
    }
}

/// Reads a record from a JSON value.
///
/// The `schema` tag is checked first, so an unknown major version or a foreign kind is reported as
/// such even when the rest of the body would not parse either. Unknown fields are ignored.
///
/// # Errors
/// Any [`ContractError`]: a missing, malformed, foreign or unsupported tag, a field that does not
/// fit its type, or a broken cross-field rule.
pub fn decode<T: Record + DeserializeOwned>(value: &Value) -> Result<T, ContractError> {
    let tag = value.get("schema").ok_or(ContractError::MissingSchema)?;
    let text = tag
        .as_str()
        .ok_or_else(|| ContractError::MalformedTag(tag.to_string()))?;
    SchemaTag::parse(text)?.expect::<T>()?;
    let record = T::deserialize(value).map_err(|e| ContractError::Invalid(e.to_string()))?;
    record.validate()?;
    Ok(record)
}

/// [`decode`] for JSON text.
///
/// # Errors
/// [`ContractError::Invalid`] for text that is not JSON, otherwise as [`decode`].
pub fn decode_str<T: Record + DeserializeOwned>(text: &str) -> Result<T, ContractError> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| ContractError::Invalid(e.to_string()))?;
    decode(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ContractError;
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Probe {
        schema: Tag<Probe>,
        name: String,
    }

    impl Record for Probe {
        const SCHEMA: &'static str = "evidence/v1";
    }

    #[test]
    fn parses_kind_and_major() {
        let tag = SchemaTag::parse("evidence/v1").unwrap();
        assert_eq!(tag.kind(), "evidence");
        assert_eq!(tag.major(), 1);
    }

    #[test]
    fn parses_hyphenated_kinds() {
        let tag = SchemaTag::parse("source-binding/v12").unwrap();
        assert_eq!((tag.kind(), tag.major()), ("source-binding", 12));
    }

    #[test]
    fn malformed_tags_are_rejected() {
        for bad in [
            "",
            "evidence",
            "evidence/v",
            "evidence/1",
            "/v1",
            "evidence/v1/x",
            "Evidence/v1",
            "evidence/v01",
            "evidence/v1 ",
            "evidence/v-1",
            "evidence/v99999999999",
            "-a/v1",
            "a-/v1",
        ] {
            assert!(
                matches!(SchemaTag::parse(bad), Err(ContractError::MalformedTag(_))),
                "{bad:?} should be malformed"
            );
        }
    }

    #[test]
    fn unknown_major_is_a_typed_error() {
        let tag = SchemaTag::parse("evidence/v2").unwrap();
        assert_eq!(
            tag.expect::<Probe>(),
            Err(ContractError::UnsupportedMajor {
                kind: "evidence".into(),
                major: 2
            })
        );
    }

    #[test]
    fn wrong_kind_is_a_typed_error() {
        let tag = SchemaTag::parse("claim/v1").unwrap();
        assert_eq!(
            tag.expect::<Probe>(),
            Err(ContractError::WrongKind {
                expected: "evidence".into(),
                found: "claim".into()
            })
        );
    }

    #[test]
    fn decode_reads_a_matching_record() {
        let value = json!({"schema": "evidence/v1", "name": "x", "extra": true});
        let probe: Probe = decode(&value).unwrap();
        assert_eq!(probe.name, "x");
        assert_eq!(
            serde_json::to_value(&probe).unwrap(),
            json!({"schema": "evidence/v1", "name": "x"})
        );
    }

    #[test]
    fn decode_requires_the_schema_field() {
        let err = decode::<Probe>(&json!({"name": "x"})).unwrap_err();
        assert_eq!(err, ContractError::MissingSchema);
    }

    #[test]
    fn decode_rejects_a_non_string_schema() {
        let err = decode::<Probe>(&json!({"schema": 1, "name": "x"})).unwrap_err();
        assert!(matches!(err, ContractError::MalformedTag(_)));
    }

    #[test]
    fn decode_reports_version_and_kind_before_field_errors() {
        // The body is invalid too (no name), but the version problem is what the caller must see.
        let err = decode::<Probe>(&json!({"schema": "evidence/v2"})).unwrap_err();
        assert!(matches!(
            err,
            ContractError::UnsupportedMajor { major: 2, .. }
        ));
        let err = decode::<Probe>(&json!({"schema": "claim/v1"})).unwrap_err();
        assert!(matches!(err, ContractError::WrongKind { .. }));
    }

    #[test]
    fn decode_reports_field_errors() {
        let err = decode::<Probe>(&json!({"schema": "evidence/v1"})).unwrap_err();
        assert!(matches!(err, ContractError::Invalid(_)));
    }

    #[test]
    fn decode_str_rejects_bad_json() {
        assert!(matches!(
            decode_str::<Probe>("{"),
            Err(ContractError::Invalid(_))
        ));
    }

    #[test]
    fn serde_alone_also_rejects_a_foreign_tag() {
        assert!(
            serde_json::from_value::<Probe>(json!({"schema": "evidence/v2", "name": "x"})).is_err()
        );
        assert!(serde_json::from_value::<Probe>(json!({"name": "x"})).is_err());
    }
}
