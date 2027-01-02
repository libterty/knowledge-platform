//! Restoring a database without bringing revoked content back (decision C10).
//!
//! A restore brings back the database as it was at the backup: evidence revoked since then is
//! readable again and the ledger lacks the revocations made since. The answer has three parts:
//!
//! - **Export.** [`export_ledger`] writes the `revocations` ledger of the live database to a
//!   file that is kept outside the data backups. Only `revocations` is exported: `revoked_evidence`
//!   is what a revocation's walk of the lineage produces, and the restored lineage is the one to
//!   walk, so it is recomputed by the replay and not copied (evidence written after the backup is
//!   not in the restored database and has no row to copy onto).
//! - **Quarantine.** [`quarantine`] marks the restored database. `kb-api` refuses every request
//!   while the mark is set. `kb-worker` does not read it, so purge jobs still run.
//! - **Replay.** [`replay`] applies, in epoch order and through the ordinary [`revoke`] path, every
//!   exported revocation the restored repository has not seen, and lifts the quarantine only when
//!   nothing in the way of completeness is left: see [`Blocker`].
//!
//! The functions run as `kb_owner` (the `kb-restore` binary connects with `KB_OWNER_DATABASE_URL`).
//! A database cannot tell that it was restored, so the operator declares it with [`quarantine`]
//! before `kb-api` starts.

use crate::TenantScope;
use crate::db::evidence::{ReplayDeleteError, WriteError, replay_delete};
use crate::db::revoke::{RevokeError, revoke_expecting};
use kb_contract::schema_tag::decode;
use kb_contract::{ObjectRef, RevokeRequest, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::postgres::{PgConnection, PgPool};
use std::fmt;
use std::io::Write;

const EXPORT_SCHEMA: &str = "ledger-export/v1";

/// The natural key of a repository. The numeric ID is not used: a repository created after the
/// backup can hold an ID the restored database gives to another one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryKey {
    pub tenant_key: String,
    pub org_key: String,
    pub provider_instance: String,
    pub provider_repo_id: String,
}

/// A repository and how many revocations it had when the export was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRepository {
    #[serde(flatten)]
    pub repository: RepositoryKey,
    pub policy_epoch: i64,
}

/// One ledger row. The binding is named by its key, which is stable across a restore. The reason is
/// text a person wrote: the file is as sensitive as a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRevocation {
    #[serde(flatten)]
    pub repository: RepositoryKey,
    pub binding_key: String,
    pub target: String,
    pub object_type: Option<String>,
    pub native_id: Option<String>,
    pub revision: Option<String>,
    pub fragment: Option<String>,
    pub reason: String,
    /// `YYYY-MM-DDTHH:MM:SSZ`.
    pub effective_at: String,
    pub policy_epoch: i64,
}

/// The revocation ledger of a live database, as kept outside the data backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerExport {
    pub schema: String,
    pub repositories: Vec<ExportRepository>,
    pub revocations: Vec<ExportRevocation>,
}

impl LedgerExport {
    /// # Errors
    /// [`RestoreError::Export`] when the text is not a ledger export of this version.
    pub fn from_json(text: &str) -> Result<Self, RestoreError> {
        let export: Self = serde_json::from_str(text)
            .map_err(|_| RestoreError::Export("the file is not a ledger export"))?;
        if export.schema == EXPORT_SCHEMA {
            Ok(export)
        } else {
            Err(RestoreError::Export(
                "the ledger export version is not supported",
            ))
        }
    }

    /// Writes the export to a new file `path`, mode 0600, never replacing a file that exists. The
    /// text goes to a temporary file in the same directory first and is flushed to disk; the
    /// temporary file is then linked to `path`, which fails if `path` exists, so a reader never
    /// sees half a file and an earlier export is never overwritten.
    ///
    /// # Errors
    /// [`RestoreError::FileExists`] when `path` exists, [`RestoreError::FileWrite`] when the file
    /// cannot be written, [`RestoreError::Export`] when the export cannot be encoded.
    pub fn write_new(&self, path: &std::path::Path) -> Result<(), RestoreError> {
        let text = self.to_json()?;
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(format!(".tmp-{}", std::process::id()));
        let temporary = std::path::PathBuf::from(temporary);
        let written = (|| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })();
        let linked = written.and_then(|()| std::fs::hard_link(&temporary, path));
        // Best effort: a leftover temporary file holds the same text, with the same mode.
        let _ = std::fs::remove_file(&temporary);
        linked.map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                RestoreError::FileExists
            } else {
                RestoreError::FileWrite
            }
        })
    }

    /// # Errors
    /// [`RestoreError::Export`] when the export cannot be encoded.
    pub fn to_json(&self) -> Result<String, RestoreError> {
        serde_json::to_string_pretty(self)
            .map_err(|_| RestoreError::Export("the export could not be encoded"))
    }
}

/// Why a replay did not lift the quarantine. The database stays quarantined while there is any.
/// `repository_id` is the ID in the restored database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    /// The operator did not confirm that the export was taken after the live service stopped
    /// taking revocations. An export cannot prove that it is the newest ledger.
    NotConfirmedCurrent,
    /// The restored database has a repository the export does not list.
    RepositoryNotInExport { repository_id: i64 },
    /// The export stops at an epoch below the restored repository's: it is older than the backup.
    ExportOlderThanDatabase { repository_id: i64 },
    /// The export lacks a revocation between the restored epoch and the exported one.
    LedgerGap { repository_id: i64 },
    /// A revocation the restored database already holds differs from the export's revocation at
    /// the same epoch (another binding, object, reason or time), or the export lacks it: the two
    /// ledgers are not the same history, and counting epochs proves nothing.
    LedgerDiverged { repository_id: i64 },
    /// A revocation names a binding the restored database does not have (created after the
    /// backup). Its later revocations are not applied, because epochs follow each other.
    BindingMissing { repository_id: i64 },
    /// A replayed revocation took another epoch than the one it had.
    EpochMismatch { repository_id: i64 },
}

impl fmt::Display for Blocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfirmedCurrent => f.write_str("the export was not confirmed to be current"),
            Self::RepositoryNotInExport { repository_id } => {
                write!(f, "repository {repository_id} is not in the export")
            }
            Self::ExportOlderThanDatabase { repository_id } => {
                write!(
                    f,
                    "the export of repository {repository_id} is older than the database"
                )
            }
            Self::LedgerGap { repository_id } => {
                write!(
                    f,
                    "the export of repository {repository_id} lacks a revocation"
                )
            }
            Self::BindingMissing { repository_id } => {
                write!(
                    f,
                    "repository {repository_id}: a revocation names a binding the database does not have"
                )
            }
            Self::LedgerDiverged { repository_id } => {
                write!(
                    f,
                    "repository {repository_id}: the restored ledger differs from the export"
                )
            }
            Self::EpochMismatch { repository_id } => {
                write!(
                    f,
                    "repository {repository_id}: a replayed revocation took another epoch"
                )
            }
        }
    }
}

/// What a replay did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayReport {
    /// Revocations applied in this run.
    pub replayed: u64,
    pub blockers: Vec<Blocker>,
    /// Whether the quarantine is lifted now.
    pub released: bool,
}

#[derive(Debug)]
pub enum RestoreError {
    /// The export file is unusable. A fixed text: nothing from the file.
    Export(&'static str),
    /// `write_new`: the target file exists. It is left as it was.
    FileExists,
    /// `write_new`: the file could not be written.
    FileWrite,
    /// Another replay holds the replay lock of this database.
    Busy,
    Revoke(RevokeError),
    /// A delete row could not be re-applied.
    Delete(WriteError),
    Db(sqlx::Error),
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Export(why) => f.write_str(why),
            Self::FileExists => f.write_str("the file exists already; it was not overwritten"),
            Self::FileWrite => f.write_str("the file could not be written"),
            Self::Busy => f.write_str("another replay is running on this database"),
            Self::Revoke(error) => write!(f, "replay failed: {error}"),
            Self::Delete(error) => write!(f, "replay of a delete failed: {error}"),
            Self::Db(error) => write!(f, "database error: {error}"),
        }
    }
}

impl std::error::Error for RestoreError {}

impl From<sqlx::Error> for RestoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

/// Reads the ledger of the database, for a copy kept outside the data backups.
///
/// # Errors
/// Fails when the database refuses a statement.
pub async fn export_ledger(pool: &PgPool) -> Result<LedgerExport, RestoreError> {
    // One snapshot for both reads: a revocation between two statements would list an epoch whose
    // row is not in the file.
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let repositories: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT tenant_key, org_key, provider_instance, provider_repo_id, policy_epoch \
         FROM repositories ORDER BY tenant_key, org_key, provider_instance, provider_repo_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    let revocations = read_ledger(&mut tx).await?;
    tx.commit().await?;
    Ok(LedgerExport {
        schema: EXPORT_SCHEMA.to_owned(),
        repositories: repositories
            .into_iter()
            .map(
                |(tenant_key, org_key, provider_instance, provider_repo_id, policy_epoch)| {
                    ExportRepository {
                        repository: RepositoryKey {
                            tenant_key,
                            org_key,
                            provider_instance,
                            provider_repo_id,
                        },
                        policy_epoch,
                    }
                },
            )
            .collect(),
        revocations,
    })
}

/// Every ledger row, by repository and epoch.
async fn read_ledger(conn: &mut PgConnection) -> Result<Vec<ExportRevocation>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.tenant_key, r.org_key, r.provider_instance, r.provider_repo_id, b.binding_key, \
             v.target, v.object_type, v.native_id, v.revision, v.fragment, v.reason, \
             extract(epoch FROM v.effective_at)::bigint, v.policy_epoch \
         FROM revocations v \
         JOIN repositories r ON r.repository_id = v.repository_id \
         JOIN source_bindings b ON b.binding_id = v.binding_id \
         ORDER BY r.tenant_key, r.org_key, r.provider_instance, r.provider_repo_id, v.policy_epoch",
    )
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(ExportRevocation::from).collect())
}

type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    i64,
);

impl From<Row> for ExportRevocation {
    fn from(row: Row) -> Self {
        let (tenant_key, org_key, provider_instance, provider_repo_id, binding_key, target) =
            (row.0, row.1, row.2, row.3, row.4, row.5);
        Self {
            repository: RepositoryKey {
                tenant_key,
                org_key,
                provider_instance,
                provider_repo_id,
            },
            binding_key,
            target,
            object_type: row.6,
            native_id: row.7,
            revision: row.8,
            fragment: row.9,
            reason: row.10,
            effective_at: Timestamp::from_unix(row.11).to_string(),
            policy_epoch: row.12,
        }
    }
}

/// Marks the database as restored: `kb-api` refuses every request until [`replay`] lifts it.
/// Does nothing if it is marked already.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn quarantine(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE service_state SET quarantined = true, changed_at = now() WHERE NOT quarantined",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether `kb-api` refuses requests. An unreadable state is an error, and the caller refuses.
///
/// # Errors
/// Fails when the database refuses the statement or the state row is gone.
pub async fn is_quarantined(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT quarantined FROM service_state")
        .fetch_one(pool)
        .await
}

fn request_of(row: &ExportRevocation) -> Result<RevokeRequest, RestoreError> {
    let mut request = json!({
        "schema": "revoke-request/v1",
        "target": row.target,
        "binding": row.binding_key,
        "reason": row.reason,
        "effective_at": row.effective_at,
    });
    if let (Some(object_type), Some(native_id), Some(revision)) =
        (&row.object_type, &row.native_id, &row.revision)
    {
        let mut object = json!({"type": object_type, "native_id": native_id, "revision": revision});
        if let (Some(fragment), Some(map)) = (&row.fragment, object.as_object_mut()) {
            map.insert("fragment".to_owned(), json!(fragment));
        }
        if let Some(map) = request.as_object_mut() {
            map.insert("object".to_owned(), object);
        }
    }
    decode(&request).map_err(|_| RestoreError::Export("a revocation in the export is not valid"))
}

/// Applies the revocations of `export` that the restored database has not seen, per repository in
/// epoch order, through [`revoke`]: the same lineage walk and purge jobs as a live revocation. A
/// replayed revocation takes a new `recorded_at` and the epoch it had.
///
/// The quarantine is lifted only when no [`Blocker`] is left and `confirm_current` is true: the
/// operator states that the export was taken after the live service stopped taking revocations
/// (or that the live service is gone). Progress is kept when it does not lift: run it again with a
/// better export and nothing is applied twice, because a repository is replayed from its own epoch.
///
/// # Errors
/// [`RestoreError::Export`] when a revocation in the export is not valid, [`RestoreError::Revoke`]
/// and [`RestoreError::Db`] when the database refuses a statement. A revocation applied before the
/// failure stays applied.
pub async fn replay(
    pool: &PgPool,
    export: &LedgerExport,
    confirm_current: bool,
) -> Result<ReplayReport, RestoreError> {
    // One replay at a time on a database: a session lock, held on its own connection for the whole
    // run and keyed by schema (tests run many schemas in one database). `pool` therefore needs a
    // second connection for the revocations. Failing at once beats waiting: by the time the lock
    // is free, the other run has done the work and this one's view of the ledger is stale.
    let mut guard = pool.acquire().await?;
    let locked: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtextextended('kb.restore.replay:' || current_schema(), 0))",
    )
    .fetch_one(&mut *guard)
    .await?;
    if !locked {
        return Err(RestoreError::Busy);
    }
    let result = replay_locked(pool, export, confirm_current).await;
    // The lock is the session's: unlock it before the connection goes back to the pool. If this
    // fails the connection is closed instead, which releases it as well.
    let unlocked = sqlx::query(
        "SELECT pg_advisory_unlock(hashtextextended('kb.restore.replay:' || current_schema(), 0))",
    )
    .execute(&mut *guard)
    .await;
    if unlocked.is_err() {
        let _ = guard.close().await;
    }
    result
}

async fn replay_locked(
    pool: &PgPool,
    export: &LedgerExport,
    confirm_current: bool,
) -> Result<ReplayReport, RestoreError> {
    let held = read_ledger(&mut *pool.acquire().await?).await?;
    let restored: Vec<(i64, String, String, String, String, i64)> = sqlx::query_as(
        "SELECT repository_id, tenant_key, org_key, provider_instance, provider_repo_id, policy_epoch \
         FROM repositories ORDER BY repository_id",
    )
    .fetch_all(pool)
    .await?;
    let mut report = ReplayReport {
        replayed: 0,
        blockers: Vec::new(),
        released: false,
    };
    for (repository_id, tenant_key, org_key, provider_instance, provider_repo_id, epoch) in restored
    {
        let key = RepositoryKey {
            tenant_key,
            org_key,
            provider_instance,
            provider_repo_id,
        };
        let held: Vec<&ExportRevocation> = held.iter().filter(|r| r.repository == key).collect();
        replay_repository(
            pool,
            export,
            (repository_id, &key, epoch),
            &held,
            &mut report,
        )
        .await?;
    }
    if !confirm_current {
        report.blockers.push(Blocker::NotConfirmedCurrent);
    }
    if report.blockers.is_empty() {
        sqlx::query(
            "UPDATE service_state SET quarantined = false, changed_at = now() WHERE quarantined",
        )
        .execute(pool)
        .await?;
        report.released = true;
    }
    Ok(report)
}

/// The revocations of the repository past `restored_epoch`, in epoch order: exactly the epochs
/// after the restored one up to `exported_epoch`, each once. `None` when one is missing or repeated.
fn pending_rows<'a>(
    export: &'a LedgerExport,
    key: &RepositoryKey,
    restored_epoch: i64,
    exported_epoch: i64,
) -> Option<Vec<&'a ExportRevocation>> {
    let mut pending: Vec<&ExportRevocation> = export
        .revocations
        .iter()
        .filter(|r| &r.repository == key && r.policy_epoch > restored_epoch)
        .collect();
    pending.sort_by_key(|r| r.policy_epoch);
    let complete = i64::try_from(pending.len()).ok() == Some(exported_epoch - restored_epoch)
        && pending
            .iter()
            .zip(restored_epoch + 1..)
            .all(|(row, epoch)| row.policy_epoch == epoch);
    complete.then_some(pending)
}

/// Whether every ledger row the restored database holds is also in the export, unchanged: same
/// repository, epoch, binding, target, object, reason and time.
fn same_history(export: &LedgerExport, held: &[&ExportRevocation]) -> bool {
    held.iter()
        .all(|row| export.revocations.iter().any(|theirs| theirs == *row))
}

async fn replay_repository(
    pool: &PgPool,
    export: &LedgerExport,
    (repository_id, key, restored_epoch): (i64, &RepositoryKey, i64),
    held: &[&ExportRevocation],
    report: &mut ReplayReport,
) -> Result<(), RestoreError> {
    let Some(listed) = export.repositories.iter().find(|r| &r.repository == key) else {
        report
            .blockers
            .push(Blocker::RepositoryNotInExport { repository_id });
        return Ok(());
    };
    if listed.policy_epoch < restored_epoch {
        report
            .blockers
            .push(Blocker::ExportOlderThanDatabase { repository_id });
        return Ok(());
    }
    if !same_history(export, held) {
        report
            .blockers
            .push(Blocker::LedgerDiverged { repository_id });
        return Ok(());
    }
    let Some(pending) = pending_rows(export, key, restored_epoch, listed.policy_epoch) else {
        report.blockers.push(Blocker::LedgerGap { repository_id });
        return Ok(());
    };
    let scope = TenantScope::new(key.tenant_key.as_str());
    for row in pending {
        if let Some(blocker) = apply_row(pool, &scope, repository_id, row).await? {
            report.blockers.push(blocker);
            return Ok(());
        }
        report.replayed += 1;
    }
    Ok(())
}

/// Applies one ledger row through the code that wrote it first: a `delete` row through the delete
/// path (`replay_delete`), a `binding` or `object` row through the revoke path. `None` when it
/// took the epoch it had, otherwise what stands in the way.
async fn apply_row(
    pool: &PgPool,
    scope: &TenantScope,
    repository_id: i64,
    row: &ExportRevocation,
) -> Result<Option<Blocker>, RestoreError> {
    if row.target == "delete" {
        return apply_delete(pool, scope, repository_id, row).await;
    }
    let request = request_of(row)?;
    match revoke_expecting(scope, pool, repository_id, &request, row.policy_epoch).await {
        Ok(done) if i64::try_from(done.policy_epoch).ok() == Some(row.policy_epoch) => Ok(None),
        Ok(_) | Err(RevokeError::EpochMoved) => Ok(Some(Blocker::EpochMismatch { repository_id })),
        Err(RevokeError::UnknownBinding) => Ok(Some(Blocker::BindingMissing { repository_id })),
        Err(error) => Err(RestoreError::Revoke(error)),
    }
}

async fn apply_delete(
    pool: &PgPool,
    scope: &TenantScope,
    repository_id: i64,
    row: &ExportRevocation,
) -> Result<Option<Blocker>, RestoreError> {
    const BAD: RestoreError = RestoreError::Export("a delete in the export is not valid");
    let (Some(object_type), Some(native_id)) = (&row.object_type, &row.native_id) else {
        return Err(BAD);
    };
    let mut object = json!({"type": object_type, "native_id": native_id});
    if let (Some(fragment), Some(map)) = (&row.fragment, object.as_object_mut()) {
        map.insert("fragment".to_owned(), json!(fragment));
    }
    let object: ObjectRef = serde_json::from_value(object).map_err(|_| BAD)?;
    let observed_at = Timestamp::parse(&row.effective_at).map_err(|_| BAD)?;
    let delete = (row.binding_key.as_str(), &object, observed_at);
    match replay_delete(scope, pool, repository_id, delete, row.policy_epoch).await {
        Ok(()) => Ok(None),
        Err(ReplayDeleteError::EpochMoved) => Ok(Some(Blocker::EpochMismatch { repository_id })),
        Err(ReplayDeleteError::UnknownBinding) => {
            Ok(Some(Blocker::BindingMissing { repository_id }))
        }
        Err(ReplayDeleteError::Write(error)) => Err(RestoreError::Delete(error)),
    }
}
