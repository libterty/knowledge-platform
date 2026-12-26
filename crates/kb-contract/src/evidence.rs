//! Evidence: one piece of source material, with where it came from and who may see it.
//!
//! Evidence has no pull request fields. The same evidence answers a review query and an
//! onboarding query; what differs is the query, not the evidence.

use crate::common::{
    ContentDigest, Derivation, EvidenceId, Locator, NonEmpty, Object, Retention, Scope,
    Sensitivity, Source, Timestamp, check_validity,
};
use crate::error::ContractError;
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};

const EVIDENCE_ID_DOMAIN: &str = "kb-evidence-id/v1";

/// The bytes an evidence ID is derived from: `ev-` plus the lowercase hex SHA-256 of this value.
///
/// Every field is written as an 8-byte big-endian length followed by its UTF-8 bytes, so no choice
/// of field values can move a boundary: `("a|b", "c")` and `("a", "b|c")` differ. The first field
/// is the domain tag `kb-evidence-id/v1`; then tenant, org, provider instance and repository of the
/// scope, the source's provider and instance, the binding, and the object's type, native ID,
/// revision and fragment (empty when absent; a present fragment is never empty).
///
/// The source is part of the ID because a binding name is chosen by whoever configures it: two
/// bindings of one repository with the same name and the same native ID, on two different trackers,
/// must not collide.
///
/// This crate has no hash function. The service hashes this value; `contracts/v1/evidence-id.vectors.json`
/// holds the expected preimage and ID for fixed inputs so both sides can check themselves.
#[must_use]
pub fn evidence_id_preimage(
    scope: &Scope,
    source: &Source,
    binding: &str,
    object: &Object,
) -> Vec<u8> {
    let fields = [
        EVIDENCE_ID_DOMAIN,
        scope.tenant.as_str(),
        scope.org.as_str(),
        scope.provider_instance.as_str(),
        scope.repository.as_str(),
        source.provider.as_str(),
        source.instance.as_str(),
        binding,
        object.object_type.as_str(),
        object.native_id.as_str(),
        object.revision.as_str(),
        object.fragment.as_ref().map_or("", NonEmpty::as_str),
    ];
    let mut out = Vec::new();
    for field in fields {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    out
}

/// Cross-field rules shared by [`Evidence`] and the ingest item that becomes one.
pub(crate) fn check_evidence_parts(
    object: &Object,
    event_time: Option<Timestamp>,
    valid_from: Timestamp,
    valid_to: Option<Timestamp>,
) -> Result<(), ContractError> {
    object.validate()?;
    if event_time.is_none() && !object.is_code() {
        return Err(ContractError::Invalid(
            "event_time is required for an external fact".into(),
        ));
    }
    check_validity(valid_from, valid_to)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub schema: Tag<Evidence>,
    pub evidence_id: EvidenceId,
    pub scope: Scope,
    pub binding: NonEmpty,
    pub source: Source,
    pub object: Object,
    pub locator: Locator,
    pub content_digest: ContentDigest,
    pub retrieved_at: Timestamp,
    /// When the fact happened in the source. Code evidence may leave it out.
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub event_time: Option<Timestamp>,
    pub recorded_at: Timestamp,
    pub valid_from: Timestamp,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub valid_to: Option<Timestamp>,
    pub sensitivity: Sensitivity,
    pub acl_version: NonEmpty,
    pub acl_checked_at: Timestamp,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub policy_epoch: u64,
    pub retention: Retention,
    #[serde(
        default,
        deserialize_with = "crate::optional::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub derivation: Option<Derivation>,
}

impl Record for Evidence {
    const SCHEMA: &'static str = "evidence/v1";

    fn validate(&self) -> Result<(), ContractError> {
        check_evidence_parts(
            &self.object,
            self.event_time,
            self.valid_from,
            self.valid_to,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_tag::decode;
    use serde_json::{Value, json};

    fn ne(text: &str) -> NonEmpty {
        NonEmpty::parse(text).unwrap()
    }

    fn scope(repository: &str) -> Scope {
        Scope {
            tenant: ne("tenant-a"),
            org: ne("example-org"),
            provider_instance: ne("scm.example.invalid"),
            repository: ne(repository),
        }
    }

    fn source(provider: &str, instance: &str) -> Source {
        Source {
            provider: ne(provider),
            instance: ne(instance),
        }
    }

    fn issue(native_id: &str, fragment: Option<&str>) -> Object {
        Object {
            object_type: ne("issue"),
            native_id: ne(native_id),
            revision: ne("3"),
            fragment: fragment.map(ne),
        }
    }

    fn preimage_from(source: &Source, binding: &str, object: &Object) -> Vec<u8> {
        evidence_id_preimage(&scope("repo-17"), source, binding, object)
    }

    fn preimage(binding: &str, object: &Object) -> Vec<u8> {
        preimage_from(
            &source("tracker", "tracker-east.example.invalid"),
            binding,
            object,
        )
    }

    #[test]
    fn preimage_is_stable_for_the_same_input() {
        assert_eq!(
            preimage("tracker-east", &issue("42", None)),
            preimage("tracker-east", &issue("42", None))
        );
    }

    #[test]
    fn preimage_has_a_fixed_layout() {
        // u64 big-endian length, then the bytes, for each field in order. First field is the domain tag.
        let bytes = evidence_id_preimage(
            &Scope {
                tenant: ne("t"),
                org: ne("o"),
                provider_instance: ne("p"),
                repository: ne("r"),
            },
            &source("sp", "si"),
            "b",
            &Object {
                object_type: ne("issue"),
                native_id: ne("42"),
                revision: ne("3"),
                fragment: None,
            },
        );
        let mut want = Vec::new();
        for field in [
            "kb-evidence-id/v1",
            "t",
            "o",
            "p",
            "r",
            "sp",
            "si",
            "b",
            "issue",
            "42",
            "3",
            "",
        ] {
            want.extend_from_slice(&(field.len() as u64).to_be_bytes());
            want.extend_from_slice(field.as_bytes());
        }
        assert_eq!(bytes, want);
    }

    #[test]
    fn different_bindings_give_different_inputs() {
        assert_eq!(
            preimage("tracker-east", &issue("42", None)).len(),
            preimage("tracker-west", &issue("42", None)).len()
        );
        assert_ne!(
            preimage("tracker-east", &issue("42", None)),
            preimage("tracker-west", &issue("42", None))
        );
    }

    #[test]
    fn the_same_binding_and_object_on_another_source_gives_another_input() {
        let object = issue("42", None);
        let base = preimage_from(
            &source("tracker", "tracker-east.example.invalid"),
            "b",
            &object,
        );
        for other in [
            source("tracker", "tracker-west.example.invalid"),
            source("other-tracker", "tracker-east.example.invalid"),
        ] {
            assert_ne!(base, preimage_from(&other, "b", &object));
        }
    }

    #[test]
    fn delimiter_characters_cannot_shift_field_boundaries() {
        let a = evidence_id_preimage(
            &scope("repo-17"),
            &source("t", "i"),
            "a|b",
            &issue("c", None),
        );
        let b = evidence_id_preimage(
            &scope("repo-17"),
            &source("t", "i"),
            "a",
            &issue("b|c", None),
        );
        assert_ne!(a, b);
        let c = preimage("ab", &issue("c", None));
        let d = preimage("a", &issue("bc", None));
        assert_ne!(c, d);
        // A character moved across the provider and instance boundary.
        let e = preimage_from(&source("ab", "c"), "b", &issue("42", None));
        let f = preimage_from(&source("a", "bc"), "b", &issue("42", None));
        assert_ne!(e, f);
    }

    #[test]
    fn fragment_revision_and_repository_all_matter() {
        let base = preimage("b", &issue("42", None));
        assert_ne!(base, preimage("b", &issue("42", Some("comment-1"))));
        let mut other_rev = issue("42", None);
        other_rev.revision = ne("4");
        assert_ne!(base, preimage("b", &other_rev));
        assert_ne!(
            base,
            evidence_id_preimage(
                &scope("repo-18"),
                &source("tracker", "tracker-east.example.invalid"),
                "b",
                &issue("42", None)
            )
        );
    }

    fn base() -> Value {
        json!({
            "schema": "evidence/v1",
            "evidence_id": format!("ev-{}", "0".repeat(64)),
            "scope": {"tenant": "t", "org": "example-org", "provider_instance": "p", "repository": "r"},
            "binding": "tracker-east",
            "source": {"provider": "tracker", "instance": "tracker.example.invalid"},
            "object": {"type": "issue", "native_id": "42", "revision": "3"},
            "locator": "https://tracker.example.invalid/issues/42?rev=3",
            "content_digest": format!("sha256:{}", "1".repeat(64)),
            "retrieved_at": "2026-01-04T08:00:00Z",
            "event_time": "2026-01-03T08:00:00Z",
            "recorded_at": "2026-01-04T09:00:00Z",
            "valid_from": "2026-01-03T08:00:00Z",
            "sensitivity": "internal",
            "acl_version": "acl-7",
            "acl_checked_at": "2026-01-04T08:30:00Z",
            "policy_epoch": 5,
            "retention": {"policy": "default"}
        })
    }

    fn with(key: &str, value: Value) -> Value {
        let mut v = base();
        v[key] = value;
        v
    }

    #[test]
    fn a_complete_external_evidence_decodes() {
        let e: Evidence = decode(&base()).unwrap();
        assert_eq!(e.policy_epoch, 5);
        assert_eq!(serde_json::to_value(&e).unwrap(), base());
    }

    #[test]
    fn external_facts_need_an_event_time() {
        let mut v = base();
        v.as_object_mut().unwrap().remove("event_time");
        assert!(decode::<Evidence>(&v).is_err());
    }

    #[test]
    fn code_evidence_may_omit_the_event_time() {
        let mut v = with(
            "object",
            json!({"type": "file", "native_id": "src/a.rs", "revision": "a".repeat(40)}),
        );
        v.as_object_mut().unwrap().remove("event_time");
        assert!(decode::<Evidence>(&v).is_ok());
    }

    #[test]
    fn valid_to_before_valid_from_is_rejected() {
        assert!(decode::<Evidence>(&with("valid_to", json!("2026-01-02T00:00:00Z"))).is_err());
        assert!(decode::<Evidence>(&with("valid_to", json!("2026-01-03T08:00:00Z"))).is_ok());
    }

    #[test]
    fn a_code_object_with_a_short_revision_is_rejected() {
        let v = with(
            "object",
            json!({"type": "file", "native_id": "a", "revision": "a".repeat(39)}),
        );
        assert!(decode::<Evidence>(&v).is_err());
    }

    #[test]
    fn an_empty_fragment_is_rejected() {
        let v = with(
            "object",
            json!({"type": "issue", "native_id": "42", "revision": "3", "fragment": ""}),
        );
        assert!(decode::<Evidence>(&v).is_err());
    }

    #[test]
    fn bad_locator_digest_and_zero_acl_inputs_are_rejected() {
        assert!(decode::<Evidence>(&with("locator", json!("javascript:alert(1)"))).is_err());
        assert!(decode::<Evidence>(&with("content_digest", json!("md5:abc"))).is_err());
        assert!(decode::<Evidence>(&with("policy_epoch", json!(-1))).is_err());
        assert!(decode::<Evidence>(&with("sensitivity", json!(7))).is_err());
    }

    #[test]
    fn unknown_sensitivity_text_is_read_as_unknown() {
        let e: Evidence = decode(&with("sensitivity", json!("eyes-only"))).unwrap();
        assert_eq!(e.sensitivity.effective(), Sensitivity::Restricted);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        assert!(decode::<Evidence>(&with("added_in_a_later_minor", json!({"x": 1}))).is_ok());
    }
}
