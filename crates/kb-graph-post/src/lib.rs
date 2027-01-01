//! `kb-graph-post`: posts the batches `kb-graph` wrote to `/v1/ingest` (#7), as a connector client.
//!
//! This is the only step of the graph builder that uses the network. `kb-graph` reads the
//! untrusted repository and has no network; this binary reads only the batch files it wrote and
//! never opens a repository, so the process that holds the token never parses source.
//!
//! Re-posting is safe. The service answers `unchanged` for an item it already has with the same
//! digest and the same claims. It rewrites no content, appends no claim set and queues nothing; it
//! records one permission-check row per item. So after a failure, run the same command again on
//! the same directory: the batches that were accepted come back `unchanged`, and the run goes on
//! where it stopped.
//!
//! Replay only the newest build of a commit. Replaying an older directory after a newer build for
//! the same commit appends the old claims as the newest claim set.

mod batches;
pub mod cli;
mod client;
mod endpoint;
mod error;
mod open;
mod token;

use std::path::PathBuf;
use std::time::Duration;

use kb_contract::{ErrorCode, IngestResponse, IngestStatus};

pub use batches::MAX_BATCH_BYTES;
use batches::Reload;
pub use client::{Client, Reply};
pub use endpoint::Endpoint;
pub use error::Error;
pub use token::Token;

/// Default for [`Options::timeout`]: the service reads a body for at most 10 seconds and then
/// needs time to write it.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Options {
    /// The output directory of `kb-graph`.
    pub dir: PathBuf,
    pub endpoint: Endpoint,
    pub token: Token,
    /// Time limit of each request, connection to last byte.
    pub timeout: Duration,
}

/// What a run posted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub batches: usize,
    pub items: usize,
    pub created: usize,
    pub unchanged: usize,
}

impl Report {
    fn add(&mut self, answer: &IngestResponse) {
        for result in &answer.items {
            match result.status {
                IngestStatus::Created => self.created += 1,
                IngestStatus::Unchanged => self.unchanged += 1,
            }
        }
        self.items += answer.items.len();
        self.batches += 1;
    }
}

/// Posts every batch of the directory in order and stops at the first one that fails.
///
/// # Errors
/// The directory is not a valid batch directory (nothing is sent then), a request fails, or the
/// service refuses a batch. The message says which batch, and how many before it were accepted.
pub fn post_all(options: &Options) -> Result<Report, Error> {
    let batches = batches::read(&options.dir)?;
    if batches.is_empty() {
        return Ok(Report::default());
    }
    let client = Client::new(&options.endpoint, &options.token, options.timeout)?;
    let total = batches.len();
    let mut report = Report::default();
    for batch in &batches {
        // One batch in memory at a time: read again here, checked against the digest of the
        // first read, and these are the bytes that are sent.
        let bytes = load(batch, report.batches, total)?;
        let outcome = client
            .post(&bytes)
            .map_err(|err| {
                format!(
                    "the request failed: {err}. The batch may or may not have been applied, and posting it again is safe"
                )
            })
            .and_then(|reply| check(reply, batch.items));
        match outcome {
            Ok(answer) => report.add(&answer),
            Err(why) => {
                return Err(Error::new(
                    &batch.name,
                    format!(
                        "{why} ({} of {total} batches were accepted before it; post the same directory again to go on)",
                        report.batches
                    ),
                ));
            }
        }
    }
    Ok(report)
}

/// The bytes of `batch`, or an error that says whether to post the directory again or build it
/// again. `accepted` of `total` batches were accepted before it.
fn load(batch: &batches::Batch, accepted: usize, total: usize) -> Result<Vec<u8>, Error> {
    let (err, hint) = match batch.load() {
        Ok(bytes) => return Ok(bytes),
        Err(Reload::Changed(err)) => (
            err,
            "the directory changed while it was being posted, so build it again with kb-graph before posting, instead of posting this directory again",
        ),
        Err(Reload::Unreadable(err)) => (
            err,
            "post the same directory again once the file can be read; if it was changed or removed, build it again with kb-graph instead",
        ),
    };
    Err(Error::new(
        &batch.name,
        format!(
            "{} ({accepted} of {total} batches were accepted before it; {hint})",
            err.reason()
        ),
    ))
}

/// The answer to a batch of `items` items, or what went wrong.
fn check(reply: Reply, items: usize) -> Result<IngestResponse, String> {
    match reply {
        Reply::Accepted(answer) if answer.items.len() == items => Ok(answer),
        Reply::Accepted(answer) => Err(format!(
            "the service answered {} results for {items} items",
            answer.items.len()
        )),
        Reply::Refused {
            status,
            code: Some(code),
            item,
            ..
        } => {
            let item = item.map_or_else(String::new, |i| format!(", item {i}"));
            Err(format!(
                "the service refused it with {status} {}{item}; none of its items were written",
                code_name(code)
            ))
        }
        Reply::Refused {
            status, read_error, ..
        } => {
            let read =
                read_error.map_or_else(String::new, |e| format!(" (reading the body failed: {e})"));
            Err(format!(
                "the answer was {status}{read}, not an error from the service; the batch may or may not have been applied, and posting it again is safe"
            ))
        }
    }
}

fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}
