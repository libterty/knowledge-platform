//! Turns built claims into `ingest-request/v1` batches.
//!
//! One item per Rust file and per contract file (JSON Schema, see `kb-graph`) of the commit:
//! object `file`, `native_id` the path, `revision` the commit, `content_digest` the SHA-256 of
//! the bytes, and the file's relation claims. A JSON file that is not a contract gets no item. A file that
//! gave no claims (parse error, overflow) is still sent, without `relations`, so its content is
//! searchable; the summary names it as a gap.

use kb_contract::schema_tag::{Record, Tag};
use kb_contract::{
    CodeRevision, ContentDigest, IngestItem, IngestRequest, Locator, MAX_INGEST_ITEMS, NonEmpty,
    Object, Retention, Sensitivity, Source, Timestamp,
};
use kb_graph::{Build, SourceFile};
use sha2::{Digest, Sha256};

use crate::error::Error;

/// The service refuses a request body over 8 MiB with 413.
pub const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// Room the default batch size leaves below [`MAX_BATCH_BYTES`] for the `checkpoint` that
/// `kb-graph-post` adds to each batch (about 110 bytes).
const CHECKPOINT_ROOM: usize = 1024;

/// Everything an item needs that does not come from the repository.
#[derive(Debug, Clone)]
pub struct Meta {
    pub binding: NonEmpty,
    pub source: Source,
    /// `<locator_base>/<commit>/<path>` is an item's locator, for example
    /// `https://git.example.invalid/org/repo/blob`.
    pub locator_base: String,
    pub sensitivity: Sensitivity,
    pub acl_version: NonEmpty,
    pub retention_policy: NonEmpty,
    pub retrieved_at: Timestamp,
    pub acl_checked_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLimits {
    pub max_items: usize,
    pub max_bytes: usize,
}

impl Default for BatchLimits {
    fn default() -> Self {
        Self {
            max_items: MAX_INGEST_ITEMS,
            max_bytes: MAX_BATCH_BYTES - CHECKPOINT_ROOM,
        }
    }
}

impl BatchLimits {
    /// # Errors
    /// A limit is 0 or over what the contract and the service allow (100 items, 8 MiB).
    pub fn check(self) -> Result<(), Error> {
        let ok = (1..=MAX_INGEST_ITEMS).contains(&self.max_items)
            && (1..=MAX_BATCH_BYTES).contains(&self.max_bytes);
        if ok {
            return Ok(());
        }
        Err(Error::new(
            "batch limit",
            format!("items must be 1 to {MAX_INGEST_ITEMS} and bytes 1 to {MAX_BATCH_BYTES}"),
        ))
    }
}

/// The base must be a plain http(s) URL: a query or a fragment would swallow the path appended
/// to it.
///
/// # Errors
/// The base is not a valid locator, or has a query or a fragment.
pub fn check_locator_base(base: &str) -> Result<(), Error> {
    let err = |why: &str| Error::new("locator base", why);
    if base.contains(['?', '#']) {
        return Err(err("must not have a query or a fragment"));
    }
    Locator::parse(base)
        .map(|_| ())
        .map_err(|e| err(&e.to_string()))
}

/// # Errors
/// A field is not valid for the contract (for example a locator over 2048 characters), or a file
/// is not UTF-8.
///
/// A file with no entry in `build.claims` (parse error, overflow) gets no item at all. The
/// service reads an omitted `relations` as an empty claim set and would retract what an earlier
/// build recorded, so a gap must keep the earlier claims. A file that parsed and has no claims
/// is sent with an empty set: that is what the file says now.
pub fn items(
    files: &[SourceFile],
    build: &Build,
    revision: &CodeRevision,
    valid_from: Timestamp,
    meta: &Meta,
) -> Result<Vec<IngestItem>, Error> {
    files
        .iter()
        .filter(|file| build.claims.contains_key(&file.path))
        .map(|file| {
            item(file, build, revision, valid_from, meta).map_err(|why| Error::new(&file.path, why))
        })
        .collect()
}

fn item(
    file: &SourceFile,
    build: &Build,
    revision: &CodeRevision,
    valid_from: Timestamp,
    meta: &Meta,
) -> Result<IngestItem, String> {
    let text = |err: kb_contract::error::ContractError| err.to_string();
    let content = String::from_utf8(file.bytes.clone()).map_err(|_| "not UTF-8".to_owned())?;
    let locator = format!(
        "{}/{revision}/{}",
        meta.locator_base.trim_end_matches('/'),
        percent_encode(&file.path)
    );
    Ok(IngestItem {
        binding: meta.binding.clone(),
        source: meta.source.clone(),
        object: Object {
            object_type: NonEmpty::parse("file").map_err(text)?,
            native_id: NonEmpty::parse(&file.path).map_err(text)?,
            revision: NonEmpty::parse(revision.as_str()).map_err(text)?,
            fragment: None,
        },
        locator: Locator::parse(&locator).map_err(text)?,
        content_digest: digest(&file.bytes).map_err(text)?,
        retrieved_at: meta.retrieved_at,
        event_time: None,
        valid_from,
        valid_to: None,
        sensitivity: meta.sensitivity,
        acl_version: meta.acl_version.clone(),
        acl_checked_at: meta.acl_checked_at,
        retention: Retention {
            policy: meta.retention_policy.clone(),
            expires_at: None,
        },
        derivation: None,
        content,
        relations: Some(build.claims.get(&file.path).cloned().unwrap_or_default()),
    })
}

fn digest(bytes: &[u8]) -> Result<ContentDigest, kb_contract::error::ContractError> {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ContentDigest::parse(&format!("sha256:{hex}"))
}

/// Everything but unreserved characters and `/`, so a path cannot add a query or a fragment.
fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Splits `items` into requests that each have at most `max_items` items and at most `max_bytes`
/// of JSON, keeping the order. Every request is validated before it is returned.
///
/// # Errors
/// One item alone is over `max_bytes`, or a request breaks a contract rule.
pub fn split(items: Vec<IngestItem>, limits: BatchLimits) -> Result<Vec<IngestRequest>, Error> {
    let envelope = serde_json::to_vec(&request(Vec::new()))
        .map_err(|err| Error::new("batch", err))?
        .len();
    let mut batches: Vec<Vec<IngestItem>> = Vec::new();
    let mut current: Vec<IngestItem> = Vec::new();
    let mut size = envelope;
    for item in items {
        // One more byte for the comma between items.
        let own = serde_json::to_vec(&item)
            .map_err(|err| Error::new(&item.object.native_id, err))?
            .len()
            .saturating_add(1);
        if envelope.saturating_add(own) > limits.max_bytes {
            return Err(Error::new(
                &item.object.native_id,
                "one item alone is over the batch size limit",
            ));
        }
        if !current.is_empty()
            && (current.len() >= limits.max_items || size.saturating_add(own) > limits.max_bytes)
        {
            batches.push(std::mem::take(&mut current));
            size = envelope;
        }
        size = size.saturating_add(own);
        current.push(item);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
        .into_iter()
        .map(|items| {
            let req = request(items);
            req.validate().map_err(|err| Error::new("batch", err))?;
            Ok(req)
        })
        .collect()
}

fn request(items: Vec<IngestItem>) -> IngestRequest {
    IngestRequest {
        schema: Tag::default(),
        items,
        deletes: None,
        checkpoint: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `kb-graph-post` adds `"checkpoint":{"after":..,"advance_to":"<sha>"}` (about 110 bytes) to
    /// every batch it sends. A batch at the service's 8 MiB limit would be refused with 413 then.
    #[test]
    fn the_default_size_leaves_room_for_the_checkpoint_kb_graph_post_adds() {
        assert!(BatchLimits::default().max_bytes + CHECKPOINT_ROOM <= MAX_BATCH_BYTES);
    }
}
