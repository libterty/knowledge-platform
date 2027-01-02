//! Types shared by several records, and the validated string types they are built from.

use crate::error::ContractError;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Object types whose revision is a commit-style hash.
pub const CODE_OBJECT_TYPES: [&str; 3] = ["commit", "file", "symbol"];

const MAX_LOCATOR_CHARS: usize = 2048;

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check_code_revision(text: &str) -> Result<(), &'static str> {
    if matches!(text.len(), 40 | 64) && is_lower_hex(text) {
        Ok(())
    } else {
        Err("must be 40 or 64 lowercase hex characters")
    }
}

fn check_content_digest(text: &str) -> Result<(), &'static str> {
    match text.strip_prefix("sha256:") {
        Some(hex) if hex.len() == 64 && is_lower_hex(hex) => Ok(()),
        _ => Err("must be sha256: followed by 64 lowercase hex characters"),
    }
}

fn check_evidence_id(text: &str) -> Result<(), &'static str> {
    match text.strip_prefix("ev-") {
        Some(hex) if hex.len() == 64 && is_lower_hex(hex) => Ok(()),
        _ => Err("must be ev- followed by 64 lowercase hex characters"),
    }
}

/// The characters the schema's `\s`, `\u0000-\u0020` and `\u007f-\u009f` classes exclude. U+FEFF is
/// whitespace to ECMAScript but not to `char::is_whitespace`, so it is named here.
fn is_forbidden_in_locator(c: char) -> bool {
    c.is_whitespace() || c.is_control() || c == '\u{feff}'
}

fn check_non_empty(text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        Err("must not be empty")
    } else {
        Ok(())
    }
}

/// The most bytes a sync cursor position may hold.
pub const MAX_CURSOR_POSITION_BYTES: usize = 1024;

fn check_cursor_position(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.len() > MAX_CURSOR_POSITION_BYTES {
        Err("must be 1 to 1024 bytes")
    } else {
        Ok(())
    }
}

const MAX_METHOD_CHARS: usize = 128;

/// `^[a-z0-9][a-z0-9._:/@-]{0,127}$`
fn check_relation_method(text: &str) -> Result<(), &'static str> {
    let allowed = |b: u8| {
        b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-')
    };
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_METHOD_CHARS {
        return Err("must be 1 to 128 characters");
    }
    if !bytes.iter().copied().all(allowed) {
        return Err("may hold only a-z, 0-9 and . _ : / @ -");
    }
    if bytes
        .first()
        .is_some_and(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit()))
    {
        return Err("must start with a letter or digit");
    }
    Ok(())
}

fn check_locator(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > MAX_LOCATOR_CHARS {
        return Err("longer than 2048 characters");
    }
    if text.chars().any(is_forbidden_in_locator) {
        return Err("contains whitespace or control characters");
    }
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .ok_or("only http and https URLs are allowed")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err("must not contain credentials");
    }
    if authority.is_empty() {
        return Err("missing host");
    }
    Ok(())
}

macro_rules! validated_string {
    ($(#[$meta:meta])* $name:ident, $check:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            /// # Errors
            /// Returns [`ContractError::Invalid`] when the text breaks the rule of this type.
            pub fn parse(text: &str) -> Result<Self, ContractError> {
                $check(text).map_err(|why| {
                    ContractError::Invalid(format!("{}: {why}", stringify!($name)))
                })?;
                Ok(Self(text.to_owned()))
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                Self::parse(&text).map_err(D::Error::custom)
            }
        }
    };
}

validated_string!(
    /// Text of at least one character. The schemas give every string `minLength: 1` unless they say otherwise.
    NonEmpty,
    check_non_empty
);
validated_string!(
    /// A commit-style revision of a code object: 40 or 64 lowercase hex characters.
    CodeRevision,
    check_code_revision
);
validated_string!(
    /// `sha256:` followed by 64 lowercase hex characters.
    ContentDigest,
    check_content_digest
);
validated_string!(
    /// How a relation was detected, such as `tree-sitter/rust@0.24.2:use_alias` or `text`.
    /// 1 to 128 characters of `a-z`, `0-9` and `. _ : / @ -`, starting with a letter or digit.
    RelationMethod,
    check_relation_method
);
validated_string!(
    /// Where a connector stopped reading its source: an opaque string of 1 to 1024 bytes that the
    /// service stores and never interprets. The schema's `maxLength` counts characters, so it is
    /// the loosest form of the byte limit, as for ingest `content`.
    CursorPosition,
    check_cursor_position
);
validated_string!(
    /// `ev-` followed by 64 lowercase hex characters. See `evidence_id_preimage`.
    EvidenceId,
    check_evidence_id
);
validated_string!(
    /// An http(s) URL of at most 2048 characters, without credentials, whitespace or control characters.
    Locator,
    check_locator
);

/// A UTC time with one-second resolution, written `YYYY-MM-DDTHH:MM:SSZ`. No other form is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

const SECONDS_PER_DAY: i64 = 86_400;

fn digits(text: &str, start: usize, end: usize) -> Option<i64> {
    let part = text.get(start..end)?;
    if part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse().ok()
    } else {
        None
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

impl Timestamp {
    #[must_use]
    pub const fn from_unix(seconds: i64) -> Self {
        Self(seconds)
    }

    #[must_use]
    pub const fn unix(self) -> i64 {
        self.0
    }

    /// # Errors
    /// Returns [`ContractError::Invalid`] unless the text is a real UTC date and time in
    /// `YYYY-MM-DDTHH:MM:SSZ` form.
    pub fn parse(text: &str) -> Result<Self, ContractError> {
        Self::parse_fields(text).ok_or_else(|| {
            ContractError::Invalid(format!("Timestamp: {text:?} is not YYYY-MM-DDTHH:MM:SSZ"))
        })
    }

    fn parse_fields(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let separators = [
            (4, b'-'),
            (7, b'-'),
            (10, b'T'),
            (13, b':'),
            (16, b':'),
            (19, b'Z'),
        ];
        if bytes.len() != 20
            || separators
                .iter()
                .any(|&(at, want)| bytes.get(at) != Some(&want))
        {
            return None;
        }
        let (year, month, day) = (
            digits(text, 0, 4)?,
            digits(text, 5, 7)?,
            digits(text, 8, 10)?,
        );
        let (hour, minute, second) = (
            digits(text, 11, 13)?,
            digits(text, 14, 16)?,
            digits(text, 17, 19)?,
        );
        let date_ok = (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day);
        if !date_ok || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let days = days_from_civil(year, month, day);
        Some(Self(
            days * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second,
        ))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = civil_from_days(self.0.div_euclid(SECONDS_PER_DAY));
        let rest = self.0.rem_euclid(SECONDS_PER_DAY);
        let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        )
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

/// `valid_to` may be open, but it may not be earlier than `valid_from`.
///
/// # Errors
/// Returns [`ContractError::Invalid`] when `valid_to` is earlier than `valid_from`.
pub fn check_validity(
    valid_from: Timestamp,
    valid_to: Option<Timestamp>,
) -> Result<(), ContractError> {
    match valid_to {
        Some(to) if to < valid_from => Err(ContractError::Invalid(format!(
            "valid_to {to} is earlier than valid_from {valid_from}"
        ))),
        _ => Ok(()),
    }
}

/// Who owns a repository: every record is scoped by all four parts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scope {
    pub tenant: NonEmpty,
    pub org: NonEmpty,
    pub provider_instance: NonEmpty,
    pub repository: NonEmpty,
}

/// The system an item came from, for example one tracker instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub provider: NonEmpty,
    pub instance: NonEmpty,
}

/// An object inside a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    #[serde(rename = "type")]
    pub object_type: NonEmpty,
    pub native_id: NonEmpty,
    pub revision: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub fragment: Option<NonEmpty>,
}

impl Object {
    #[must_use]
    pub fn is_code(&self) -> bool {
        CODE_OBJECT_TYPES.contains(&self.object_type.as_str())
    }

    /// Code objects need a commit-style revision, and a `commit` object's revision is its own
    /// `native_id` (compared exactly). Other objects keep the provider's own revision.
    /// Empty text never gets this far: every part is [`NonEmpty`], and so is a present `fragment`.
    ///
    /// # Errors
    /// Returns [`ContractError::Invalid`] for a code object with a malformed revision, or a
    /// `commit` object whose revision is not its `native_id`.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.is_code() {
            CodeRevision::parse(self.revision.as_str())?;
        }
        if self.object_type.as_str() == "commit" && self.native_id != self.revision {
            return Err(ContractError::Invalid(
                "a commit object's revision must equal its native_id".to_owned(),
            ));
        }
        Ok(())
    }
}

/// An object without a revision: what an ingest delete names. It covers every revision of the
/// object; without a `fragment` also every fragment of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRef {
    #[serde(rename = "type")]
    pub object_type: NonEmpty,
    pub native_id: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub fragment: Option<NonEmpty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub policy: NonEmpty,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Generator {
    pub name: NonEmpty,
    pub version: NonEmpty,
}

/// How derived content was produced from other evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Derivation {
    pub basis: Vec<EvidenceId>,
    pub generator: Generator,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub generation: u64,
}

/// How sensitive content is. A value this crate does not know is treated as the strictest level.
///
/// The set is open: any text of at least one character is a valid value, and the ones not listed
/// here are `Unknown`. Empty text is not a value at all and is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    Public,
    Internal,
    Confidential,
    Restricted,
    Unknown,
}

impl<'de> Deserialize<'de> for Sensitivity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match NonEmpty::deserialize(deserializer)?.as_str() {
            "public" => Self::Public,
            "internal" => Self::Internal,
            "confidential" => Self::Confidential,
            "restricted" => Self::Restricted,
            _ => Self::Unknown,
        })
    }
}

impl Sensitivity {
    /// The level to enforce: `Unknown` becomes `Restricted`.
    #[must_use]
    pub const fn effective(self) -> Self {
        match self {
            Self::Unknown => Self::Restricted,
            known => known,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn code_revision_accepts_40_and_64_lowercase_hex() {
        assert!(CodeRevision::parse(SHA).is_ok());
        assert!(CodeRevision::parse(&"0123456789abcdef".repeat(4)).is_ok());
    }

    #[test]
    fn code_revision_rejects_everything_else() {
        for bad in [
            &SHA[..39],
            &"a".repeat(41),
            &"A".repeat(40),
            &"g".repeat(40),
            &"a".repeat(63),
            &"a".repeat(65),
            "",
        ] {
            assert!(CodeRevision::parse(bad).is_err(), "{bad:?}");
        }
    }

    fn object(kind: &str, revision: &str) -> Object {
        serde_json::from_value(json!({"type": kind, "native_id": "x", "revision": revision}))
            .unwrap()
    }

    #[test]
    fn non_empty_text_keeps_any_character_and_refuses_only_nothing() {
        for ok in ["a", " ", "\u{feff}", "訂單", "0"] {
            assert_eq!(NonEmpty::parse(ok).unwrap().as_str(), ok);
        }
        assert!(NonEmpty::parse("").is_err());
        assert!(serde_json::from_value::<NonEmpty>(json!("")).is_err());
        assert!(serde_json::from_value::<NonEmpty>(json!(null)).is_err());
    }

    #[test]
    fn every_part_of_an_object_and_a_scope_must_be_present_and_not_empty() {
        for part in ["type", "native_id", "revision", "fragment"] {
            let mut doc =
                json!({"type": "issue", "native_id": "1", "revision": "3", "fragment": "f"});
            assert!(serde_json::from_value::<Object>(doc.clone()).is_ok());
            doc[part] = json!("");
            assert!(serde_json::from_value::<Object>(doc).is_err(), "{part}");
        }
        for part in ["tenant", "org", "provider_instance", "repository"] {
            let mut doc =
                json!({"tenant": "t", "org": "o", "provider_instance": "p", "repository": "r"});
            doc[part] = json!("");
            assert!(serde_json::from_value::<Scope>(doc).is_err(), "{part}");
        }
    }

    #[test]
    fn code_objects_need_a_commit_style_revision() {
        assert!(object("file", SHA).validate().is_ok());
        assert!(object("file", &SHA[..39]).validate().is_err());
        assert!(object("file", &SHA.to_uppercase()).validate().is_err());
        assert!(object("symbol", "main").validate().is_err());
    }

    #[test]
    fn a_commit_object_s_revision_is_its_own_id() {
        let commit = |id: &str, revision: &str| -> Object {
            serde_json::from_value(json!({"type": "commit", "native_id": id, "revision": revision}))
                .unwrap()
        };
        let other = "b".repeat(40);
        assert!(commit(SHA, SHA).validate().is_ok());
        assert!(commit(&other, SHA).validate().is_err());
        assert!(commit("main", SHA).validate().is_err());
        // Compared exactly: an uppercase id is not the lowercase revision.
        assert!(commit(&SHA.to_uppercase(), SHA).validate().is_err());
        // Files and symbols are at a revision but are not that revision.
        assert!(object("file", SHA).validate().is_ok());
        assert!(object("symbol", SHA).validate().is_ok());
    }

    #[test]
    fn external_objects_keep_the_native_revision() {
        assert!(object("issue", "3").validate().is_ok());
    }

    #[test]
    fn locator_accepts_plain_http_and_https() {
        for ok in [
            "https://tracker.example.invalid/issues/42?rev=3",
            "http://a.example/#frag",
        ] {
            assert!(Locator::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn locator_rejects_unsafe_urls() {
        let long = format!("https://a.example/{}", "x".repeat(2048));
        for bad in [
            "javascript:alert(1)",
            "ftp://a.example/x",
            "https://user@a.example/x",
            "https://user:pw@a.example/x",
            "https://a.example/with space",
            "https://a.example/tab\t",
            "https://a.example/nl\n",
            "https://a.example/\u{7f}",
            "https://a.example/\u{3000}",
            "https://a.example/\u{feff}",
            "https://\u{feff}/",
            "https:///no-host",
            "//a.example/x",
            "",
            &long,
        ] {
            assert!(Locator::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn locator_allows_exactly_2048_characters() {
        let prefix = "https://a.example/";
        let ok = format!("{prefix}{}", "x".repeat(2048 - prefix.len()));
        assert_eq!(ok.chars().count(), 2048);
        assert!(Locator::parse(&ok).is_ok());
    }

    #[test]
    fn locator_allows_an_at_sign_after_the_authority() {
        assert!(Locator::parse("https://a.example/@scope/pkg").is_ok());
    }

    #[test]
    fn content_digest_requires_sha256_and_64_lowercase_hex() {
        let hex = "ab".repeat(32);
        assert!(ContentDigest::parse(&format!("sha256:{hex}")).is_ok());
        for bad in [
            format!("sha1:{hex}"),
            format!("sha256:{}", &hex[..63]),
            format!("sha256:{hex}0"),
            format!("sha256:{}", hex.to_uppercase()),
            hex.clone(),
            String::new(),
        ] {
            assert!(ContentDigest::parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn evidence_id_requires_prefix_and_64_hex() {
        let hex = "0f".repeat(32);
        assert!(EvidenceId::parse(&format!("ev-{hex}")).is_ok());
        assert!(EvidenceId::parse(&hex).is_err());
        assert!(EvidenceId::parse("ev-42").is_err());
    }

    #[test]
    fn timestamp_round_trips_and_orders() {
        let t = Timestamp::parse("2026-01-05T00:00:00Z").unwrap();
        assert_eq!(t.unix(), 1_767_571_200);
        assert_eq!(t.to_string(), "2026-01-05T00:00:00Z");
        assert!(Timestamp::parse("2026-01-05T00:00:01Z").unwrap() > t);
        assert_eq!(Timestamp::parse("1970-01-01T00:00:00Z").unwrap().unix(), 0);
        assert_eq!(
            Timestamp::parse("2024-02-29T23:59:59Z")
                .unwrap()
                .to_string(),
            "2024-02-29T23:59:59Z"
        );
    }

    #[test]
    fn timestamp_rejects_other_shapes_and_impossible_dates() {
        for bad in [
            "2026-01-05",
            "2026-01-05T00:00:00",
            "2026-01-05T00:00:00+00:00",
            "2026-01-05T00:00:00.5Z",
            "2026-01-05 00:00:00Z",
            "2026-13-05T00:00:00Z",
            "2026-00-05T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-01-05T24:00:00Z",
            "2026-01-05T00:60:00Z",
            "2026-01-05T00:00:60Z",
            "+026-01-05T00:00:00Z",
            "",
        ] {
            assert!(Timestamp::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn valid_to_may_not_precede_valid_from() {
        let from = Timestamp::parse("2026-01-05T00:00:00Z").unwrap();
        let before = Timestamp::parse("2026-01-04T23:59:59Z").unwrap();
        assert!(check_validity(from, Some(before)).is_err());
        assert!(check_validity(from, Some(from)).is_ok());
        assert!(check_validity(from, None).is_ok());
    }

    #[test]
    fn unknown_sensitivity_is_read_as_restricted() {
        let s: Sensitivity = serde_json::from_value(json!("top-secret")).unwrap();
        assert_eq!(s, Sensitivity::Unknown);
        assert_eq!(s.effective(), Sensitivity::Restricted);
        assert_eq!(Sensitivity::Internal.effective(), Sensitivity::Internal);
    }

    #[test]
    fn empty_sensitivity_is_not_a_value() {
        assert!(serde_json::from_value::<Sensitivity>(json!("")).is_err());
        assert!(serde_json::from_value::<Sensitivity>(json!(null)).is_err());
    }

    #[test]
    fn known_sensitivity_values_round_trip() {
        for name in ["public", "internal", "confidential", "restricted"] {
            let s: Sensitivity = serde_json::from_value(json!(name)).unwrap();
            assert_eq!(serde_json::to_value(s).unwrap(), json!(name));
        }
    }
}
