//! Reads the batch directory `kb-graph` wrote: `batch-0001.json`, `batch-0002.json`, ... (and
//! `manifest.json`, which the `manifest` module reads).
//!
//! Every file is read and checked against the contract before the first byte is sent, so a bad
//! directory fails without posting half of it. Only the SHA-256 digest of each file is kept, so
//! a run holds one batch in memory at a time: [`Batch::load`] reads the file again just before it
//! is posted and refuses it if the bytes are not the ones that were checked. The directory may
//! have been copied from anywhere, so nothing but regular files named like a batch is accepted
//! (no symlinks, no stray files), and each file is read up to the size the service accepts.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use kb_contract::schema_tag::decode;
use kb_contract::{IngestCheckpoint, IngestRequest};

use crate::error::Error;

/// The service refuses a request body over 8 MiB with 413.
pub const MAX_BATCH_BYTES: u64 = 8 * 1024 * 1024;

/// More than the `checkpoint` added to a batch can take: `,"checkpoint":{"after":9007199254740991,
/// "advance_to":"<64 hex>"}` is about 120 bytes.
const CHECKPOINT_ROOM: u64 = 256;

/// A batch file that passed the checks. It holds no content, only what identifies it.
#[derive(Debug)]
pub struct Batch {
    pub name: String,
    pub items: usize,
    /// The commit every item of the batch is at. It is the position of the build.
    pub revision: String,
    path: PathBuf,
    digest: [u8; 32],
}

/// Why [`Batch::load`] gave no bytes.
#[derive(Debug)]
pub enum Reload {
    /// The file is not the one that was checked: other bytes, or over the size limit. Earlier
    /// batches were sent from the old directory, so posting this one again would mix two builds.
    Changed(Error),
    /// The file could not be opened or read (it may be gone, or unreadable for now).
    Unreadable(Error),
}

impl Batch {
    /// The bytes of the file, read once, if they are the bytes that were checked. What is posted
    /// must be these bytes, not a second read of the file.
    ///
    /// # Errors
    /// [`Reload::Unreadable`] when the file cannot be read, [`Reload::Changed`] when it is over
    /// the size limit or its bytes differ from the ones checked.
    pub fn load(&self) -> Result<Vec<u8>, Reload> {
        let bytes = read_capped(&self.path, &self.name).map_err(|err| match err {
            Capped::Unreadable(err) => Reload::Unreadable(err),
            Capped::TooLarge(err) => Reload::Changed(err),
        })?;
        if Sha256::digest(&bytes).as_slice() == self.digest {
            Ok(bytes)
        } else {
            Err(Reload::Changed(Error::new(
                &self.name,
                "changed after it was checked; nothing of it was sent",
            )))
        }
    }
}

/// The number in `batch-<digits>.json`.
fn number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("batch-")?.strip_suffix(".json")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The batches in the order of their numbers. A directory with a manifest and no batches gives
/// none: `kb-graph` found nothing to send.
///
/// # Errors
/// The directory cannot be read, is a symlink, holds anything but batch files and the manifest, or a file is over
/// the size limit, is not a valid `ingest-request/v1`, or holds what the service rejects.
pub fn read(dir: &Path) -> Result<Vec<Batch>, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(dir.display(), why);
    let meta = std::fs::symlink_metadata(dir).map_err(|err| fail(&err))?;
    if !meta.is_dir() {
        return Err(fail(&"is not a directory (a symlink is refused)"));
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|err| fail(&err))? {
        let entry = entry.map_err(|err| fail(&err))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Read by `manifest::read`, which checks it.
        if name == crate::manifest::FILE_NAME {
            continue;
        }
        let numbered = number(&name).ok_or_else(|| {
            fail(&format!(
                "holds {name:?}, which is not a batch-<number>.json file; post the output directory of kb-graph as it is"
            ))
        })?;
        names.push((numbered, name));
    }
    names.sort();
    let batches = names
        .into_iter()
        .map(|(_, name)| read_one(&dir.join(&name), name))
        .collect::<Result<Vec<_>, Error>>()?;
    one_commit(&batches)?;
    Ok(batches)
}

/// The commit of the whole directory: the position a run stores in the cursor. `None` for an
/// empty directory. [`read`] has checked that there is only one.
#[must_use]
pub fn revision(batches: &[Batch]) -> Option<&str> {
    batches.first().map(|batch| batch.revision.as_str())
}

/// A directory is one build of one commit. Two commits in it would leave a position that names
/// only one of them.
fn one_commit(batches: &[Batch]) -> Result<(), Error> {
    let Some(first) = batches.first() else {
        return Ok(());
    };
    match batches.iter().find(|b| b.revision != first.revision) {
        None => Ok(()),
        Some(other) => Err(Error::new(
            &other.name,
            format!(
                "is at another revision than {}; a directory must hold one commit, so build it again with kb-graph",
                first.name
            ),
        )),
    }
}

/// The commit all items of a request are at. The position of a build comes from the items, which
/// the contract already requires to be a full commit SHA for code objects, so no second source
/// (a flag or a manifest) has to agree with them.
fn request_revision(request: &IngestRequest) -> Result<String, &'static str> {
    let mut revisions = request.items.iter().map(|item| {
        item.object
            .is_code()
            .then(|| item.object.revision.as_str())
            .ok_or("holds an item that is not a commit's code object, so it has no commit to be the position of the build")
    });
    let first = revisions.next().ok_or("holds no items")??;
    for revision in revisions {
        if revision? != first {
            return Err("holds items at more than one revision");
        }
    }
    Ok(first.to_owned())
}

/// `bytes` (a checked batch file) with `checkpoint` added to its JSON. Everything else is sent as
/// it is.
///
/// # Errors
/// The result is over the size the service accepts: `kb-graph` keeps a little room for this, so
/// it means the directory was not built by it.
pub fn with_checkpoint(
    name: &str,
    bytes: &[u8],
    checkpoint: &IngestCheckpoint,
) -> Result<Vec<u8>, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(name, why);
    let mut value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| fail(&"is not JSON any more"))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| fail(&"is not a JSON object any more"))?;
    object.insert(
        "checkpoint".to_owned(),
        serde_json::to_value(checkpoint).map_err(|err| fail(&err))?,
    );
    let body = serde_json::to_vec(&value).map_err(|err| fail(&err))?;
    if u64::try_from(body.len()).map_or(true, |len| len > MAX_BATCH_BYTES) {
        return Err(fail(
            &"is over 8 MiB with its checkpoint added, which the service refuses; build it again with kb-graph",
        ));
    }
    Ok(body)
}

fn read_one(path: &Path, name: String) -> Result<Batch, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(&name, why);
    let bytes = read_capped(path, &name)?;
    // The error of serde or the contract can repeat content, so it is not shown.
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|err| fail(&format!("is not JSON ({})", json_kind(&err))))?;
    if u64::try_from(bytes.len()).map_or(true, |len| len + CHECKPOINT_ROOM > MAX_BATCH_BYTES) {
        return Err(fail(
            &"is too large to carry its checkpoint under the 8 MiB the service accepts; build it again with kb-graph",
        ));
    }
    let request =
        decode::<IngestRequest>(&value).map_err(|_| fail(&"is not a valid ingest-request/v1"))?;
    if request.checkpoint.is_some() {
        return Err(fail(
            &"carries a checkpoint of its own; kb-graph writes none, and kb-graph-post adds the fence and the position itself",
        ));
    }
    if let Some(why) = service_rejects(&value, &request) {
        return Err(fail(&format!("would be rejected by the service ({why})")));
    }
    let revision = request_revision(&request).map_err(|why| fail(&why))?;
    Ok(Batch {
        name,
        items: request.items.len(),
        revision,
        path: path.to_owned(),
        digest: Sha256::digest(&bytes).into(),
    })
}

/// The whole file, read at most up to the size the service accepts.
enum Capped {
    Unreadable(Error),
    TooLarge(Error),
}

impl From<Capped> for Error {
    fn from(capped: Capped) -> Self {
        match capped {
            Capped::Unreadable(err) | Capped::TooLarge(err) => err,
        }
    }
}

fn read_capped(path: &Path, name: &str) -> Result<Vec<u8>, Capped> {
    let fail = |why: &dyn std::fmt::Display| Error::new(name, why);
    // Not followed if it is a symlink, and the type is checked on the handle.
    let file = crate::open::regular_file(path, false).map_err(|err| {
        Capped::Unreadable(fail(&format!("cannot be read as a regular file ({err})")))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_BATCH_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| Capped::Unreadable(fail(&err)))?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_BATCH_BYTES) {
        return Err(Capped::TooLarge(fail(
            &"is over 8 MiB, which the service refuses",
        )));
    }
    Ok(bytes)
}

/// What the service refuses although the contract allows it: PostgreSQL text cannot hold a NUL
/// character, and a line number must fit an `integer` column. Checking here means a bad later
/// batch is found before earlier ones are committed.
fn service_rejects(value: &serde_json::Value, request: &IngestRequest) -> Option<&'static str> {
    if has_nul(value) {
        return Some("a string holds a NUL character");
    }
    let too_big = request
        .items
        .iter()
        .flat_map(|item| item.relations.iter().flatten())
        .filter_map(|claim| claim.location.as_ref())
        .any(|l| l.line_start.get() > MAX_LINE || l.line_end.get() > MAX_LINE);
    too_big.then_some("a line number is above 2147483647")
}

/// `i32::MAX`, the largest value of the service's line columns.
const MAX_LINE: u32 = 2_147_483_647;

fn has_nul(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(has_nul),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        _ => false,
    }
}

/// A short description of a JSON error without the text around it.
fn json_kind(err: &serde_json::Error) -> &'static str {
    match err.classify() {
        serde_json::error::Category::Io => "read error",
        serde_json::error::Category::Syntax => "syntax error",
        serde_json::error::Category::Data => "wrong data",
        serde_json::error::Category::Eof => "ends early",
    }
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn only_batch_names_have_a_number() {
        assert_eq!(number("batch-0001.json"), Some(1));
        assert_eq!(number("batch-10000.json"), Some(10000));
        for bad in [
            "batch-.json",
            "batch-1.txt",
            "batch-1a.json",
            "xbatch-1.json",
            ".kb-graph-x",
            "batch--1.json",
        ] {
            assert_eq!(number(bad), None, "{bad}");
        }
    }
}
