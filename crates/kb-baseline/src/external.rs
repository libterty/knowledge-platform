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
use crate::time::Timestamp;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct External {
    pub schema: String,
    /// The policy epoch of the permission store now. Visibility is judged against it even when a
    /// review is replayed at an earlier `as_of`, so a revocation also covers history.
    pub current_policy_epoch: u64,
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
    pub fn parse(text: &str) -> Result<Self, String> {
        let external: Self = format::parse("external", text)?;
        let mut ids = std::collections::HashSet::new();
        for (index, item) in external.evidence.iter().enumerate() {
            item.validate(external.current_policy_epoch)
                .map_err(|reason| format!("evidence[{index}]: {reason}"))?;
            if !ids.insert(item.evidence_id.as_str()) {
                return Err(format!("evidence[{index}]: `evidence_id` is used twice"));
            }
        }
        Ok(external)
    }
}

impl Evidence {
    fn validate(&self, current_epoch: u64) -> Result<(), String> {
        if self.schema != "evidence/v1" {
            return Err(format!(
                "schema must be \"evidence/v1\", found {:?}",
                self.schema
            ));
        }
        let required = [
            ("scope.tenant", &self.scope.tenant),
            ("scope.org", &self.scope.org),
            ("scope.provider_instance", &self.scope.provider_instance),
            ("scope.repository", &self.scope.repository),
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
        if self.policy_epoch > current_epoch {
            return Err("`policy_epoch` is newer than `current_policy_epoch`".to_owned());
        }
        Ok(())
    }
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

    fn record(id: &str, epoch: u64) -> serde_json::Value {
        serde_json::json!({
            "schema": "evidence/v1",
            "scope": {"tenant": "t", "org": "o", "provider_instance": "p", "repository": "r"},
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
            "current_policy_epoch": current,
            "evidence": records,
        })
        .to_string()
    }

    #[test]
    fn evidence_ids_must_be_unique() {
        let text = external(&[record("a", 1), record("a", 1)], 1);
        assert!(External::parse(&text).is_err());
        assert!(External::parse(&external(&[record("a", 1), record("b", 1)], 1)).is_ok());
    }

    #[test]
    fn a_record_cannot_come_from_a_future_policy_epoch() {
        assert!(External::parse(&external(&[record("a", 3)], 2)).is_err());
        assert!(External::parse(&external(&[record("a", 2)], 2)).is_ok());
    }
}
