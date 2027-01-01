//! Writes the batches as `batch-0001.json`, `batch-0002.json`, ... into an empty directory.

use std::io::Write;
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

/// Returns the written paths in order.
pub fn write(dir: &Path, batches: &[IngestRequest]) -> Result<Vec<PathBuf>, Error> {
    std::fs::create_dir_all(dir).map_err(|err| Error::new(dir.display(), err))?;
    batches
        .iter()
        .enumerate()
        .map(|(index, batch)| {
            let path = dir.join(format!("batch-{:04}.json", index.saturating_add(1)));
            let bytes = serde_json::to_vec(batch).map_err(|err| Error::new(path.display(), err))?;
            // create_new: never replace a file.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|err| Error::new(path.display(), err))?;
            file.write_all(&bytes)
                .map_err(|err| Error::new(path.display(), err))?;
            Ok(path)
        })
        .collect()
}
