//! The parse cache on disk (`--cache-dir`): one file per [`CacheKey`], named by the key's hash.
//!
//! What is in it is derived from untrusted source, so it is data: an entry is checked when it is
//! loaded ([`kb_graph::ParseCache::load`]) and a bad one is ignored and parsed again. It cannot
//! skip any check of the claims: claims are rebuilt by linking on every run and pass the contract
//! when the batches are made. Nothing here is followed: a symlink, as the directory or as an
//! entry, is never read or written through.
//!
//! The directory is private (0700, and an existing one must already be, so a directory made with
//! the default umask is refused instead of quietly used); files are 0600 and written to a
//! temporary file and renamed, so a reader sees a whole entry or none, and two runs sharing a
//! directory do not corrupt each other. The size cap is enforced after a run by deleting the
//! least recently used entries (a hit refreshes the modification time).
//!
//! Not checked: that the directory belongs to the current user. Whoever can write in a private
//! directory of the same user is the user; a checksum finds damage, not a forged entry, so point
//! this at a directory only the account running `kb-graph` can write.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use kb_graph::{CacheKey, Config, ParseCache, SourceFile};

use crate::error::Error;

/// An entry over this is not read or written. An entry is the facts of one file of at most
/// [`kb_contract::MAX_CONTENT_BYTES`] bytes.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// A temporary file older than this belongs to a run that died.
const STALE_TEMP: Duration = Duration::from_secs(3600);
const TEMP_PREFIX: &str = ".tmp-";
const SUFFIX: &str = ".json";

/// What the cache did in one run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    /// Entries read and accepted.
    pub hits: usize,
    /// Keys with no entry.
    pub misses: usize,
    /// Entries that were there and refused: unreadable, too large, a symlink, or failing the checks.
    pub ignored: usize,
    /// Entries written.
    pub stored: usize,
    /// Entries that could not be written. The build does not fail for it.
    pub store_failed: usize,
    /// Entries deleted to stay under the size cap.
    pub evicted: usize,
}

/// What was found for a key.
pub enum Found {
    Entry(Vec<u8>),
    Missing,
    /// Something is there that must not be read.
    Refused,
}

#[derive(Debug)]
pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
}

impl DiskCache {
    /// Opens the directory, creating it (0700) if it is missing.
    ///
    /// # Errors
    /// The path is a symlink, not a directory, readable or writable by others, or cannot be made.
    pub fn open(dir: &Path, max_bytes: u64) -> Result<Self, Error> {
        let fail = |why: &str| Error::new(dir.display(), why);
        match std::fs::symlink_metadata(dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                    .map_err(|err| Error::new(dir.display(), err))?;
            }
            Err(err) => return Err(Error::new(dir.display(), err)),
            Ok(_) => {}
        }
        // Checked after creating, so a path swapped in between is caught too.
        let meta = std::fs::symlink_metadata(dir).map_err(|err| Error::new(dir.display(), err))?;
        if meta.file_type().is_symlink() {
            return Err(fail("the cache directory is a symlink; refusing to use it"));
        }
        if !meta.is_dir() {
            return Err(fail("the cache path is not a directory"));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(fail(
                "the cache directory is accessible to others; run chmod 700 on it",
            ));
        }
        Ok(Self {
            dir: dir.to_owned(),
            max_bytes,
        })
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!("{}{SUFFIX}", key.file_stem()))
    }

    /// Reads the entry of `key`: only a regular file within the size limit.
    pub fn read(&self, key: &CacheKey) -> Found {
        let path = self.path(key);
        match std::fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Found::Missing,
            Ok(meta) if meta.is_file() && meta.len() <= MAX_ENTRY_BYTES => {}
            _ => return Found::Refused,
        }
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&path).and_then(|file| {
            file.take(MAX_ENTRY_BYTES.saturating_add(1))
                .read_to_end(&mut bytes)
        });
        match read {
            Ok(_) if u64::try_from(bytes.len()).is_ok_and(|n| n <= MAX_ENTRY_BYTES) => {
                Found::Entry(bytes)
            }
            _ => Found::Refused,
        }
    }

    /// Marks the entry as used now, so eviction keeps it. Best effort.
    pub fn touch(&self, key: &CacheKey) {
        let opened = std::fs::OpenOptions::new().write(true).open(self.path(key));
        if let Ok(file) = opened {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    /// Writes the entry atomically, replacing an entry or a symlink of that name (the link is
    /// replaced, not followed).
    ///
    /// # Errors
    /// The entry is over the size limit or the file cannot be written.
    pub fn write(&self, key: &CacheKey, bytes: &[u8]) -> std::io::Result<()> {
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_ENTRY_BYTES) {
            return Err(std::io::Error::other("entry over the size limit"));
        }
        // tempfile makes the file 0600 and removes it if it is dropped before the rename.
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(&self.dir)?;
        temp.write_all(bytes)?;
        temp.persist(self.path(key)).map_err(|err| err.error)?;
        Ok(())
    }

    /// Deletes least recently used entries until the total is within the cap; also removes
    /// symlinks and the leftovers of dead runs. Only names this cache makes are touched. Returns
    /// how many entries were deleted for size.
    pub fn evict(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut kept: Vec<(SystemTime, PathBuf, u64)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let modified = meta.modified().unwrap_or(now);
            if is_entry_name(&name) {
                if meta.is_file() {
                    kept.push((modified, path, meta.len()));
                } else if meta.file_type().is_symlink() {
                    let _ = std::fs::remove_file(&path);
                }
            } else if name.starts_with(TEMP_PREFIX)
                && meta.is_file()
                && now
                    .duration_since(modified)
                    .is_ok_and(|age| age > STALE_TEMP)
            {
                let _ = std::fs::remove_file(&path);
            }
        }
        let mut total: u64 = kept.iter().map(|(_, _, len)| *len).sum();
        kept.sort();
        let mut evicted = 0;
        for (_, path, len) in kept {
            if total <= self.max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                evicted += 1;
            }
        }
        evicted
    }
}

/// One run's use of the cache: loads entries into the in-memory cache before the build and
/// writes the new ones after it.
#[derive(Debug)]
pub struct Session {
    disk: DiskCache,
    keys: Vec<CacheKey>,
    hit: HashSet<CacheKey>,
    stats: Stats,
}

impl Session {
    #[must_use]
    pub fn new(disk: DiskCache) -> Self {
        Self {
            disk,
            keys: Vec::new(),
            hit: HashSet::new(),
            stats: Stats::default(),
        }
    }

    /// Computes the key of every file, and with `read` loads what the disk has for it into
    /// `cache`. Without `read` (a full build) the disk is not looked at, so every file is parsed.
    pub fn preload(
        &mut self,
        files: &[SourceFile],
        config: &Config,
        cache: &mut ParseCache,
        read: bool,
    ) {
        let mut seen = HashSet::new();
        for file in files {
            let key = CacheKey::new(
                &file.bytes,
                &config.grammar_version,
                config.config_version,
                config.limits.max_depth,
            );
            if !seen.insert(key.clone()) {
                continue;
            }
            if read {
                self.load(&key, cache);
            }
            self.keys.push(key);
        }
    }

    fn load(&mut self, key: &CacheKey, cache: &mut ParseCache) {
        match self.disk.read(key) {
            Found::Missing => self.stats.misses += 1,
            Found::Refused => self.stats.ignored += 1,
            Found::Entry(bytes) => {
                if cache.load(key.clone(), &bytes) {
                    self.stats.hits += 1;
                    self.hit.insert(key.clone());
                    self.disk.touch(key);
                } else {
                    self.stats.ignored += 1;
                }
            }
        }
    }

    /// Writes every parse that did not come from the disk, then enforces the size cap.
    pub fn finish(mut self, cache: &ParseCache) -> Stats {
        for key in &self.keys {
            if self.hit.contains(key) {
                continue;
            }
            let Some(bytes) = cache.encode(key) else {
                continue;
            };
            match self.disk.write(key, &bytes) {
                Ok(()) => self.stats.stored += 1,
                Err(_) => self.stats.store_failed += 1,
            }
        }
        self.stats.evicted = self.disk.evict();
        self.stats
    }
}

/// `<64 lowercase hex>.json`.
fn is_entry_name(name: &str) -> bool {
    name.strip_suffix(SUFFIX).is_some_and(|stem| {
        stem.len() == 64 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_made_by_the_cache_are_entries() {
        let stem = "a".repeat(64);
        assert!(is_entry_name(&format!("{stem}.json")));
        for no in [
            format!("{stem}.txt"),
            format!("{}.json", "a".repeat(63)),
            format!("{}.json", "A".repeat(64)),
            "notes.json".to_owned(),
            format!(".tmp-{stem}"),
        ] {
            assert!(!is_entry_name(&no), "{no}");
        }
    }

    #[test]
    fn entries_are_written_read_and_replaced() {
        let dir = tempfile::tempdir().expect("dir");
        let cache = DiskCache::open(&dir.path().join("c"), 1 << 20).expect("open");
        let key = CacheKey::new(b"x", "g", 1, 8);
        assert!(matches!(cache.read(&key), Found::Missing));
        cache.write(&key, b"one").expect("write");
        assert!(matches!(cache.read(&key), Found::Entry(bytes) if bytes == b"one"));
        cache.write(&key, b"two").expect("write");
        assert!(matches!(cache.read(&key), Found::Entry(bytes) if bytes == b"two"));
    }
}
