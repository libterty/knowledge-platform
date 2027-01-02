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
//! The binding's sync cursor (ADR 0004) is read first and is the fence of every batch; the last
//! batch also advances it to the commit of the build, in the same transaction as its items. A
//! batch that was accepted before a crash was written without advancing the cursor, so the next
//! run reads the same cursor, sends it again (`unchanged`) and advances once at the end. The
//! commit comes from the items (every one is a code object of the same full SHA, which the
//! contract already checks), so nothing else has to agree with it. A directory with no batches has
//! no commit, and the service refuses a request without items, so the cursor is not advanced.
//!
//! When the cursor already holds the build's commit, the batches are posted again fence-only and
//! the cursor is not advanced: each post records a permission check per item, and skipping it
//! would let the evidence go stale until the next commit.
//!
//! The cursor only moves forward along history. The client cannot order commits, so `kb-graph`
//! writes `manifest.json` with the commit and, when it verified one, the commit the build
//! followed (`previous`). The poster moves the cursor only when it has no position, holds this
//! commit already, or holds `previous`; anything else is refused before the first ingest request,
//! because replaying an older build would append its claims as the newest claim set. After a force
//! push, `--replace-position <stored position>` moves it on purpose.

mod batches;
pub mod cli;
mod client;
mod endpoint;
mod error;
mod manifest;
mod open;
mod token;

use std::path::PathBuf;
use std::time::Duration;

use kb_contract::{
    CheckpointResponse, Cursor, CursorPosition, ErrorCode, IngestCheckpoint, IngestResponse,
    IngestStatus,
};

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
    /// The position the operator expects the cursor to hold and agrees to replace. See
    /// [`post_all`].
    pub replace_position: Option<String>,
}

/// What a run posted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub batches: usize,
    pub items: usize,
    pub created: usize,
    pub unchanged: usize,
    /// The binding's cursor `seq` after the run (the one read, when nothing was posted). `None`
    /// when no cursor was read because the directory holds no batches.
    pub cursor_seq: Option<u64>,
    /// The cursor already held this build's commit: the batches were posted again fence-only
    /// (to refresh permission checks and claims) and the cursor was not advanced.
    pub already_at_commit: bool,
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

/// Posts every batch of the directory in order, under the binding's sync cursor, and stops at the
/// first one that fails.
///
/// The cursor is read first. Every batch then carries `checkpoint.after` (the `seq` that was
/// read), and the last one also `advance_to` (the commit of the build), so the service commits the
/// cursor together with the last items, and refuses a batch, writing nothing of it, when another
/// writer moved the cursor in between. When the cursor already holds this commit, every batch is
/// still posted, fence-only: the service records a permission check for each item, which keeps
/// the evidence from going stale, and the cursor is not advanced.
///
/// # Errors
/// The directory is not a valid batch directory (nothing is sent then), a request fails, the
/// service refuses a batch, or it answers without the checkpoint that was asked for (it does not
/// know the cursor). The message says which batch, and how many before it were accepted.
pub fn post_all(options: &Options) -> Result<Report, Error> {
    let batches = batches::read(&options.dir)?;
    let manifest = manifest::read(&options.dir)?;
    let Some(revision) = batches::revision(&batches) else {
        return Ok(Report::default());
    };
    if manifest.commit.as_str() != revision {
        return Err(Error::new(
            manifest::FILE_NAME,
            format!(
                "says commit {}, but the items are at {revision}; build the directory again with kb-graph",
                manifest.commit
            ),
        ));
    }
    let position = CursorPosition::parse(revision)
        .map_err(|_| Error::new("position", "the commit is not a valid cursor position"))?;
    let client = Client::new(&options.endpoint, &options.token, options.timeout)?;
    let cursor = read_cursor(&client)?;
    check_order(&cursor, &manifest, options.replace_position.as_deref())?;
    let already_at_commit = cursor.position.as_ref() == Some(&position);
    let total = batches.len();
    let mut report = Report {
        cursor_seq: Some(cursor.seq),
        already_at_commit,
        ..Report::default()
    };
    for (index, batch) in batches.iter().enumerate() {
        // Only the last batch advances the cursor, so the cursor moves with the last items, once.
        let advances = index + 1 == total && !already_at_commit;
        let step = Step::new(&cursor, advances.then_some(&position));
        let answer = post_batch(&client, batch, &step, report.batches, total)?;
        report.cursor_seq = answer.checkpoint.as_ref().map(|c| c.seq);
        report.add(&answer);
    }
    Ok(report)
}

/// Refuses, before anything is sent, a build that would move the cursor to a commit that does not
/// follow its position. Allowed: the cursor has no position, it is at this build's commit (a
/// repost that does not move it) or at the commit the build verified it follows. An operator who
/// knows better (a force push, a deliberate rollback) passes the stored position back as
/// `replace`, which must equal it, so a command written for an older cursor cannot overwrite a
/// newer one.
fn check_order(
    cursor: &CheckpointResponse,
    manifest: &manifest::Manifest,
    replace: Option<&str>,
) -> Result<(), Error> {
    let fail = |why: String| Error::new("the sync cursor", why);
    let stored = cursor.position.as_ref().map(CursorPosition::as_str);
    // Already at this build's commit: a fence-only repost, whatever was asked for. A run that
    // replaced the position, committed its last batch and lost the answer finds the cursor here,
    // and the same command again must not be refused as stale.
    if stored == Some(manifest.commit.as_str()) {
        return Ok(());
    }
    // The stored position is opaque and written by any connector of the binding, and the asked
    // value is an argument: neither goes to a terminal raw.
    let shown = |text: &str| printable(text);
    if let Some(asked) = replace {
        // Compared as they are: the escaped forms could be equal for different texts.
        return match stored {
            Some(stored) if stored == asked => Ok(()),
            Some(stored) => Err(fail(format!(
                "--replace-position {asked} is not the stored position {stored}, so the cursor was not moved and nothing was posted. It may have moved since you read it; check it, and pass --replace-position {stored} only if you still mean to replace it",
                asked = shown(asked),
                stored = shown(stored),
            ))),
            None => Err(fail(format!(
                "--replace-position {asked} was given but the cursor holds no position, so there is nothing to replace; run again without it. Nothing was posted",
                asked = shown(asked),
            ))),
        };
    }
    let Some(stored) = stored else {
        return Ok(());
    };
    let follows = manifest
        .previous
        .as_ref()
        .is_some_and(|previous| previous.as_str() == stored);
    if follows {
        return Ok(());
    }
    let stored = shown(stored);
    let commit = &manifest.commit;
    let why = match &manifest.previous {
        None => "its manifest has no previous (the build could not verify ancestry; see the `update` part of the kb-graph summary)".to_owned(),
        Some(previous) => format!("its manifest says it follows {previous}, not {stored}"),
    };
    Err(fail(format!(
        "the cursor is at stored position {stored}, but this build (commit {commit}) is not known to follow it: {why}. Posting it could move the cursor back to an older commit, so nothing was posted. If {commit} descends from {stored}, build it again from a descendant of {stored} with `--previous {stored}` (in a full clone, not a shallow one). After a force push, pass `--replace-position {stored}` to move the cursor deliberately"
    )))
}

/// Longest text of a position in a message, in characters.
const SHOWN_CHARS: usize = 128;

/// `text` made safe to print: control characters and invisible format characters (line breaks,
/// escape, zero-width and direction controls) become `\u{..}`, and a long text is cut.
fn printable(text: &str) -> String {
    let mut out = String::new();
    for (index, c) in text.chars().enumerate() {
        if index == SHOWN_CHARS {
            out.push_str("... (truncated)");
            break;
        }
        let hidden = c.is_control()
            || matches!(
                c,
                '\u{ad}'
                    | '\u{61c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}'
            );
        if hidden {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Sends one batch with its checkpoint and checks the answer. `accepted` of `total` batches were
/// accepted before it.
fn post_batch(
    client: &Client,
    batch: &batches::Batch,
    step: &Step,
    accepted: usize,
    total: usize,
) -> Result<IngestResponse, Error> {
    // One batch in memory at a time: read again here, checked against the digest of the first
    // read, and these are the bytes that are sent (with the checkpoint added).
    let bytes = load(batch, accepted, total)?;
    let body = batches::with_checkpoint(&batch.name, &bytes, &step.request).map_err(|err| {
        Error::new(
            &batch.name,
            format!(
                "{} ({accepted} of {total} batches were accepted before it)",
                err.reason()
            ),
        )
    })?;
    client
        .post(&body)
        .map_err(|err| {
            Stop::retry(format!(
                "the request failed: {err}. The batch may or may not have been applied, and posting it again is safe"
            ))
        })
        .and_then(|reply| check(reply, batch.items, step))
        .map_err(|stop| {
            Error::new(
                &batch.name,
                format!(
                    "{} ({accepted} of {total} batches were accepted before it; {})",
                    stop.why, stop.next
                ),
            )
        })
}

/// What one request asks for and what its answer has to say.
struct Step {
    request: IngestCheckpoint,
    /// The cursor after the request: one step further with `advance_to`, as it was without.
    expected: Cursor,
}

impl Step {
    fn new(read: &CheckpointResponse, advance_to: Option<&CursorPosition>) -> Self {
        let expected = match advance_to {
            Some(position) => Cursor {
                seq: read.seq.saturating_add(1),
                position: Some(position.clone()),
            },
            None => Cursor {
                seq: read.seq,
                position: read.position.clone(),
            },
        };
        Self {
            request: IngestCheckpoint {
                after: read.seq,
                advance_to: advance_to.cloned(),
            },
            expected,
        }
    }
}

/// Reads the cursor of the token's binding.
fn read_cursor(client: &Client) -> Result<CheckpointResponse, Error> {
    let fail = |why: String| Error::new("the sync cursor", why);
    match client.checkpoint() {
        Ok(Reply::Accepted(cursor)) => Ok(cursor),
        Ok(Reply::Refused {
            status,
            code,
            read_error,
            ..
        }) => Err(fail(match (code, read_error) {
            _ if status == 404 => "the service answered 404: it may be too old for sync cursors (the endpoint came with #135); nothing was posted".to_owned(),
            (Some(code), _) => format!(
                "the service refused to give it: {status} {}; nothing was posted",
                code_name(code)
            ),
            (None, Some(read)) => format!(
                "the answer was {status} (reading the body failed: {read}), not an error from the service; nothing was posted"
            ),
            (None, None) => format!(
                "the answer was {status}, not an error from the service; nothing was posted"
            ),
        })),
        Err(err) => Err(fail(format!(
            "the request failed: {err}. Nothing was posted"
        ))),
    }
}

/// Why a batch stopped the run, and what to do next.
struct Stop {
    why: String,
    next: &'static str,
}

impl Stop {
    /// Posting the same directory again is the right next step.
    fn retry(why: String) -> Self {
        Self {
            why,
            next: "post the same directory again to go on",
        }
    }

    /// The service did not do what was asked: find out why before posting again.
    fn check_service(why: String) -> Self {
        Self {
            why,
            next: "do not post again before the service is checked",
        }
    }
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

/// The answer to a batch of `items` items, or what went wrong. `expected` is the cursor the
/// answer has to report.
fn check(reply: Reply<IngestResponse>, items: usize, step: &Step) -> Result<IngestResponse, Stop> {
    match reply {
        Reply::Accepted(answer) => check_accepted(answer, items, step),
        Reply::Refused {
            status,
            code: Some(ErrorCode::Conflict),
            item: None,
            ..
        } => Err(Stop::retry(format!(
            "the service refused it with {status} conflict: another writer advanced the cursor since it was read (or a previous run of yours that is still in progress), and nothing of this batch was written. Posting the directory again reads the cursor again"
        ))),
        Reply::Refused {
            status,
            code: Some(code),
            item,
            ..
        } => {
            let item = item.map_or_else(String::new, |i| format!(", item {i}"));
            Err(Stop::retry(format!(
                "the service refused it with {status} {}{item}; none of its items were written",
                code_name(code)
            )))
        }
        Reply::Refused {
            status, read_error, ..
        } => {
            let read =
                read_error.map_or_else(String::new, |e| format!(" (reading the body failed: {e})"));
            Err(Stop::retry(format!(
                "the answer was {status}{read}, not an error from the service; the batch may or may not have been applied, and posting it again is safe"
            )))
        }
    }
}

fn check_accepted(
    answer: IngestResponse,
    items: usize,
    step: &Step,
) -> Result<IngestResponse, Stop> {
    let expected = &step.expected;
    // Checked first: an older server ignores the checkpoint and has already written the items
    // without the fence, whatever else it says.
    let Some(cursor) = &answer.checkpoint else {
        return Err(Stop::check_service(
            "the answer has no checkpoint: the service does not know the sync cursor (it is older than this client) and wrote the batch without the fence".to_owned(),
        ));
    };
    if cursor != expected {
        return Err(Stop::check_service(format!(
            "the checkpoint in the answer (seq {}) does not match the one that was asked for (seq {})",
            cursor.seq, expected.seq
        )));
    }
    if answer.items.len() != items {
        let why = format!(
            "the service answered {} results for {items} items",
            answer.items.len()
        );
        // With `advance_to` the cursor has moved with this batch: posting again would find it
        // at this commit and would not verify the batch again.
        return Err(if step.request.advance_to.is_some() {
            Stop::check_service(format!(
                "{why}, and the cursor already advanced with this batch"
            ))
        } else {
            Stop::retry(why)
        });
    }
    Ok(answer)
}

fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}
