//! Knowledge platform service: the PostgreSQL schema, the database roles and the data access layer.

pub mod config;
pub mod db;
pub mod evidence_id;
pub mod scope;

pub use scope::TenantScope;
