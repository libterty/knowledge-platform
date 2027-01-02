//! Restoring a database without bringing revoked content back (decision C10).
//!
//! A restore brings back the database as it was at the backup: evidence revoked since then is
//! readable again and the ledger lacks the revocations made since. The answer has three parts:
//!
//! - **Export.** [`export_ledger`] writes the `revocations` ledger of the live database to a
//!   file that is kept outside the data backups. Only `revocations` is exported. `revoked_evidence`
//!   is what a revocation's walk of the lineage produces, and the replay walks the restored
//!   lineage again with the same code, so it is re-derived and not copied (a reviewed exception:
//!   see operations.md "Backup and restore"). Evidence written after the backup is not in the
//!   restored database and has no row to copy onto.
//! - **Quarantine.** [`quarantine`] marks the restored database. `kb-api` refuses every request
//!   while the mark is set. `kb-worker` does not read it, so purge jobs still run.
//! - **Replay.** [`replay`] applies, in epoch order and each row through the code that wrote it
//!   first, every exported ledger row the restored repository has not seen. It lifts the
//!   quarantine only when nothing is in the way: see [`Blocker`].
//!
//! The functions run as `kb_owner` (the `kb-restore` binary connects with `KB_OWNER_DATABASE_URL`).
//! A database cannot tell that it was restored, so the operator declares it with [`quarantine`]
//! before `kb-api` starts.

use crate::TenantScope;
use crate::db::evidence::{ReplayDeleteError, WriteError, replay_delete};
use crate::db::revoke::{RevokeError, lock_repository_exclusive, revoke_expecting};
use kb_contract::schema_tag::decode;
use kb_contract::{ObjectRef, RevokeRequest, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Connection;
use sqlx::postgres::{PgConnection, PgPool};
use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

const EXPORT_SCHEMA: &str = "ledger-export/v1";

/// The key of the advisory lock that serializes a replay and a quarantine declaration, per schema
/// (tests run many schemas in one database).
macro_rules! lock_key {
    () => {
        "hashtextextended('kb.restore.replay:' || current_schema(), 0)"
    };
}

/// The natural key of a repository. The numeric ID is not used: a repository created after the
/// backup can hold an ID the restored database gives to another one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RepositoryKey {
    pub tenant_key: String,
    pub org_key: String,
    pub provider_instance: String,
    pub provider_repo_id: String,
}

/// A repository and how many ledger rows it had when the export was taken.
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

/// One repository of an export: the epoch it ends at and its rows by epoch.
struct RepositoryPlan<'a> {
    epoch: i64,
    rows: BTreeMap<i64, &'a ExportRevocation>,
}

/// An export indexed by repository and epoch, so a lookup is a map lookup and a repeated epoch is
/// found before anything is written.
struct ExportIndex<'a> {
    repositories: BTreeMap<&'a RepositoryKey, RepositoryPlan<'a>>,
}

impl<'a> ExportIndex<'a> {
    fn new(export: &'a LedgerExport) -> Result<Self, RestoreError> {
        let mut repositories = BTreeMap::new();
        for listed in &export.repositories {
            let plan = RepositoryPlan {
                epoch: listed.policy_epoch,
                rows: BTreeMap::new(),
            };
            if listed.policy_epoch < 0 {
                return Err(RestoreError::Export("the export has a negative epoch"));
            }
            if repositories.insert(&listed.repository, plan).is_some() {
                return Err(RestoreError::Export("the export lists a repository twice"));
            }
        }
        for row in &export.revocations {
            let plan = repositories
                .get_mut(&row.repository)
                .ok_or(RestoreError::Export(
                    "a revocation names a repository the export does not list",
                ))?;
            if row.policy_epoch < 1 || row.policy_epoch > plan.epoch {
                return Err(RestoreError::Export(
                    "a revocation's epoch is outside the range of its repository",
                ));
            }
            if plan.rows.insert(row.policy_epoch, row).is_some() {
                return Err(RestoreError::Export("the export lists an epoch twice"));
            }
        }
        Ok(Self { repositories })
    }
}

impl RepositoryPlan<'_> {
    /// The rows after `restored_epoch` up to the epoch the export ends at, in order. `None` when
    /// one of them is missing.
    fn pending(&self, restored_epoch: i64) -> Option<Vec<&ExportRevocation>> {
        (restored_epoch + 1..=self.epoch)
            .map(|epoch| self.rows.get(&epoch).copied())
            .collect()
    }

    /// Whether every held row is the export's row at the same epoch, unchanged: same repository,
    /// binding, target, object, reason and time.
    fn same_history(&self, held: &[&ExportRevocation]) -> bool {
        held.iter().all(|row| {
            self.rows
                .get(&row.policy_epoch)
                .is_some_and(|theirs| theirs == row)
        })
    }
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
    /// text goes to a temporary file with a name of its own in the same directory first and is
    /// flushed to disk; the temporary file is then linked to `path`, which fails if `path`
    /// exists, and the directory is flushed, so a reader never sees half a file, an earlier export
    /// is never overwritten and the new name survives a crash. Only a temporary file this call
    /// created is removed.
    ///
    /// # Errors
    /// [`RestoreError::FileExists`] when `path` exists, [`RestoreError::FileWrite`] when the file
    /// or its directory cannot be written, [`RestoreError::Export`] when the export cannot be
    /// encoded.
    pub fn write_new(&self, path: &std::path::Path) -> Result<(), RestoreError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let text = self.to_json()?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(format!(
            ".tmp-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = std::path::PathBuf::from(temporary);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // `create_new` fails if the name exists, so what is removed below is always ours.
        let mut file = options
            .open(&temporary)
            .map_err(|_| RestoreError::FileWrite)?;
        let published = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::hard_link(&temporary, path))
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    RestoreError::FileExists
                } else {
                    RestoreError::FileWrite
                }
            });
        let _ = std::fs::remove_file(&temporary);
        published?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| RestoreError::FileWrite)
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
    /// The operator did not confirm that the export was taken after every ledger writer of the
    /// live service was stopped and drained. An export cannot prove that it is the newest ledger.
    NotConfirmedCurrent,
    /// The operator did not confirm that each binding's permissions were rechecked against its
    /// live source. No connector exists yet to do it (#153), so a person does, and says so.
    SourcesNotRechecked,
    /// The restored database has a repository the export does not list.
    RepositoryNotInExport { repository_id: i64 },
    /// The export lists a repository with ledger history that the restored database does not
    /// have (created after the backup). Its revocations would be lost: create it and its bindings
    /// first. A repository with no history is not a blocker.
    RepositoryNotRestored { policy_epoch: i64 },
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
    /// A replayed revocation took another epoch than the one it had, or the repository's epoch
    /// moved while the replay ran.
    EpochMismatch { repository_id: i64 },
}

impl fmt::Display for Blocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfirmedCurrent => f.write_str("the export was not confirmed to be current"),
            Self::SourcesNotRechecked => f.write_str(
                "the permissions of the bindings were not confirmed to be rechecked against their sources (#153)",
            ),
            Self::RepositoryNotInExport { repository_id } => {
                write!(f, "repository {repository_id} is not in the export")
            }
            Self::RepositoryNotRestored { policy_epoch } => write!(
                f,
                "the export has a repository with {policy_epoch} ledger rows that the database does not have"
            ),
            Self::ExportOlderThanDatabase { repository_id } => write!(
                f,
                "the export of repository {repository_id} is older than the database"
            ),
            Self::LedgerGap { repository_id } => write!(
                f,
                "the export of repository {repository_id} lacks a revocation"
            ),
            Self::BindingMissing { repository_id } => write!(
                f,
                "repository {repository_id}: a revocation names a binding the database does not have"
            ),
            Self::LedgerDiverged { repository_id } => write!(
                f,
                "repository {repository_id}: the restored ledger differs from the export"
            ),
            Self::EpochMismatch { repository_id } => write!(
                f,
                "repository {repository_id}: a replayed revocation took another epoch"
            ),
        }
    }
}

/// What a replay did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayReport {
    /// Ledger rows applied in this run.
    pub replayed: u64,
    pub blockers: Vec<Blocker>,
    /// Whether the quarantine is lifted now.
    pub released: bool,
}

/// What the operator states when running a replay. Nothing here is checked by the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayOptions {
    /// The export was taken after every ledger writer of the live service (revocations, ingestion
    /// with deletes) was stopped and drained, and they stay stopped through cutover.
    pub confirm_current: bool,
    /// Each binding's permissions were rechecked against its live source (#153).
    pub sources_rechecked: bool,
    /// How many generation numbers to reserve per repository at release, fenced at once, so a
    /// rebuild cannot reuse a number the live service already issued (operations.md step 6).
    pub reserve_generations: u32,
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
    /// The database is not quarantined: a replay changes a restored database only. Nothing was
    /// written.
    NotQuarantined,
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
            Self::NotQuarantined => f.write_str(
                "the database is not quarantined; run `kb-restore quarantine` on a restored database first",
            ),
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
    let repositories = read_repositories(&mut tx).await?;
    let revocations = read_ledger(&mut tx).await?;
    tx.commit().await?;
    Ok(LedgerExport {
        schema: EXPORT_SCHEMA.to_owned(),
        repositories: repositories
            .into_iter()
            .map(|r| ExportRepository {
                repository: r.key,
                policy_epoch: r.epoch,
            })
            .collect(),
        revocations,
    })
}

/// A repository of the database being read.
struct Restored {
    repository_id: i64,
    key: RepositoryKey,
    epoch: i64,
}

async fn read_repositories(conn: &mut PgConnection) -> Result<Vec<Restored>, sqlx::Error> {
    let rows: Vec<(i64, String, String, String, String, i64)> = sqlx::query_as(
        "SELECT repository_id, tenant_key, org_key, provider_instance, provider_repo_id, policy_epoch \
         FROM repositories ORDER BY tenant_key, org_key, provider_instance, provider_repo_id",
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(repository_id, tenant_key, org_key, provider_instance, provider_repo_id, epoch)| {
                Restored {
                    repository_id,
                    key: RepositoryKey {
                        tenant_key,
                        org_key,
                        provider_instance,
                        provider_repo_id,
                    },
                    epoch,
                }
            },
        )
        .collect())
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
/// Does nothing if it is marked already. It waits for a replay that is running (they share one
/// lock), so a declaration is never overtaken by a release that was already under way: the
/// database ends up quarantined.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn quarantine(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(concat!("SELECT pg_advisory_xact_lock(", lock_key!(), ")"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE service_state SET quarantined = true, changed_at = now() WHERE NOT quarantined",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await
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

/// Applies the ledger rows of `export` that the restored database has not seen, per repository in
/// epoch order, each through the code that wrote it first ([`apply_row`]). A replayed row takes a
/// new `recorded_at` and the epoch it had.
///
/// It refuses to run on a database that is not quarantined, and one replay runs at a time (the
/// second is refused with [`RestoreError::Busy`]). The export is indexed and refused before any
/// write if it lists a repository or an epoch twice.
///
/// The quarantine is lifted only when no [`Blocker`] is left and the operator confirmed both
/// things the database cannot check ([`ReplayOptions`]). The last check and the lift happen in one
/// transaction under the exclusive lock of every repository: final epochs and the exact ledger
/// rows are compared with the export, the restored `building` and `ready` snapshots are fenced,
/// generation numbers are reserved and fenced, and only then is the quarantine cleared. Progress
/// is kept when it does not lift: run it again with a better export and nothing is applied twice,
/// because a repository is replayed from its own epoch.
///
/// # Errors
/// [`RestoreError::Export`] when the export is not valid, [`RestoreError::NotQuarantined`],
/// [`RestoreError::Busy`], and [`RestoreError::Revoke`], [`RestoreError::Delete`] and
/// [`RestoreError::Db`] when the database refuses a statement. A row applied before the failure
/// stays applied.
pub async fn replay(
    pool: &PgPool,
    export: &LedgerExport,
    options: ReplayOptions,
) -> Result<ReplayReport, RestoreError> {
    let index = ExportIndex::new(export)?;
    // A session lock on a connection of its own, taken out of the pool: if this future is dropped
    // the connection is dropped with it and closes, which releases the lock. (A pooled connection
    // would go back to the pool with the lock still held.) `pool` needs a second connection for
    // the work. Failing at once beats waiting: by the time the lock is free, the other run has
    // done the work and this one's view of the ledger is stale.
    let mut guard = pool.acquire().await?.detach();
    let locked: bool =
        sqlx::query_scalar(concat!("SELECT pg_try_advisory_lock(", lock_key!(), ")"))
            .fetch_one(&mut guard)
            .await?;
    if !locked {
        return Err(RestoreError::Busy);
    }
    let result = replay_locked(pool, &index, options).await;
    // Closing the session releases the lock.
    let _ = guard.close().await;
    result
}

async fn replay_locked(
    pool: &PgPool,
    index: &ExportIndex<'_>,
    options: ReplayOptions,
) -> Result<ReplayReport, RestoreError> {
    if !is_quarantined(pool).await? {
        return Err(RestoreError::NotQuarantined);
    }
    // The plan is read from one snapshot.
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let restored = read_repositories(&mut tx).await?;
    let held = read_ledger(&mut tx).await?;
    tx.commit().await?;
    let held = group(&held);
    let mut report = ReplayReport {
        replayed: 0,
        blockers: Vec::new(),
        released: false,
    };
    for repository in &restored {
        let rows = held.get(&repository.key).map_or(&[][..], Vec::as_slice);
        replay_repository(pool, index, repository, rows, &mut report).await?;
    }
    report.blockers.extend(export_only(index, &restored));
    if !options.confirm_current {
        report.blockers.push(Blocker::NotConfirmedCurrent);
    }
    if !options.sources_rechecked {
        report.blockers.push(Blocker::SourcesNotRechecked);
    }
    if report.blockers.is_empty() {
        report.blockers = release(pool, index, options).await?;
        report.released = report.blockers.is_empty();
    }
    Ok(report)
}

fn group(rows: &[ExportRevocation]) -> BTreeMap<&RepositoryKey, Vec<&ExportRevocation>> {
    let mut grouped: BTreeMap<&RepositoryKey, Vec<&ExportRevocation>> = BTreeMap::new();
    for row in rows {
        grouped.entry(&row.repository).or_default().push(row);
    }
    grouped
}

/// The repositories the export lists with ledger history and the database does not have.
fn export_only(index: &ExportIndex<'_>, restored: &[Restored]) -> Vec<Blocker> {
    index
        .repositories
        .iter()
        .filter(|(key, plan)| plan.epoch > 0 && !restored.iter().any(|r| &r.key == **key))
        .map(|(_, plan)| Blocker::RepositoryNotRestored {
            policy_epoch: plan.epoch,
        })
        .collect()
}

/// The last check and the lift, in one transaction under the exclusive lock of every repository
/// (so no revocation, delete or snapshot can commit meanwhile): the epochs and ledger rows are read
/// again and must be the export's, exactly. Only then are the snapshots fenced, the generation
/// numbers reserved and the quarantine cleared, and the transaction committed. Returns what stands
/// in the way, if anything; the transaction is then rolled back.
async fn release(
    pool: &PgPool,
    index: &ExportIndex<'_>,
    options: ReplayOptions,
) -> Result<Vec<Blocker>, RestoreError> {
    let mut tx = pool.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar("SELECT repository_id FROM repositories ORDER BY 1")
        .fetch_all(&mut *tx)
        .await?;
    for id in &ids {
        lock_repository_exclusive(&mut tx, *id).await?;
    }
    // These statements start after the locks, so they see everything committed before them.
    let restored = read_repositories(&mut tx).await?;
    let held = read_ledger(&mut tx).await?;
    let blockers = final_blockers(index, &restored, &group(&held));
    if !blockers.is_empty() {
        return Ok(blockers);
    }
    if options.reserve_generations > 0 {
        for id in &ids {
            sqlx::query(
                "INSERT INTO snapshots (repository_id, git_sha) \
                 SELECT $1, repeat('0', 40) FROM generate_series(1, $2::int)",
            )
            .bind(id)
            .bind(i32::try_from(options.reserve_generations).unwrap_or(i32::MAX))
            .execute(&mut *tx)
            .await?;
        }
    }
    // The fail-closed fence of operations.md step 5: every snapshot that could answer is stopped,
    // the reserved placeholders included. New rebuilds are asked for after the service is open.
    sqlx::query("UPDATE snapshots SET state = 'fenced' WHERE state IN ('building', 'ready')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE service_state SET quarantined = false, changed_at = now() WHERE quarantined",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Vec::new())
}

/// The final check: every repository of the database is in the export, at the epoch the export
/// ends at, holding exactly the export's rows; and the export has no repository with history that
/// the database lacks.
fn final_blockers(
    index: &ExportIndex<'_>,
    restored: &[Restored],
    held: &BTreeMap<&RepositoryKey, Vec<&ExportRevocation>>,
) -> Vec<Blocker> {
    let mut blockers = export_only(index, restored);
    for repository in restored {
        let repository_id = repository.repository_id;
        let Some(plan) = index.repositories.get(&repository.key) else {
            blockers.push(Blocker::RepositoryNotInExport { repository_id });
            continue;
        };
        if repository.epoch != plan.epoch {
            blockers.push(Blocker::EpochMismatch { repository_id });
            continue;
        }
        let rows = held.get(&repository.key).map_or(&[][..], Vec::as_slice);
        if i64::try_from(rows.len()).ok() != Some(plan.epoch) || !plan.same_history(rows) {
            blockers.push(Blocker::LedgerDiverged { repository_id });
        }
    }
    blockers
}

async fn replay_repository(
    pool: &PgPool,
    index: &ExportIndex<'_>,
    repository: &Restored,
    held: &[&ExportRevocation],
    report: &mut ReplayReport,
) -> Result<(), RestoreError> {
    let repository_id = repository.repository_id;
    let Some(plan) = index.repositories.get(&repository.key) else {
        report
            .blockers
            .push(Blocker::RepositoryNotInExport { repository_id });
        return Ok(());
    };
    if plan.epoch < repository.epoch {
        report
            .blockers
            .push(Blocker::ExportOlderThanDatabase { repository_id });
        return Ok(());
    }
    if !plan.same_history(held) {
        report
            .blockers
            .push(Blocker::LedgerDiverged { repository_id });
        return Ok(());
    }
    let Some(pending) = plan.pending(repository.epoch) else {
        report.blockers.push(Blocker::LedgerGap { repository_id });
        return Ok(());
    };
    let scope = TenantScope::new(repository.key.tenant_key.as_str());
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
