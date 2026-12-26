//! SourceBinding: an approved connection between one repository and one source.

use crate::common::{NonEmpty, Retention, Scope, Source};
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};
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
    pub purpose: NonEmpty,
    pub region: NonEmpty,
    pub retention: Retention,
    /// Required and non-zero: a binding without a limit would let old permission checks live forever.
    #[serde(deserialize_with = "crate::safe_int::safe_nonzero_u64")]
    pub max_permission_age_seconds: NonZeroU64,
}

impl Record for SourceBinding {
    const SCHEMA: &'static str = "source-binding/v1";
}
