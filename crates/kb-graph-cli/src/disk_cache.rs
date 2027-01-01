//! The parse cache on disk (`--cache-dir`): one file per [`CacheKey`], named by the key's hash.
//!
//! **Partitioned by binding.** Entries live in `<cache-dir>/<sha256 of the partition label>/`, where the label names the provider, instance, locator base (the repository) and binding, since a binding name is unique only within one repository. A cache
//! shared by content alone would let one repository's run hit an entry another repository made
//! (and so learn that the other repository has that file), and would keep derived data after a
//! binding is revoked. Each binding is a partition of its own: a hit needs the same binding, and
//! revoking a binding's derived data is deleting its subdirectory.
//!
//! What is in it is derived from untrusted source, so it is data: an entry is checked when it is
//! loaded ([`kb_graph::ParseCache::load`], against the very file it is for) and a bad one is
//! ignored and parsed again. It cannot skip any check of the claims: claims are rebuilt by
//! linking on every run and pass the contract when the batches are made. Nothing here is
//! followed: an entry is opened with `O_NOFOLLOW` (and `O_NONBLOCK`, so a FIFO cannot hang the
//! run) and judged by its open descriptor, and a symlink as the directory is refused.
//!
//! The directory and its partitions must be private (no group or other permission bits: new ones
//! are made 0700 and an existing one that is not is refused rather than quietly used) and owned
//! by the user running `kb-graph`; files are 0600 and written to a temporary file and renamed,
//! so a reader sees a whole entry or none, and two runs sharing a directory do not corrupt each
//! other. A checksum finds damage, not a forged entry, so the directory must be one only this
//! account can write.
//!
//! The size cap is per partition. It holds while writing (a run stops storing when the partition
//! would pass the cap, and never stores one entry over an eighth of it) and is enforced again
//! after the run by deleting the least recently used entries (a hit refreshes the modification
//! time). The facts of a hostile file can be a thousand times its size, which is why the cap
//! cannot wait for the end of the run.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use kb_graph::{CacheKey, Config, ParseCache, SourceFile};
use sha2::{Digest, Sha256};

use crate::error::Error;

/// An entry over this is not read or written. An entry is the facts of one file of at most
/// [`kb_contract::MAX_CONTENT_BYTES`] bytes.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// One entry may take at most this fraction of the cap.
const ENTRY_SHARE: u64 = 8;
/// A temporary file older than this belongs to a run that died.
const STALE_TEMP: Duration = Duration::from_secs(3600);
/// Only files with this prefix are ours to delete besides entries.
const TEMP_PREFIX: &str = ".kb-graph-tmp-";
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
    /// Entries not written: the partition is at its cap, the entry is too large for it, or the
    /// file could not be written. The build does not fail for it.
    pub store_failed: usize,
    /// Entries deleted to stay under the size cap.
    pub evicted: usize,
}

/// What was found for a key.
pub enum Found {
    /// The bytes, and the open file so a use can refresh its modification time.
    Entry(Vec<u8>, File),
    Missing,
    /// Something is there that must not be read.
    Refused,
}

#[derive(Debug)]
pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    /// Bytes of entries in the partition, counting what this run wrote.
    used: u64,
}

/// A private directory owned by the caller, created (0700) if missing.
fn prepare(dir: &Path) -> Result<(), Error> {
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
            "the cache directory has group or other permissions; run chmod 700 on it",
        ));
    }
    // A file this process creates is owned by this process's user: compare with the directory.
    let probe = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(dir)
        .map_err(|_| fail("cannot write in the cache directory"))?;
    let mine = probe
        .as_file()
        .metadata()
        .map_err(|err| Error::new(dir.display(), err))?
        .uid();
    if meta.uid() != mine {
        return Err(fail("the cache directory is not owned by the current user"));
    }
    Ok(())
}

/// `path` made absolute, with every symlink resolved in the part that exists. What does not exist
/// yet is appended as given, so a directory that is about to be created can be compared.
fn resolve(path: &Path) -> Result<PathBuf, Error> {
    let absolute = std::path::absolute(path).map_err(|err| Error::new(path.display(), err))?;
    let mut rest = Vec::new();
    let mut base = absolute.as_path();
    let resolved = loop {
        match base.canonicalize() {
            Ok(done) => break done,
            Err(_) => {
                let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
                    return Err(Error::new(path.display(), "cannot resolve the path"));
                };
                rest.push(name.to_owned());
                base = parent;
            }
        }
    };
    Ok(rest.iter().rev().fold(resolved, |acc, name| acc.join(name)))
}

/// Refuses a cache directory that is, or is inside, one of `places` (the repository, the output
/// directory): entries there would be read as repository content or shipped with the output.
///
/// # Errors
/// The cache directory is inside a place, or a path cannot be resolved.
pub fn check_location(cache: &Path, places: &[(&Path, &str)]) -> Result<(), Error> {
    let cache_path = resolve(cache)?;
    for (place, what) in places {
        if cache_path.starts_with(resolve(place)?) {
            return Err(Error::new(
                cache.display(),
                format!("the cache directory is inside {what}; choose a directory outside it"),
            ));
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl DiskCache {
    /// Opens the partition of `binding` under `root`, creating both (0700) if missing.
    ///
    /// # Errors
    /// `root` or the partition is a symlink, not a directory, has group or other permission bits,
    /// is not owned by the current user, or cannot be made.
    pub fn open(root: &Path, binding: &str, max_bytes: u64) -> Result<Self, Error> {
        prepare(root)?;
        let dir = root.join(hex(&Sha256::digest(binding.as_bytes())));
        prepare(&dir)?;
        let mut cache = Self {
            dir,
            max_bytes,
            used: 0,
        };
        cache.used = cache.scan().iter().map(|entry| entry.len).sum();
        Ok(cache)
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!("{}{SUFFIX}", key.file_stem()))
    }

    /// Reads the entry of `key`: only a regular file within the size limit, opened without
    /// following a symlink and judged by the open descriptor.
    pub fn read(&self, key: &CacheKey) -> Found {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(key));
        let file = match opened {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Found::Missing,
            Err(_) => return Found::Refused,
        };
        match file.metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_ENTRY_BYTES => {}
            _ => return Found::Refused,
        }
        let mut bytes = Vec::new();
        let read = (&file)
            .take(MAX_ENTRY_BYTES.saturating_add(1))
            .read_to_end(&mut bytes);
        match read {
            Ok(_) if u64::try_from(bytes.len()).is_ok_and(|n| n <= MAX_ENTRY_BYTES) => {
                Found::Entry(bytes, file)
            }
            _ => Found::Refused,
        }
    }

    /// Writes the entry atomically, replacing an entry or a symlink of that name (the link is
    /// replaced, not followed).
    ///
    /// # Errors
    /// The entry is over an eighth of the cap, would take the partition past the cap, or the
    /// file cannot be written.
    pub fn write(&mut self, key: &CacheKey, bytes: &[u8]) -> std::io::Result<()> {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let share = (self.max_bytes / ENTRY_SHARE).min(MAX_ENTRY_BYTES);
        if len > share {
            return Err(std::io::Error::other("entry over its share of the cap"));
        }
        if self.used.saturating_add(len) > self.max_bytes {
            return Err(std::io::Error::other("the cache is at its cap"));
        }
        // tempfile makes the file 0600 and removes it if it is dropped before the rename.
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(&self.dir)?;
        temp.write_all(bytes)?;
        temp.persist(self.path(key)).map_err(|err| err.error)?;
        self.used = self.used.saturating_add(len);
        Ok(())
    }

    /// Our entries by modification time, oldest first; symlinks with an entry's name and the
    /// leftovers of dead runs are removed on the way. Only names this cache makes are touched.
    fn scan(&self) -> Vec<Entry> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let now = SystemTime::now();
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let modified = meta.modified().unwrap_or(now);
            if is_entry_name(&name) {
                if meta.is_file() {
                    found.push(Entry {
                        modified,
                        path,
                        len: meta.len(),
                    });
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
        found.sort();
        found
    }

    /// Deletes least recently used entries until the total is within the cap. Returns how many
    /// entries were deleted.
    pub fn evict(&self) -> usize {
        let kept = self.scan();
        let mut total: u64 = kept.iter().map(|entry| entry.len).sum();
        let mut evicted = 0;
        for entry in kept {
            if total <= self.max_bytes {
                break;
            }
            if std::fs::remove_file(&entry.path).is_ok() {
                total = total.saturating_sub(entry.len);
                evicted += 1;
            }
        }
        evicted
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    modified: SystemTime,
    path: PathBuf,
    len: u64,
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
                self.load(&key, &file.bytes, cache);
            }
            self.keys.push(key);
        }
    }

    fn load(&mut self, key: &CacheKey, source: &[u8], cache: &mut ParseCache) {
        match self.disk.read(key) {
            Found::Missing => self.stats.misses += 1,
            Found::Refused => self.stats.ignored += 1,
            Found::Entry(bytes, file) => {
                if cache.load(key.clone(), &bytes, source) {
                    self.stats.hits += 1;
                    self.hit.insert(key.clone());
                    // Best effort: keeps a used entry from being the first to be evicted.
                    let _ = file.set_modified(SystemTime::now());
                } else {
                    self.stats.ignored += 1;
                }
            }
        }
    }

    /// Writes every parse that did not come from the disk, as far as the cap allows, then
    /// enforces the size cap.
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
            format!("{TEMP_PREFIX}{stem}"),
        ] {
            assert!(!is_entry_name(&no), "{no}");
        }
    }

    #[test]
    fn entries_are_written_read_and_replaced() {
        let dir = tempfile::tempdir().expect("dir");
        let mut cache = DiskCache::open(&dir.path().join("c"), "b", 1 << 20).expect("open");
        let key = CacheKey::new(b"x", "g", 1, 8);
        assert!(matches!(cache.read(&key), Found::Missing));
        cache.write(&key, b"one").expect("write");
        assert!(matches!(cache.read(&key), Found::Entry(bytes, _) if bytes == b"one"));
        cache.write(&key, b"two").expect("write");
        assert!(matches!(cache.read(&key), Found::Entry(bytes, _) if bytes == b"two"));
    }

    #[test]
    fn a_write_over_the_share_or_the_cap_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let mut cache = DiskCache::open(&dir.path().join("c"), "b", 80).expect("open");
        let key = |n: u8| CacheKey::new(&[n], "g", 1, 8);
        assert!(
            cache.write(&key(0), &[0; 11]).is_err(),
            "over a eighth of 80"
        );
        for n in 1..=8 {
            cache.write(&key(n), &[0; 10]).expect("fits");
        }
        assert!(cache.write(&key(9), &[0; 1]).is_err(), "the cap is reached");
    }

    #[test]
    fn partitions_of_different_bindings_do_not_share_entries() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().join("c");
        let key = CacheKey::new(b"x", "g", 1, 8);
        let mut a = DiskCache::open(&root, "binding-a", 1 << 20).expect("open");
        a.write(&key, b"a").expect("write");
        let b = DiskCache::open(&root, "binding-b", 1 << 20).expect("open");
        assert!(matches!(b.read(&key), Found::Missing));
        assert!(matches!(a.read(&key), Found::Entry(..)));
    }
}
