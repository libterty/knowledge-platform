//! Reads `manifest.json`, which `kb-graph` writes next to the batches.
//!
//! It names the commit of the directory and, when `kb-graph` verified it, the commit the build
//! followed (`previous`: an ancestor that the build checked with Git). The poster has no
//! repository, so this is the only order it can rely on: it moves a sync cursor only from no
//! position, from the commit itself (a fence-only repost), or from `previous` (#138).
//!
//! The file is small and strict: a regular file (no symlink), at most [`MAX_BYTES`], the schema
//! `kb-graph-manifest/v1`, no other field, full lowercase commit SHAs, and `previous` either a SHA
//! or absent (not `null`).

use std::io::Read;
use std::path::Path;

use kb_contract::CodeRevision;
use serde::Deserialize;

use crate::error::Error;

/// The file name inside the batch directory.
pub const FILE_NAME: &str = "manifest.json";

const SCHEMA: &str = "kb-graph-manifest/v1";

/// A manifest is three short fields; anything larger is not one.
const MAX_BYTES: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub commit: CodeRevision,
    pub previous: Option<CodeRevision>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    schema: String,
    commit: CodeRevision,
    /// Absent or a SHA. `null` is refused: the field is read as a `CodeRevision`, not an `Option`.
    #[serde(default, deserialize_with = "sha")]
    previous: Option<CodeRevision>,
}

fn sha<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<CodeRevision>, D::Error> {
    CodeRevision::deserialize(deserializer).map(Some)
}

/// # Errors
/// The file is missing, is not a regular file, is over the size limit, or breaks the schema.
pub fn read(dir: &Path) -> Result<Manifest, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(FILE_NAME, why);
    let file = crate::open::regular_file(&dir.join(FILE_NAME), false).map_err(|err| {
        fail(&format!(
            "cannot be read as a regular file ({err}); build the directory with kb-graph, which writes it"
        ))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| fail(&err))?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_BYTES) {
        return Err(fail(&format!(
            "is over {MAX_BYTES} bytes, so it is not a manifest"
        )));
    }
    parse(&bytes).map_err(|why| fail(&why))
}

fn parse(bytes: &[u8]) -> Result<Manifest, String> {
    // An object, not the array form serde would accept for a struct. Read straight into the
    // struct, so a key that appears twice is an error instead of the last one winning.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("is not a JSON object".to_owned());
    }
    // The errors of serde can repeat content, so only a kind is shown.
    let raw: Raw = serde_json::from_slice(bytes).map_err(|_| {
        format!("is not a {SCHEMA}: it needs schema and a full lowercase commit SHA, may have a full previous SHA, and nothing else")
    })?;
    if raw.schema != SCHEMA {
        return Err(format!("has schema {:?}, not {SCHEMA}", raw.schema));
    }
    Ok(Manifest {
        commit: raw.commit,
        previous: raw.previous,
    })
}
