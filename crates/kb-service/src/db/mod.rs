//! Data access. Every query function takes a `TenantScope` first and filters by it.

pub(crate) mod candidates;
mod delete;
pub mod evidence;
pub mod outbox;
pub mod query;
pub mod relations;
pub mod revoke;
pub mod search;
pub mod snapshots;
pub mod sync;

use sqlx::migrate::{MigrateError, Migrator};
use sqlx::postgres::PgPool;

/// The migrations in `migrations/`, embedded at build time. Forward only.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Applies the migrations that are not applied yet. Connect as `kb_owner`.
///
/// # Errors
/// Fails when the database refuses a statement or an applied migration no longer matches its file.
pub async fn migrate(pool: &PgPool) -> Result<(), MigrateError> {
    MIGRATOR.run(pool).await
}
