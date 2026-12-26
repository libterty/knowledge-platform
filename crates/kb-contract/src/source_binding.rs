//! SourceBinding: an approved connection between one repository and one source.

use crate::common::{NonEmpty, Retention, Scope, Source};
use crate::error::ContractError;
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::num::{NonZeroU32, NonZeroU64};

/// What may be read from a source, by whom, for what, and how long a permission check stays valid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub schema: Tag<SourceBinding>,
    pub repository: Scope,
    pub binding: NonEmpty,
    pub config_version: NonZeroU32,
    pub source: Source,
    pub approved_scope: NonEmpty,
    pub owner: NonEmpty,
    /// The purposes a query may name to read this source. At least one, none twice.
    pub purposes: Vec<NonEmpty>,
    pub region: NonEmpty,
    pub retention: Retention,
    /// Required and non-zero: a binding without a limit would let old permission checks live forever.
    #[serde(deserialize_with = "crate::safe_int::safe_nonzero_u64")]
    pub max_permission_age_seconds: NonZeroU64,
}

impl Record for SourceBinding {
    const SCHEMA: &'static str = "source-binding/v1";

    fn validate(&self) -> Result<(), ContractError> {
        if self.purposes.is_empty() {
            return Err(ContractError::Invalid(
                "purposes must hold at least one entry".into(),
            ));
        }
        let mut seen = HashSet::new();
        if self.purposes.iter().all(|p| seen.insert(p.as_str())) {
            Ok(())
        } else {
            Err(ContractError::Invalid(
                "purposes must not repeat a value".into(),
            ))
        }
    }
}
