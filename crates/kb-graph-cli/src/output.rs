//! Writes the batches as `batch-0001.json`, `batch-0002.json`, ... and `manifest.json` into a new
//! directory.
//!
//! The files go to a private temporary directory next to the output and it is renamed onto the
//! output only when every file is written, so a failed run leaves nothing behind and a reader
//! never sees a half-written output. The directory is 0700 and the files 0600: they hold source.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use kb_contract::IngestRequest;

use crate::error::Error;

/// The directory must not exist or must be empty, so a run never mixes with an older one.
pub fn check_empty(dir: &Path) -> Result<(), Error> {
    match std::fs::read_dir(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::new(dir.display(), err)),
        Ok(mut entries) => match entries.next() {
            None => Ok(()),
            Some(_) => Err(Error::new(
                dir.display(),
                "the output directory is not empty",
            )),
        },
    }
}

/// Returns the final paths of the batches in order. `manifest` goes into the same directory,
/// renamed into place with the batches, so a reader sees both or neither.
pub fn write(
    dir: &Path,
    batches: &[IngestRequest],
    manifest: &serde_json::Value,
) -> Result<Vec<PathBuf>, Error> {
    let fail = |err: std::io::Error| Error::new(dir.display(), err);
    let parent = match dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent).map_err(fail)?;
    // tempfile creates the directory with mode 0700 and removes it on an early return.
    let temp = tempfile::Builder::new()
        .prefix(".kb-graph-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(fail)?;
    let names = batches
        .iter()
        .enumerate()
        .map(|(index, batch)| {
            let name = format!("batch-{:04}.json", index.saturating_add(1));
            write_file(&temp.path().join(&name), batch)?;
            Ok(name)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let manifest_bytes =
        serde_json::to_vec(manifest).map_err(|err| Error::new(dir.display(), err))?;
    write_bytes(
        &temp.path().join(crate::manifest::FILE_NAME),
        &manifest_bytes,
    )?;
    let staged = temp.keep();
    if let Err(err) = std::fs::rename(&staged, dir) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(fail(err));
    }
    Ok(names.iter().map(|name| dir.join(name)).collect())
}

fn write_file(path: &Path, batch: &IngestRequest) -> Result<(), Error> {
    let bytes = serde_json::to_vec(batch).map_err(|err| Error::new(path.display(), err))?;
    write_bytes(path, &bytes)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let fail = |err: std::io::Error| Error::new(path.display(), err);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(fail)?;
    file.write_all(bytes).map_err(fail)
}
