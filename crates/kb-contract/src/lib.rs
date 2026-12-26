//! Wire types for the knowledge platform v1 contracts.
//!
//! The JSON Schemas under `contracts/v1/` are the source of truth; these types mirror them.
//! This crate only describes data. It does no I/O and depends on `serde` and `serde_json` alone.
//!
//! Read a document with [`schema_tag::decode`]: it checks the `schema` tag first, so an unsupported
//! version is reported as one, and then runs the rules that span several fields.

pub mod api;
pub mod claim;
pub mod common;
pub mod error;
pub mod evidence;
mod optional;
pub mod policy;
pub mod relation;
pub mod repository;
pub mod safe_int;
pub mod schema_tag;
pub mod snapshot;
pub mod source_binding;
pub mod staleness;

pub use api::*;
pub use claim::{Claim, ClaimKind, ClaimState};
pub use common::*;
pub use evidence::{Evidence, evidence_id_preimage};
pub use policy::{ModelRestrictions, Policy};
pub use relation::{Location, NodeRef, Relation, RelationClaim, Resolution, SnapshotKey};
pub use repository::Repository;
pub use snapshot::{Snapshot, SnapshotState, SourceCheckpoint};
pub use source_binding::SourceBinding;
pub use staleness::is_permission_stale;
