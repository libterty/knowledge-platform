//! Policy: what a scope allows, versioned by epoch.

use crate::common::{NonEmpty, Retention, Scope};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRestrictions {
    pub external_model: bool,
    pub regions: Vec<NonEmpty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub schema: Tag<Policy>,
    pub scope: Scope,
    #[serde(deserialize_with = "crate::safe_int::safe_u64")]
    pub epoch: u64,
    pub identity: NonEmpty,
    pub purposes: Vec<NonEmpty>,
    pub recipients: Vec<NonEmpty>,
    pub retention: Retention,
    pub model_restrictions: ModelRestrictions,
}

impl Record for Policy {
    const SCHEMA: &'static str = "policy/v1";
}
