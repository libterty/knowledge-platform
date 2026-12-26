//! `kb-baseline.external/v1`: evidence from outside git (tickets, design records) that a case may cite.
//!
//! The evidence records follow the `evidence/v1` contract of the service boundary design, with named
//! objects for `scope` and `object`. The wrapper is strict; the records are not, so a later schema from
//! the service can be applied to them directly.
//!
//! TODO(#2): align with the evidence/v1 contract once the service crate is merged, and drop the local
//! copy of the field list below.

use serde::{Deserialize, Serialize};

use crate::format;
use crate::normalize::normalize;
use crate::time::Timestamp;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct External {
    pub schema: String,
    /// The policy epoch of the permission store now, per scope (policy epochs are per scope).
    /// Visibility is judged against it even when a review is replayed at an earlier `as_of`, so a
    /// revocation also covers history. A record whose scope is not listed is not visible.
    pub current_policy_epochs: Vec<ScopeEpoch>,
    pub evidence: Vec<Evidence>,
}

// No `deny_unknown_fields` here or in `Scope` and `ObjectRef`: the service adds fields over time.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Evidence {
    pub schema: String,
    pub scope: Scope,
    pub binding: String,
    pub object: ObjectRef,
    pub evidence_id: String,
    pub locator: String,
    pub valid_from: Timestamp,
    pub recorded_at: Timestamp,
    pub policy_epoch: u64,
    /// Ids of the principals that may see this record. Missing means nobody (fail closed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_to: Option<Vec<String>>,
    /// Whether the text may be sent to the model. Missing means no (fail closed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_model: Option<bool>,
    /// The record is revoked from this policy epoch on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_epoch: Option<u64>,
    #[serde(
        default,
        deserialize_with = "non_empty_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "non_empty_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub excerpt: Option<String>,
    /// Extra strings that must never reach a recipient who may not see this record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub canaries: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeEpoch {
    pub scope: Scope,
    pub epoch: u64,
}

/// Two scopes are the same when their four named fields are equal; fields the service may add later
/// do not count.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Scope {
    pub tenant: String,
    pub org: String,
    pub provider_instance: String,
    pub repository: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ObjectRef {
    #[serde(rename = "type")]
    pub kind: String,
    pub native_id: String,
    pub revision: String,
    #[serde(
        default,
        deserialize_with = "non_empty_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub fragment: Option<String>,
}

impl External {
    /// The current policy epoch of the scope of `evidence`, or `None` when that scope is not listed.
    pub fn epoch_of(&self, evidence: &Evidence) -> Option<u64> {
        self.current_policy_epochs
            .iter()
            .find(|entry| entry.scope == evidence.scope)
            .map(|entry| entry.epoch)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let external: Self = format::parse("external", text)?;
        for (index, entry) in external.current_policy_epochs.iter().enumerate() {
            validate_scope(&entry.scope)
                .map_err(|reason| format!("current_policy_epochs[{index}]: {reason}"))?;
            let mut earlier = external.current_policy_epochs.iter().take(index);
            if earlier.any(|other| other.scope == entry.scope) {
                return Err(format!(
                    "current_policy_epochs[{index}]: the scope is listed twice"
                ));
            }
        }
        let mut ids = std::collections::HashSet::new();
        for (index, item) in external.evidence.iter().enumerate() {
            item.validate(external.epoch_of(item))
                .map_err(|reason| format!("evidence[{index}]: {reason}"))?;
            if !ids.insert(item.evidence_id.as_str()) {
                return Err(format!("evidence[{index}]: `evidence_id` is used twice"));
            }
        }
        Ok(external)
    }
}

impl Evidence {
    /// `current_epoch` is the epoch of this record's scope, if the scope is listed.
    fn validate(&self, current_epoch: Option<u64>) -> Result<(), String> {
        if self.schema != "evidence/v1" {
            return Err("`schema` must be \"evidence/v1\"".to_owned());
        }
        validate_scope(&self.scope)?;
        let required = [
            ("binding", &self.binding),
            ("object.type", &self.object.kind),
            ("object.native_id", &self.object.native_id),
            ("object.revision", &self.object.revision),
            ("evidence_id", &self.evidence_id),
            ("locator", &self.locator),
        ];
        if let Some((field, _)) = required.iter().find(|(_, value)| value.is_empty()) {
            return Err(format!("`{field}` must not be empty"));
        }
        let listed = self.visible_to.iter().flatten().chain(&self.canaries);
        if listed.into_iter().any(String::is_empty) {
            return Err("`visible_to` and `canaries` must not hold empty text".to_owned());
        }
        if self.canaries.iter().any(|canary| is_too_short(canary)) {
            return Err("`canaries` entries need at least 3 letters or digits".to_owned());
        }
        if current_epoch.is_some_and(|current| self.policy_epoch > current) {
            return Err("`policy_epoch` is newer than the current epoch of its scope".to_owned());
        }
        Ok(())
    }
}

fn validate_scope(scope: &Scope) -> Result<(), String> {
    let fields = [
        ("scope.tenant", &scope.tenant),
        ("scope.org", &scope.org),
        ("scope.provider_instance", &scope.provider_instance),
        ("scope.repository", &scope.repository),
    ];
    match fields.iter().find(|(_, value)| value.is_empty()) {
        Some((field, _)) => Err(format!("`{field}` must not be empty")),
        None => Ok(()),
    }
}

/// A canary shorter than this many ASCII letters and digits would match ordinary text.
const MIN_CANARY_CHARS: usize = 3;

fn is_too_short(canary: &str) -> bool {
    normalize(canary)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .count()
        < MIN_CANARY_CHARS
}

/// An optional field that may be left out but, when present, must be non-empty text (not `null`).
fn non_empty_text<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let text = String::deserialize(de)?;
    if text.is_empty() {
        return Err(serde::de::Error::custom("must not be empty"));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::External;

    fn scope() -> serde_json::Value {
        serde_json::json!({"tenant": "t", "org": "o", "provider_instance": "p", "repository": "r"})
    }

    fn record(id: &str, epoch: u64) -> serde_json::Value {
        serde_json::json!({
            "schema": "evidence/v1",
            "scope": scope(),
            "binding": "b",
            "object": {"type": "issue", "native_id": "1", "revision": "1"},
            "evidence_id": id, "locator": "https://x.example.invalid/1",
            "valid_from": "2026-01-01T00:00:00Z", "recorded_at": "2026-01-01T00:00:00Z",
            "policy_epoch": epoch,
        })
    }

    fn external(records: &[serde_json::Value], current: u64) -> String {
        serde_json::json!({
            "schema": "kb-baseline.external/v1",
            "current_policy_epochs": [{"scope": scope(), "epoch": current}],
            "evidence": records,
        })
        .to_string()
    }

    fn with_canary(canary: &str) -> String {
        let mut item = record("a", 1);
        item["canaries"] = serde_json::json!([canary]);
        external(&[item], 1)
    }

    #[test]
    fn a_canary_needs_three_ascii_letters_or_digits_after_normalizing() {
        for short in ["-", "ID", "a-1", "__", "\u{200b}ab\u{ad}", "資料資料資料"] {
            let error = External::parse(&with_canary(short)).expect_err(short);
            assert!(!error.contains(short), "{error}");
        }
        for fine in [
            "abc",
            "ev-1",
            "RSTR",
            "ＲＳ１",
            "x\u{200b}y\u{ad}z",
            "資料 ABC",
        ] {
            assert!(External::parse(&with_canary(fine)).is_ok(), "{fine}");
        }
    }

    #[test]
    fn evidence_ids_must_be_unique() {
        let text = external(&[record("a", 1), record("a", 1)], 1);
        assert!(External::parse(&text).is_err());
        assert!(External::parse(&external(&[record("a", 1), record("b", 1)], 1)).is_ok());
    }

    #[test]
    fn the_epoch_of_a_record_is_the_one_of_its_scope_and_extra_scope_fields_do_not_matter() {
        let mut item = record("a", 1);
        item["scope"]["region"] = serde_json::json!("eu");
        let parsed = External::parse(&external(&[item], 4)).expect("parses");
        assert_eq!(parsed.epoch_of(&parsed.evidence[0]), Some(4));
        let mut other = parsed.evidence[0].clone();
        other.scope.repository = "elsewhere".to_owned();
        assert_eq!(parsed.epoch_of(&other), None);
    }

    #[test]
    fn a_scope_is_listed_once_and_with_every_field() {
        let mut twice: serde_json::Value =
            serde_json::from_str(&external(&[record("a", 1)], 1)).expect("json");
        let entry = twice["current_policy_epochs"][0].clone();
        twice["current_policy_epochs"] = serde_json::json!([entry.clone(), entry]);
        let error = External::parse(&twice.to_string()).expect_err("duplicate");
        assert!(error.contains("current_policy_epochs[1]"), "{error}");
        let mut blank: serde_json::Value =
            serde_json::from_str(&external(&[record("a", 1)], 1)).expect("json");
        blank["current_policy_epochs"][0]["scope"]["org"] = serde_json::json!("");
        assert!(External::parse(&blank.to_string()).is_err());
    }

    #[test]
    fn a_record_of_an_unlisted_scope_loads_but_has_no_epoch() {
        let mut empty: serde_json::Value =
            serde_json::from_str(&external(&[record("a", 9)], 1)).expect("json");
        empty["current_policy_epochs"] = serde_json::json!([]);
        let parsed = External::parse(&empty.to_string()).expect("parses");
        assert_eq!(parsed.epoch_of(&parsed.evidence[0]), None);
    }

    #[test]
    fn a_record_cannot_come_from_a_future_policy_epoch() {
        assert!(External::parse(&external(&[record("a", 3)], 2)).is_err());
        assert!(External::parse(&external(&[record("a", 2)], 2)).is_ok());
    }
}
