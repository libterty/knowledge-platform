//! Repository: the identity of one repository knowledge base.

use crate::common::Scope;
use crate::schema_tag::{Record, Tag};
use serde::{Deserialize, Serialize};

/// A repository is identified by its scope alone. A rename changes `display_name` and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub schema: Tag<Repository>,
    pub scope: Scope,
    pub display_name: String,
    pub state: String,
}

impl Record for Repository {
    const SCHEMA: &'static str = "repository/v1";
}
