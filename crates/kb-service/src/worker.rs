//! The outbox worker: takes `index` jobs, builds the search entry of the evidence, takes `purge`
//! jobs, deletes what revoked evidence left behind, takes `build_snapshot` jobs, builds and
//! publishes a snapshot, and marks the job done.
//!
//! One job is one transaction: claim it (`FOR UPDATE SKIP LOCKED`, so two workers never take the
//! same row), do the work, record the result, commit. A crash or a dropped connection rolls the
//! transaction back and releases the row, which is claimable again, so no job is lost.
//!
//! The work runs inside a savepoint. In PostgreSQL a failed statement aborts the whole transaction,
//! so without one the failure could not be recorded: the savepoint is rolled back and the failure
//! is written in the same transaction. A failure is counted and retried with a growing delay
//! until `MAX_ATTEMPTS` (see `db::outbox`).
//!
//! The error codes are fixed words, or `db_` and the five-character SQLSTATE the database gave. They never carry text from a source or from the database, and
//! the log lines hold only ids and those codes.

use crate::TenantScope;
use crate::db::outbox::{
    ErrorCode, FailureOutcome, Job, OutboxJob, claim_next, fail_permanently, mark_done,
    record_failure, tenant_of,
};
use crate::db::revoke::{is_revoked, purge_evidence};
use crate::db::search::index_evidence;
use crate::db::snapshots::{get, materialize, publish};
use sqlx::Transaction;
use sqlx::postgres::{PgConnection, PgPool, Postgres};
use std::future::Future;
use std::time::Duration;

const MIN_POLL: Duration = Duration::from_millis(250);
const MAX_POLL: Duration = Duration::from_secs(5);

const CODE_REPOSITORY_MISSING: &str = "repository_missing";
const CODE_EVIDENCE_NOT_IN_TENANT: &str = "evidence_not_in_tenant";
const CODE_UNKNOWN_KIND: &str = "unknown_kind";
const CODE_NOT_REVOKED: &str = "not_revoked";
const CODE_DB_ERROR: &str = "db_error";
const CODE_BODY_TOO_LARGE: &str = "body_too_large";
const CODE_SNAPSHOT_MISSING: &str = "snapshot_missing";
const CODE_RELATION_TOO_LARGE: &str = "relation_too_large";

/// What one call of [`run_once`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// No job was due.
    Idle,
    /// A job was done.
    Done,
    /// A job failed and is due again after a delay.
    Retry,
    /// A job failed for the last time.
    Failed,
}

/// How a job went, before the result is written.
enum JobResult {
    Done,
    /// Failed, and a retry may help: counted, and due again after a delay.
    Failed(String),
    /// Failed, and a retry can not help: the job is closed at once.
    Permanent(String),
}

/// SQLSTATE `program_limit_exceeded`: PostgreSQL's answer to a text too long for a tsvector.
const PROGRAM_LIMIT_EXCEEDED: &str = "54000";

/// The work of one job. Runs inside a savepoint, which the caller releases or rolls back.
async fn work(
    tx: &mut Transaction<'_, Postgres>,
    job: &OutboxJob,
) -> Result<JobResult, sqlx::Error> {
    let Some(scope) = tenant_of(tx, job.repository_id).await? else {
        return Ok(JobResult::Failed(CODE_REPOSITORY_MISSING.to_owned()));
    };
    match job.job() {
        Job::Index(evidence_id) => index(&scope, tx, evidence_id).await,
        Job::Purge(evidence_id) => purge(tx, evidence_id).await,
        Job::BuildSnapshot(generation) => {
            build_snapshot(&scope, tx, job.repository_id, generation).await
        }
        Job::Unknown => Ok(JobResult::Failed(CODE_UNKNOWN_KIND.to_owned())),
    }
}

/// Builds the relations of a snapshot and publishes it. The whole build is one transaction (the
/// job's), so a crash or a failure leaves no relation behind and the job runs again from the start.
/// A snapshot that is not building any more, because an earlier run of this job committed, is
/// done: there is nothing left to build.
async fn build_snapshot(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    repository_id: i64,
    generation: i64,
) -> Result<JobResult, sqlx::Error> {
    let Some(snapshot) = get(scope, tx, repository_id, generation).await? else {
        return Ok(JobResult::Failed(CODE_SNAPSHOT_MISSING.to_owned()));
    };
    if snapshot.state != "building" {
        return Ok(JobResult::Done);
    }
    materialize(scope, tx, repository_id, generation).await?;
    publish(scope, tx, repository_id, generation).await?;
    Ok(JobResult::Done)
}

/// Builds the search entry. Evidence that is revoked gets none, and the job is done: there is
/// nothing left to retry, and the purge job of the revocation removes the rest.
async fn index(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    evidence_id: &str,
) -> Result<JobResult, sqlx::Error> {
    if index_evidence(scope, tx, evidence_id).await? || is_revoked(scope, tx, evidence_id).await? {
        Ok(JobResult::Done)
    } else {
        Ok(JobResult::Failed(CODE_EVIDENCE_NOT_IN_TENANT.to_owned()))
    }
}

/// Deletes the content of revoked evidence. A job for evidence that is not revoked is a fault
/// somewhere else: nothing is deleted and the failure is recorded.
async fn purge(conn: &mut PgConnection, evidence_id: &str) -> Result<JobResult, sqlx::Error> {
    if purge_evidence(conn, evidence_id).await? {
        Ok(JobResult::Done)
    } else {
        Ok(JobResult::Failed(CODE_NOT_REVOKED.to_owned()))
    }
}

/// `db_<sqlstate>` (for example `db_23514`) for an error the database reported, `db_error` for
/// anything else. A SQLSTATE is five characters from a fixed alphabet, so the code is short and
/// safe to store and log. The message, the SQL and the values are never used.
fn db_error_code(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|code| code.to_ascii_lowercase())
        .filter(|code| {
            code.len() == 5
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        .map_or_else(|| CODE_DB_ERROR.to_owned(), |code| format!("db_{code}"))
}

/// The code for a value too long for the database to store, by what the job writes: a text for
/// the search entry, or an edge for a relation.
const fn too_long_code(job: Job<'_>) -> &'static str {
    match job {
        Job::BuildSnapshot(_) => CODE_RELATION_TOO_LARGE,
        _ => CODE_BODY_TOO_LARGE,
    }
}

fn classify(result: Result<JobResult, sqlx::Error>, job: Job<'_>) -> JobResult {
    match result {
        Ok(result) => result,
        Err(error) => {
            let too_long = error
                .as_database_error()
                .and_then(|e| e.code())
                .is_some_and(|code| code == PROGRAM_LIMIT_EXCEEDED);
            if too_long {
                JobResult::Permanent(too_long_code(job).to_owned())
            } else {
                JobResult::Failed(db_error_code(&error))
            }
        }
    }
}

async fn process(
    tx: &mut Transaction<'_, Postgres>,
    job: &OutboxJob,
) -> Result<Outcome, sqlx::Error> {
    sqlx::query("SAVEPOINT job").execute(&mut **tx).await?;
    let result = classify(work(tx, job).await, job.job());
    if let JobResult::Done = result {
        sqlx::query("RELEASE SAVEPOINT job")
            .execute(&mut **tx)
            .await?;
        mark_done(tx, job.outbox_id).await?;
        return Ok(Outcome::Done);
    }
    let (failure, permanent) = match result {
        JobResult::Failed(code) => (code, false),
        JobResult::Permanent(code) => (code, true),
        JobResult::Done => return Ok(Outcome::Done),
    };
    let error_code = ErrorCode::parse(&failure)
        .map_err(|_| sqlx::Error::Protocol("invalid error code".into()))?;
    sqlx::query("ROLLBACK TO SAVEPOINT job")
        .execute(&mut **tx)
        .await?;
    tracing::warn!(
        outbox_id = job.outbox_id,
        evidence_id = job.evidence_id.as_deref(),
        generation = job.generation,
        code = %failure,
        "job failed"
    );
    if permanent {
        fail_permanently(tx, job.outbox_id, &error_code).await?;
        return Ok(Outcome::Failed);
    }
    Ok(
        match record_failure(tx, job.outbox_id, &error_code).await? {
            Some(FailureOutcome::Failed) => Outcome::Failed,
            _ => Outcome::Retry,
        },
    )
}

/// Takes the next due job, if there is one, and handles it in one transaction.
///
/// # Errors
/// Fails when the database refuses a statement outside the job's own work (claiming, the savepoint,
/// recording the result, committing). The transaction is rolled back and the job stays as it was.
pub async fn run_once(pool: &PgPool) -> Result<Outcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(job) = claim_next(&mut tx).await? else {
        tx.commit().await?;
        return Ok(Outcome::Idle);
    };
    let outcome = process(&mut tx, &job).await?;
    tx.commit().await?;
    Ok(outcome)
}

/// Runs jobs until `shutdown` completes. Waits 250 ms when the queue is empty, doubling up to 5 s
/// while it stays empty. The job in progress is finished before the loop stops.
pub async fn run(pool: &PgPool, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    let mut delay = MIN_POLL;
    loop {
        let busy = match run_once(pool).await {
            Ok(Outcome::Idle) => false,
            Ok(_) => true,
            Err(_) => {
                tracing::error!(code = "worker_db_error", "outbox step failed");
                false
            }
        };
        delay = if busy {
            MIN_POLL
        } else {
            (delay * 2).min(MAX_POLL)
        };
        let wait = if busy { Duration::ZERO } else { delay };
        tokio::select! {
            biased;
            () = &mut shutdown => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_too_long_for_the_database_is_named_after_what_the_job_writes() {
        assert_eq!(too_long_code(Job::Index("ev")), "body_too_large");
        assert_eq!(too_long_code(Job::BuildSnapshot(1)), "relation_too_large");
    }

    #[test]
    fn an_error_that_is_not_from_the_database_has_the_plain_code() {
        assert_eq!(db_error_code(&sqlx::Error::PoolTimedOut), "db_error");
        assert_eq!(
            db_error_code(&sqlx::Error::Protocol("x=secret".into())),
            "db_error"
        );
    }
}
