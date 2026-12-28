//! The outbox: work a worker still has to do, queued in the same transaction as the evidence.
//!
//! These functions are the one exception to "the first argument is a `TenantScope`". A worker
//! serves every tenant, so it claims the next due row whichever repository it belongs to. A job
//! carries its `repository_id`, and everything the worker then reads or writes goes through
//! functions that do take a scope.
//!
//! The pattern: begin a transaction, `claim_next`, do the work, `mark_done` or `record_failure`,
//! commit. The row stays locked until the transaction ends. If the worker crashes or drops the
//! transaction, the lock goes away and the row is due again, so no lease or timer is needed.

use super::evidence::KIND_INDEX;
use super::revoke::KIND_PURGE;
use super::snapshots::KIND_BUILD_SNAPSHOT;
use crate::TenantScope;
use sqlx::postgres::PgConnection;
use std::fmt;

/// A row fails for good at this many failed attempts.
pub const MAX_ATTEMPTS: i32 = 5;
/// The first retry waits this long. Each further failure doubles it.
const BASE_DELAY_SECONDS: f64 = 5.0;
const MAX_DELAY_SECONDS: f64 = 3600.0;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OutboxJob {
    pub outbox_id: i64,
    pub repository_id: i64,
    pub kind: String,
    /// The evidence of an `index` or `purge` job. None for a `build_snapshot` job.
    pub evidence_id: Option<String>,
    /// The generation of a `build_snapshot` job. None for the others.
    pub generation: Option<i64>,
    pub attempts: i32,
}

/// What a job asks for, read from its kind and the column that kind uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job<'a> {
    Index(&'a str),
    Purge(&'a str),
    BuildSnapshot(i64),
    /// A kind this worker does not know, or a row whose columns do not fit its kind.
    Unknown,
}

impl OutboxJob {
    #[must_use]
    pub fn job(&self) -> Job<'_> {
        match (
            self.kind.as_str(),
            self.evidence_id.as_deref(),
            self.generation,
        ) {
            (KIND_INDEX, Some(evidence_id), None) => Job::Index(evidence_id),
            (KIND_PURGE, Some(evidence_id), None) => Job::Purge(evidence_id),
            (KIND_BUILD_SNAPSHOT, None, Some(generation)) => Job::BuildSnapshot(generation),
            _ => Job::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOutcome {
    /// Due again after a delay.
    Retry,
    /// Out of attempts. The row is no longer claimed.
    Failed,
}

/// Why a job failed, as a short code: 1 to 64 characters of `a-z`, `0-9` and `_`.
///
/// Free text could carry content from a source, and this value ends up in logs and dashboards, so
/// the type does not allow any. The database checks the same rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorCode(String);

impl ErrorCode {
    /// # Errors
    /// Returns the text back when it is not a code.
    pub fn parse(text: &str) -> Result<Self, String> {
        let valid = (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err("an error code is 1 to 64 characters of a-z, 0-9 and _".to_owned())
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Locks the oldest due pending row, skipping rows other transactions hold. Call it inside a transaction.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn claim_next(conn: &mut PgConnection) -> Result<Option<OutboxJob>, sqlx::Error> {
    sqlx::query_as(
        "SELECT outbox_id, repository_id, kind, evidence_id, generation, attempts FROM outbox \
         WHERE state = 'pending' AND available_at <= now() \
         ORDER BY available_at, outbox_id LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(conn)
    .await
}

/// The tenant of a job's repository, from the database and nowhere else. This is how a worker gets
/// the [`TenantScope`] it needs for everything else it reads or writes. `None` when the repository
/// does not exist.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn tenant_of(
    conn: &mut PgConnection,
    repository_id: i64,
) -> Result<Option<TenantScope>, sqlx::Error> {
    let tenant: Option<String> =
        sqlx::query_scalar("SELECT tenant_key FROM repositories WHERE repository_id = $1")
            .bind(repository_id)
            .fetch_optional(conn)
            .await?;
    Ok(tenant.map(TenantScope::new))
}

/// Marks a pending row done. Returns `false` when the row is not pending.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn mark_done(conn: &mut PgConnection, outbox_id: i64) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outbox SET state = 'done', updated_at = now() WHERE outbox_id = $1 AND state = 'pending'",
    )
    .bind(outbox_id)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Counts a failed attempt. The row is due again after a delay that doubles each time, or
/// fails for good at [`MAX_ATTEMPTS`]. Returns `None` when the row is not pending.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn record_failure(
    conn: &mut PgConnection,
    outbox_id: i64,
    code: &ErrorCode,
) -> Result<Option<FailureOutcome>, sqlx::Error> {
    let state: Option<String> = sqlx::query_scalar(
        "UPDATE outbox SET \
            attempts = attempts + 1, \
            state = CASE WHEN attempts + 1 >= $2 THEN 'failed' ELSE 'pending' END, \
            available_at = CASE WHEN attempts + 1 >= $2 THEN available_at \
                ELSE now() + make_interval(secs => LEAST($3::float8 * power(2, attempts), $4::float8)) END, \
            last_error_code = $5, \
            updated_at = now() \
         WHERE outbox_id = $1 AND state = 'pending' \
         RETURNING state",
    )
    .bind(outbox_id)
    .bind(MAX_ATTEMPTS)
    .bind(BASE_DELAY_SECONDS)
    .bind(MAX_DELAY_SECONDS)
    .bind(code.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(state.map(|state| {
        if state == "failed" {
            FailureOutcome::Failed
        } else {
            FailureOutcome::Retry
        }
    }))
}

/// Fails a pending row for good at once, for a cause a retry can not change. Counts the attempt.
/// Returns `false` when the row is not pending.
///
/// # Errors
/// Fails when the database refuses the statement.
pub async fn fail_permanently(
    conn: &mut PgConnection,
    outbox_id: i64,
    code: &ErrorCode,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outbox SET attempts = attempts + 1, state = 'failed', last_error_code = $2, \
            updated_at = now() WHERE outbox_id = $1 AND state = 'pending'",
    )
    .bind(outbox_id)
    .bind(code.as_str())
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_short_lowercase_words() {
        for ok in ["e", "source_timeout", "http_502", &"a".repeat(64)] {
            assert!(ErrorCode::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn free_text_is_not_a_code() {
        for bad in [
            "",
            "Timeout",
            "has space",
            "a-b",
            "token=abc",
            "訂單",
            "line\nbreak",
            &"a".repeat(65),
        ] {
            assert!(ErrorCode::parse(bad).is_err(), "{bad:?}");
        }
    }
}
