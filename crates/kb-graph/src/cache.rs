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

use crate::facts::{FACTS_SCHEMA, FileFacts};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

/// What parses a file. It is part of the cache key: the same bytes are not the same facts under
/// two parsers, and each language has the version of its own grammar, so moving one grammar
/// reuses nothing of the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    /// `.js`, `.mjs` and `.cjs`.
    JavaScript,
    /// `.ts`.
    TypeScript,
    /// `.tsx` and `.jsx`: the TSX grammar, which reads JSX.
    Tsx,
    /// JSON, read for contracts (`contract.rs`).
    Json,
}

impl Language {
    /// By the extension of the path; `None` for a file nothing here reads.
    #[must_use]
    pub fn of(path: &str) -> Option<Self> {
        match path.rsplit_once('.')?.1 {
            "rs" => Some(Self::Rust),
            "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            "ts" => Some(Self::TypeScript),
            "tsx" | "jsx" => Some(Self::Tsx),
            _ if crate::contract::is_json(path) => Some(Self::Json),
            _ => None,
        }
    }

    /// Whether the script extractor (`script.rs`) reads this language.
    #[must_use]
    pub const fn is_script(self) -> bool {
        matches!(self, Self::JavaScript | Self::TypeScript | Self::Tsx)
    }

    const fn tag(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Json => "json",
        }
    }

    /// The parser crate and its exact version, as the cache key has it. A test keeps each one
    /// equal to `Cargo.toml`.
    #[must_use]
    pub const fn grammar_version(self) -> &'static str {
        match self {
            Self::Rust => "tree-sitter-rust 0.24.2",
            Self::JavaScript => "tree-sitter-javascript 0.25.0",
            Self::TypeScript | Self::Tsx => "tree-sitter-typescript 0.23.2",
            Self::Json => "serde_json 1",
        }
    }

    /// The start of the `method` of a claim found in a file of this language, for example
    /// `tree-sitter/typescript@0.23.2`. `None` for JSON, whose claims name their own method.
    #[must_use]
    pub fn method_prefix(self) -> Option<String> {
        let name = match self {
            Self::Rust => "rust",
            Self::JavaScript => "javascript",
            Self::TypeScript | Self::Tsx => "typescript",
            Self::Json => return None,
        };
        let version = self
            .grammar_version()
            .rsplit(' ')
            .next()
            .unwrap_or_default();
        Some(format!("tree-sitter/{name}@{version}"))
    }
}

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
        Self::with_language(
            Language::Rust,
            bytes,
            grammar_version,
            config_version,
            max_depth,
        )
    }

    /// The key of `file` under `config`; `None` for a file that is not read (see [`Language::of`]).
    #[must_use]
    pub fn of_file(file: &crate::SourceFile, config: &crate::Config) -> Option<Self> {
        let language = Language::of(&file.path)?;
        Some(Self::with_language(
            language,
            &file.bytes,
            language.grammar_version(),
            config.config_version,
            config.limits.max_depth,
        ))
    }

    #[must_use]
    pub fn with_language(
        language: Language,
        bytes: &[u8],
        grammar_version: &str,
        config_version: u32,
        max_depth: usize,
    ) -> Self {
        Self {
            digest: Sha256::digest(bytes).into(),
            language: language.tag(),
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
        hash.update(FACTS_SCHEMA.to_be_bytes());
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
            facts_schema: FACTS_SCHEMA,
            max_depth: self.max_depth,
        }
    }
}

/// The key as stored in an entry, so a renamed or swapped file is noticed.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyEcho {
    digest: String,
    language: String,
    grammar_version: String,
    config_version: u32,
    facts_schema: u32,
    max_depth: usize,
}

/// `facts` is the JSON text of the facts, so the checksum covers exactly the bytes stored.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

    /// Stores the entry in `bytes` under `key`, where `source` is the file the key was made
    /// from. False, and nothing stored, when the bytes are not an entry of this format and facts
    /// schema for exactly this key, the checksum is wrong, or the facts could not come from
    /// `source` (a line past its end, more items than it has bytes).
    pub fn load(&mut self, key: CacheKey, bytes: &[u8], source: &[u8]) -> bool {
        let Some(facts) = decode(&key, bytes, source) else {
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

fn decode(key: &CacheKey, bytes: &[u8], source: &[u8]) -> Option<FileFacts> {
    let entry: Entry = serde_json::from_slice(bytes).ok()?;
    if entry.format != ENTRY_FORMAT
        || entry.key != key.echo()
        || entry.sha256 != hex(&Sha256::digest(entry.facts.as_bytes()))
    {
        return None;
    }
    let facts: FileFacts = serde_json::from_str(&entry.facts).ok()?;
    facts.is_plausible_for(source).then_some(facts)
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
        assert!(other.load(key.clone(), &bytes, SOURCE.as_bytes()));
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
            assert!(!other.load(wrong, &bytes, SOURCE.as_bytes()));
        }
        assert!(other.is_empty());
    }

    #[test]
    fn damaged_or_foreign_bytes_are_refused() {
        let (key, cache) = stored();
        let bytes = cache.encode(&key).expect("encoded");
        let mut other = ParseCache::default();
        assert!(!other.load(key.clone(), b"", SOURCE.as_bytes()));
        assert!(!other.load(key.clone(), b"not json", SOURCE.as_bytes()));
        let half = bytes.get(..bytes.len() / 2).expect("half");
        assert!(!other.load(key.clone(), half, SOURCE.as_bytes()));
        // A changed byte inside the facts breaks the checksum.
        let text = String::from_utf8(bytes).expect("utf8");
        let tampered = text.replacen("m::c", "m::z", 1);
        assert_ne!(text, tampered);
        assert!(!other.load(key, tampered.as_bytes(), SOURCE.as_bytes()));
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
        assert!(!ParseCache::default().load(key, &bytes, SOURCE.as_bytes()));
    }

    /// An entry with a valid checksum for `facts`, as an attacker who can write the cache would
    /// make it.
    fn forged(key: &CacheKey, facts: String) -> Vec<u8> {
        let entry = Entry {
            format: ENTRY_FORMAT,
            key: key.echo(),
            sha256: hex(&Sha256::digest(facts.as_bytes())),
            facts,
        };
        serde_json::to_vec(&entry).expect("json")
    }

    fn facts_json(key: &CacheKey) -> String {
        let (_, cache) = stored();
        serde_json::to_string(cache.get(key).expect("facts").as_ref()).expect("json")
    }

    #[test]
    fn a_caller_index_outside_the_names_of_the_file_is_refused() {
        let (key, _) = stored();
        let json = facts_json(&key);
        assert!(json.contains("\"caller\":0"), "{json}");
        assert!(json.contains("\"callers\":[\"a\"]"), "{json}");
        for broken in [
            json.replacen("\"caller\":0", "\"caller\":1", 1),
            json.replacen("\"callers\":[\"a\"]", "\"callers\":[]", 1),
        ] {
            assert_ne!(json, broken);
            assert!(!ParseCache::default().load(
                key.clone(),
                &forged(&key, broken),
                SOURCE.as_bytes()
            ));
        }
    }

    #[test]
    fn a_line_past_the_end_of_the_file_is_refused() {
        let (key, _) = stored();
        // SOURCE has two lines (three counting the empty one after the last newline).
        let broken = facts_json(&key).replacen("\"start\":2,\"end\":2", "\"start\":2,\"end\":4", 1);
        assert!(!ParseCache::default().load(key.clone(), &forged(&key, broken), SOURCE.as_bytes()));
    }

    #[test]
    fn more_items_than_the_file_has_bytes_are_refused() {
        let (key, _) = stored();
        let one = "{\"qname\":\"f\",\"kind\":\"Function\",\"origin\":\"Free\",\"cfg\":false,\"lines\":{\"start\":1,\"end\":1},\"lead\":1}";
        let many = vec![one; SOURCE.len() + 2].join(",");
        let facts = format!(
            "{{\"macro_scopes\":[],\"defs\":[{many}],\"test_spans\":[],\"impls\":[],\"uses\":[],\"calls\":[],\"events\":[],\"literals\":[],\"callers\":[],\"contract\":null}}"
        );
        assert!(
            serde_json::from_str::<FileFacts>(&facts).is_ok(),
            "the forged facts parse"
        );
        assert!(!ParseCache::default().load(key.clone(), &forged(&key, facts), SOURCE.as_bytes()));
    }

    #[test]
    fn contract_facts_round_trip_and_a_forged_ref_is_refused() {
        let source = "{\n  \"$ref\": \"a.json\"\n}\n";
        let key = CacheKey::with_language(Language::Json, source.as_bytes(), "g", 1, 8);
        assert_ne!(key, CacheKey::new(source.as_bytes(), "g", 1, 8));
        let facts = FileFacts {
            contract: Some(crate::contract::extract(source).expect("json")),
            ..FileFacts::default()
        };
        let mut cache = ParseCache::default();
        cache.insert(key.clone(), Arc::new(facts));
        let bytes = cache.encode(&key).expect("encoded");
        let mut other = ParseCache::default();
        assert!(other.load(key.clone(), &bytes, source.as_bytes()));
        assert_eq!(other.get(&key), cache.get(&key));
        let json = serde_json::to_string(cache.get(&key).expect("facts").as_ref()).expect("json");
        // A line the file does not have, a target the parser would not keep, and a literal that
        // is not a valid name.
        for (from, to) in [
            ("\"start\":2,\"end\":2", "\"start\":2,\"end\":9"),
            ("\"target\":\"a.json\"", "\"target\":\"\""),
            (
                "\"literals\":[]",
                "\"literals\":[{\"text\":\"\",\"caller\":null,\"include\":false,\"lines\":{\"start\":1,\"end\":1}}]",
            ),
        ] {
            let broken = json.replacen(from, to, 1);
            assert_ne!(json, broken, "{from}");
            assert!(
                !ParseCache::default().load(key.clone(), &forged(&key, broken), source.as_bytes()),
                "{from}"
            );
        }
    }

    #[test]
    fn a_field_the_facts_do_not_have_is_refused() {
        let (key, _) = stored();
        let extra =
            facts_json(&key).replacen("{\"macro_scopes\"", "{\"extra\":1,\"macro_scopes\"", 1);
        assert!(!ParseCache::default().load(key.clone(), &forged(&key, extra), SOURCE.as_bytes()));
    }

    #[test]
    fn an_entry_of_another_facts_schema_is_refused() {
        let (key, cache) = stored();
        let bytes = cache.encode(&key).expect("encoded");
        let text = String::from_utf8(bytes).expect("utf8");
        let old = text.replacen(
            &format!("\"facts_schema\":{FACTS_SCHEMA}"),
            "\"facts_schema\":0",
            1,
        );
        assert_ne!(text, old);
        assert!(!ParseCache::default().load(key, old.as_bytes(), SOURCE.as_bytes()));
    }

    /// The facts types are in `facts.rs`. When this fails the shape of the facts (or how they are
    /// read) changed: bump `FACTS_SCHEMA` so no entry from an older binary is accepted, then put
    /// the new hash here. Comments and blank lines do not count.
    #[test]
    fn the_facts_schema_version_follows_the_facts_types() {
        let code: String = include_str!("facts.rs")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            hex(&Sha256::digest(code.as_bytes())),
            PINNED_FACTS_HASH,
            "facts.rs changed: bump FACTS_SCHEMA and update PINNED_FACTS_HASH"
        );
    }

    const PINNED_FACTS_HASH: &str =
        "8922cdcaea03219ca00d2365a53a653aeaa900ed8f859e5093e24685f3a16c93";
}
