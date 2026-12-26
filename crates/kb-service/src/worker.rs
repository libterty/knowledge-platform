//! The outbox worker: takes `index` jobs, builds the search entry of the evidence, takes `purge`
//! jobs, deletes what revoked evidence left behind, and marks the job done.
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
use crate::db::evidence::KIND_INDEX;
use crate::db::outbox::{
    ErrorCode, FailureOutcome, OutboxJob, claim_next, fail_permanently, mark_done, record_failure,
    tenant_of,
};
use crate::db::revoke::{KIND_PURGE, is_revoked, purge_evidence};
use crate::db::search::index_evidence;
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
    match job.kind.as_str() {
        KIND_INDEX => index(&scope, tx, job).await,
        KIND_PURGE => purge(tx, job).await,
        _ => Ok(JobResult::Failed(CODE_UNKNOWN_KIND.to_owned())),
    }
}

/// Builds the search entry. Evidence that is revoked gets none, and the job is done: there is
/// nothing left to retry, and the purge job of the revocation removes the rest.
async fn index(
    scope: &TenantScope,
    tx: &mut Transaction<'_, Postgres>,
    job: &OutboxJob,
) -> Result<JobResult, sqlx::Error> {
    if index_evidence(scope, tx, &job.evidence_id).await?
        || is_revoked(scope, tx, &job.evidence_id).await?
    {
        Ok(JobResult::Done)
    } else {
        Ok(JobResult::Failed(CODE_EVIDENCE_NOT_IN_TENANT.to_owned()))
    }
}

/// Deletes the content of revoked evidence. A job for evidence that is not revoked is a fault
/// somewhere else: nothing is deleted and the failure is recorded.
async fn purge(conn: &mut PgConnection, job: &OutboxJob) -> Result<JobResult, sqlx::Error> {
    if purge_evidence(conn, &job.evidence_id).await? {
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

fn classify(result: Result<JobResult, sqlx::Error>) -> JobResult {
    match result {
        Ok(result) => result,
        Err(error) => {
            let too_long = error
                .as_database_error()
                .and_then(|e| e.code())
                .is_some_and(|code| code == PROGRAM_LIMIT_EXCEEDED);
            if too_long {
                JobResult::Permanent(CODE_BODY_TOO_LARGE.to_owned())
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
    let result = classify(work(tx, job).await);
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
        evidence_id = %job.evidence_id,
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
    fn an_error_that_is_not_from_the_database_has_the_plain_code() {
        assert_eq!(db_error_code(&sqlx::Error::PoolTimedOut), "db_error");
        assert_eq!(
            db_error_code(&sqlx::Error::Protocol("x=secret".into())),
            "db_error"
        );
    }
}
