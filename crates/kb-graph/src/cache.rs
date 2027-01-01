//! Parse cache keyed by content. A hit needs the same bytes, the same language, the same grammar
//! version, the same builder configuration version and the same depth limit, so a warm build
//! cannot differ from a cold one. The path is not part of the key: a moved file is a hit.
//!
//! The cache has no eviction; the caller decides how long one lives. Only successful parses
//! are stored: a timeout depends on the machine, and a broken file is cheap to refuse again.
//!
//! An entry can be written out ([`ParseCache::encode`]) and read back ([`ParseCache::load`]) as
//! bytes; this crate does no I/O, so where the bytes go is the caller's business. The bytes are
//! data derived from untrusted source and may have been damaged or replaced: `load` refuses an
//! entry whose key, checksum or line ranges do not check out. The checksum finds damage, not
//! forgery: whoever can write the cache can write a matching checksum, so a cache directory must
//! be private to the process owner.

use crate::facts::FileFacts;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

pub const LANGUAGE: &str = "rust";

/// Bump when the entry layout below changes.
const ENTRY_FORMAT: u32 = 1;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    digest: [u8; 32],
    language: &'static str,
    grammar_version: String,
    config_version: u32,
    max_depth: usize,
}

impl CacheKey {
    #[must_use]
    pub fn new(bytes: &[u8], grammar_version: &str, config_version: u32, max_depth: usize) -> Self {
        Self {
            digest: Sha256::digest(bytes).into(),
            language: LANGUAGE,
            grammar_version: grammar_version.to_owned(),
            config_version,
            max_depth,
        }
    }

    /// A name for the key that is safe as a file name: the SHA-256 of every part of the key.
    #[must_use]
    pub fn file_stem(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.digest);
        for part in [self.language, &self.grammar_version] {
            hash.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
            hash.update(part.as_bytes());
        }
        hash.update(self.config_version.to_be_bytes());
        hash.update(
            u64::try_from(self.max_depth)
                .unwrap_or(u64::MAX)
                .to_be_bytes(),
        );
        hex(&hash.finalize())
    }

    fn echo(&self) -> KeyEcho {
        KeyEcho {
            digest: hex(&self.digest),
            language: self.language.to_owned(),
            grammar_version: self.grammar_version.clone(),
            config_version: self.config_version,
            max_depth: self.max_depth,
        }
    }
}

/// The key as stored in an entry, so a renamed or swapped file is noticed.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeyEcho {
    digest: String,
    language: String,
    grammar_version: String,
    config_version: u32,
    max_depth: usize,
}

/// `facts` is the JSON text of the facts, so the checksum covers exactly the bytes stored.
#[derive(Serialize, Deserialize)]
struct Entry {
    format: u32,
    key: KeyEcho,
    sha256: String,
    facts: String,
}

#[derive(Debug, Default)]
pub struct ParseCache {
    entries: HashMap<CacheKey, Arc<FileFacts>>,
}

impl ParseCache {
    #[must_use]
    pub fn get(&self, key: &CacheKey) -> Option<Arc<FileFacts>> {
        self.entries.get(key).cloned()
    }

    pub fn insert(&mut self, key: CacheKey, facts: Arc<FileFacts>) {
        self.entries.insert(key, facts);
    }

    #[must_use]
    pub fn contains(&self, key: &CacheKey) -> bool {
        self.entries.contains_key(key)
    }

    /// The entry for `key` as bytes, if the cache holds it.
    #[must_use]
    pub fn encode(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let facts = serde_json::to_string(self.entries.get(key)?.as_ref()).ok()?;
        let entry = Entry {
            format: ENTRY_FORMAT,
            key: key.echo(),
            sha256: hex(&Sha256::digest(facts.as_bytes())),
            facts,
        };
        serde_json::to_vec(&entry).ok()
    }

    /// Stores the entry in `bytes` under `key`. False, and nothing stored, when the bytes are not
    /// an entry of this format for exactly this key, or the checksum or a line range is wrong.
    pub fn load(&mut self, key: CacheKey, bytes: &[u8]) -> bool {
        let Some(facts) = decode(&key, bytes) else {
            return false;
        };
        self.entries.insert(key, Arc::new(facts));
        true
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn decode(key: &CacheKey, bytes: &[u8]) -> Option<FileFacts> {
    let entry: Entry = serde_json::from_slice(bytes).ok()?;
    if entry.format != ENTRY_FORMAT
        || entry.key != key.echo()
        || entry.sha256 != hex(&Sha256::digest(entry.facts.as_bytes()))
    {
        return None;
    }
    let facts: FileFacts = serde_json::from_str(&entry.facts).ok()?;
    facts.is_well_formed().then_some(facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, rust};

    #[test]
    fn every_part_of_the_key_matters() {
        let base = CacheKey::new(b"a", "g1", 1, 8);
        assert_eq!(base, CacheKey::new(b"a", "g1", 1, 8));
        for other in [
            CacheKey::new(b"b", "g1", 1, 8),
            CacheKey::new(b"a", "g2", 1, 8),
            CacheKey::new(b"a", "g1", 2, 8),
            CacheKey::new(b"a", "g1", 1, 9),
        ] {
            assert_ne!(base, other);
            assert_ne!(base.file_stem(), other.file_stem());
        }
        assert_eq!(
            base.file_stem(),
            CacheKey::new(b"a", "g1", 1, 8).file_stem()
        );
        assert_eq!(base.file_stem().len(), 64);
    }

    #[test]
    fn a_stored_entry_is_found_by_its_key() {
        let mut cache = ParseCache::default();
        assert!(cache.is_empty());
        let key = CacheKey::new(b"a", "g", 1, 8);
        cache.insert(key.clone(), Arc::new(FileFacts::default()));
        assert_eq!(cache.len(), 1);
        assert!(cache.get(&key).is_some());
        assert!(cache.contains(&key));
        assert!(cache.get(&CacheKey::new(b"b", "g", 1, 8)).is_none());
    }

    const SOURCE: &str = "fn a() { b(); }\nmod m { fn c() {} }\n";

    fn stored() -> (CacheKey, ParseCache) {
        let key = CacheKey::new(SOURCE.as_bytes(), "g", 1, 8);
        let facts = rust::extract(SOURCE, &Config::default().limits).expect("parses");
        let mut cache = ParseCache::default();
        cache.insert(key.clone(), Arc::new(facts));
        (key, cache)
    }

    #[test]
    fn an_entry_round_trips_to_equal_facts() {
        let (key, cache) = stored();
        let bytes = cache.encode(&key).expect("encoded");
        let mut other = ParseCache::default();
        assert!(other.load(key.clone(), &bytes));
        assert_eq!(other.get(&key), cache.get(&key));
        assert!(cache.encode(&CacheKey::new(b"x", "g", 1, 8)).is_none());
    }

    #[test]
    fn an_entry_under_another_key_is_refused() {
        let (key, cache) = stored();
        let bytes = cache.encode(&key).expect("encoded");
        let mut other = ParseCache::default();
        for wrong in [
            CacheKey::new(b"x", "g", 1, 8),
            CacheKey::new(SOURCE.as_bytes(), "g2", 1, 8),
            CacheKey::new(SOURCE.as_bytes(), "g", 2, 8),
            CacheKey::new(SOURCE.as_bytes(), "g", 1, 9),
        ] {
            assert!(!other.load(wrong, &bytes));
        }
        assert!(other.is_empty());
    }

    #[test]
    fn damaged_or_foreign_bytes_are_refused() {
        let (key, cache) = stored();
        let bytes = cache.encode(&key).expect("encoded");
        let mut other = ParseCache::default();
        assert!(!other.load(key.clone(), b""));
        assert!(!other.load(key.clone(), b"not json"));
        let half = bytes.get(..bytes.len() / 2).expect("half");
        assert!(!other.load(key.clone(), half));
        // A changed byte inside the facts breaks the checksum.
        let text = String::from_utf8(bytes).expect("utf8");
        let tampered = text.replacen("m::c", "m::z", 1);
        assert_ne!(text, tampered);
        assert!(!other.load(key, tampered.as_bytes()));
        assert!(other.is_empty());
    }

    #[test]
    fn a_line_range_the_parser_cannot_make_is_refused_despite_a_matching_checksum() {
        let (key, cache) = stored();
        let facts = serde_json::to_string(cache.get(&key).expect("facts").as_ref()).expect("json");
        let broken = facts.replacen("\"start\":2,\"end\":2", "\"start\":3,\"end\":2", 1);
        assert_ne!(facts, broken);
        let entry = Entry {
            format: ENTRY_FORMAT,
            key: key.echo(),
            sha256: hex(&Sha256::digest(broken.as_bytes())),
            facts: broken,
        };
        let bytes = serde_json::to_vec(&entry).expect("json");
        assert!(!ParseCache::default().load(key, &bytes));
    }
}
