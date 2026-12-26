//! The outbox worker: takes `index` jobs, builds the search entry of the evidence and marks the job done.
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
//! The error codes are fixed words. They never carry text from a source or from the database, and
//! the log lines hold only ids and those codes.

use crate::db::evidence::KIND_INDEX;
use crate::db::outbox::{
    ErrorCode, FailureOutcome, OutboxJob, claim_next, mark_done, record_failure, tenant_of,
};
use crate::db::search::index_evidence;
use sqlx::postgres::{PgConnection, PgPool};
use std::future::Future;
use std::time::Duration;

const MIN_POLL: Duration = Duration::from_millis(250);
const MAX_POLL: Duration = Duration::from_secs(5);

const CODE_REPOSITORY_MISSING: &str = "repository_missing";
const CODE_EVIDENCE_NOT_IN_TENANT: &str = "evidence_not_in_tenant";
const CODE_UNKNOWN_KIND: &str = "unknown_kind";
const CODE_DB_ERROR: &str = "db_error";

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
    Failed(&'static str),
}

/// The work of one job. Runs inside a savepoint, which the caller releases or rolls back.
async fn work(conn: &mut PgConnection, job: &OutboxJob) -> Result<JobResult, sqlx::Error> {
    let Some(scope) = tenant_of(conn, job.repository_id).await? else {
        return Ok(JobResult::Failed(CODE_REPOSITORY_MISSING));
    };
    if job.kind != KIND_INDEX {
        return Ok(JobResult::Failed(CODE_UNKNOWN_KIND));
    }
    if index_evidence(&scope, conn, &job.evidence_id).await? {
        Ok(JobResult::Done)
    } else {
        Ok(JobResult::Failed(CODE_EVIDENCE_NOT_IN_TENANT))
    }
}

async fn process(conn: &mut PgConnection, job: &OutboxJob) -> Result<Outcome, sqlx::Error> {
    sqlx::query("SAVEPOINT job").execute(&mut *conn).await?;
    let result = match work(conn, job).await {
        Ok(result) => result,
        Err(_) => JobResult::Failed(CODE_DB_ERROR),
    };
    match result {
        JobResult::Done => {
            sqlx::query("RELEASE SAVEPOINT job")
                .execute(&mut *conn)
                .await?;
            mark_done(conn, job.outbox_id).await?;
            Ok(Outcome::Done)
        }
        JobResult::Failed(failure) => {
            let error_code = ErrorCode::parse(failure)
                .map_err(|_| sqlx::Error::Protocol("invalid error code".into()))?;
            sqlx::query("ROLLBACK TO SAVEPOINT job")
                .execute(&mut *conn)
                .await?;
            let outcome = record_failure(conn, job.outbox_id, &error_code).await?;
            tracing::warn!(
                outbox_id = job.outbox_id,
                evidence_id = %job.evidence_id,
                code = failure,
                "job failed"
            );
            Ok(match outcome {
                Some(FailureOutcome::Failed) => Outcome::Failed,
                _ => Outcome::Retry,
            })
        }
    }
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
