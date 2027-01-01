//! Reads the batch directory `kb-graph` wrote: `batch-0001.json`, `batch-0002.json`, ...
//!
//! Everything is read and checked against the contract before the first byte is sent, so a bad
//! directory fails without posting half of it. The directory may have been copied from anywhere,
//! so nothing but regular files named like a batch is accepted (no symlinks, no stray files), and
//! each file is read up to the size the service accepts.

use std::io::Read;
use std::path::Path;

use kb_contract::IngestRequest;
use kb_contract::schema_tag::decode;

use crate::error::Error;

/// The service refuses a request body over 8 MiB with 413.
pub const MAX_BATCH_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct Batch {
    pub name: String,
    pub bytes: Vec<u8>,
    pub items: usize,
}

/// The number in `batch-<digits>.json`.
fn number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("batch-")?.strip_suffix(".json")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The batches in the order of their numbers.
///
/// # Errors
/// The directory cannot be read, is empty, holds anything but batch files, or a file is over the
/// size limit or is not a valid `ingest-request/v1`.
pub fn read(dir: &Path) -> Result<Vec<Batch>, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(dir.display(), why);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|err| fail(&err))? {
        let entry = entry.map_err(|err| fail(&err))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let numbered = number(&name).ok_or_else(|| {
            fail(&format!(
                "holds {name:?}, which is not a batch-<number>.json file; post the output directory of kb-graph as it is"
            ))
        })?;
        names.push((numbered, name));
    }
    if names.is_empty() {
        return Err(fail(&"holds no batch files"));
    }
    names.sort();
    names
        .into_iter()
        .map(|(_, name)| read_one(&dir.join(&name), name))
        .collect()
}

fn read_one(path: &Path, name: String) -> Result<Batch, Error> {
    let fail = |why: &dyn std::fmt::Display| Error::new(&name, why);
    let meta = std::fs::symlink_metadata(path).map_err(|err| fail(&err))?;
    if !meta.is_file() {
        return Err(fail(&"is not a regular file"));
    }
    let file = std::fs::File::open(path).map_err(|err| fail(&err))?;
    let mut bytes = Vec::new();
    file.take(MAX_BATCH_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| fail(&err))?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_BATCH_BYTES) {
        return Err(fail(&"is over 8 MiB, which the service refuses"));
    }
    // The error of serde or the contract can repeat content, so it is not shown.
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|err| fail(&format!("is not JSON ({})", json_kind(&err))))?;
    let request =
        decode::<IngestRequest>(&value).map_err(|_| fail(&"is not a valid ingest-request/v1"))?;
    Ok(Batch {
        name,
        items: request.items.len(),
        bytes,
    })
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
