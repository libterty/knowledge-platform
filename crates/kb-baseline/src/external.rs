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
        for (index, item) in external.evidence.iter().enumerate() {
            item.validate()
                .map_err(|reason| format!("evidence[{index}]: {reason}"))?;
        }
        Ok(external)
    }
}

impl Evidence {
    fn validate(&self) -> Result<(), String> {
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
        match required.iter().find(|(_, value)| value.is_empty()) {
            Some((field, _)) => Err(format!("`{field}` must not be empty")),
            None => Ok(()),
        }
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
