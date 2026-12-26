//! Evidence IDs: `ev-` plus the SHA-256 of the contract's preimage.

use kb_contract::{Object, Scope, Source, evidence_id_preimage};
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// `ev-` plus the 64 lowercase hex characters of the SHA-256 of [`evidence_id_preimage`].
///
/// `contracts/v1/evidence-id.vectors.json` holds the expected values; the tests below check all of them.
#[must_use]
pub fn evidence_id(scope: &Scope, source: &Source, binding: &str, object: &Object) -> String {
    let digest = Sha256::digest(evidence_id_preimage(scope, source, binding, object));
    let mut id = String::with_capacity(3 + 64);
    id.push_str("ev-");
    for byte in digest.iter() {
        // Writing to a String cannot fail.
        let _ = write!(id, "{byte:02x}");
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_contract::{Object, Scope, Source, evidence_id_preimage};
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Vectors {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        scope: Scope,
        source: Source,
        binding: String,
        object: Object,
        preimage_hex: String,
        evidence_id: String,
    }

    fn vectors() -> Vec<Case> {
        let text = include_str!("../../../contracts/v1/evidence-id.vectors.json");
        serde_json::from_str::<Vectors>(text).unwrap().cases
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn every_contract_vector_matches() {
        let cases = vectors();
        assert_eq!(cases.len(), 9);
        for case in cases {
            let preimage =
                evidence_id_preimage(&case.scope, &case.source, &case.binding, &case.object);
            assert_eq!(hex(&preimage), case.preimage_hex, "{}: preimage", case.name);
            let id = evidence_id(&case.scope, &case.source, &case.binding, &case.object);
            assert_eq!(id, case.evidence_id, "{}", case.name);
        }
    }

    #[test]
    fn another_source_instance_gives_another_id() {
        let case = vectors().into_iter().next().unwrap();
        let mut other = case.source.clone();
        other.instance = kb_contract::NonEmpty::parse("tracker-other.example.invalid").unwrap();
        let a = evidence_id(&case.scope, &case.source, &case.binding, &case.object);
        let b = evidence_id(&case.scope, &other, &case.binding, &case.object);
        assert_ne!(a, b);
    }

    #[test]
    fn the_format_is_ev_and_64_lowercase_hex() {
        let case = vectors().into_iter().next().unwrap();
        let id = evidence_id(&case.scope, &case.source, &case.binding, &case.object);
        let digits = id.strip_prefix("ev-").unwrap();
        assert_eq!(digits.len(), 64);
        assert!(
            digits
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
}
