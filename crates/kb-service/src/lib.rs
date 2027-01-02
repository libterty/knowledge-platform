//! Knowledge platform service: the PostgreSQL schema, the database roles and the data access layer.

pub mod auth;
pub mod config;
pub mod db;
pub mod evidence_id;
pub mod http;
pub mod restore;
pub mod scope;
pub mod share;
pub mod shutdown;

pub mod worker;

pub use scope::TenantScope;

// The unit tests that need a database share the helpers of the integration tests. They refer to
// this crate by its public name, so the crate has to know it.
#[cfg(all(test, feature = "db-tests"))]
extern crate self as kb_service;
#[cfg(all(test, feature = "db-tests"))]
#[path = "../tests/common/mod.rs"]
mod test_support;
