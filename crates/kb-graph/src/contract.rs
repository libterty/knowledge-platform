//! Contract files: JSON Schema files in the tree, read as data. The facts of one file are its
//! top-level `$id` and its `$ref` strings with their lines; nothing is fetched and no `$ref` is
//! followed here (`link/contract.rs` matches them against the other files of the tree).
//!
//! A file is a contract when its name ends in `.schema.json`, or when it is JSON whose top level
//! is an object with a string `$schema` or `$id`. The name is the linker's to judge: the facts
//! only say whether the top level is marked.
//!
//! The text is checked as one JSON document by `serde_json` (which also limits the depth), then
//! scanned once for the positions of the `$ref` strings, because a claim needs a line. The scan
//! follows the structure of a schema far enough to tell a `$ref` keyword from data: a `$ref` in
//! `enum`, `const`, `examples` or `default` is an example, and a key under `properties`,
//! `patternProperties`, `$defs`, `definitions`, `dependentSchemas` or `dependencies` is a name.
//! The lists below shape the facts, so changing one needs a new `CONFIG_VERSION`.

use crate::event::is_valid_name;
use crate::facts::{ContractFacts, ContractRef, Lines};
use crate::parse::ParseFailure;
use serde::de::IgnoredAny;
use std::num::NonZeroU32;

/// Keywords whose value maps names to schemas.
const NAME_MAPS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
/// Keywords whose value is data, not a schema.
const DATA_KEYWORDS: &[&str] = &["enum", "const", "examples", "default"];
/// `serde_json` refuses a document nested deeper than 128, so the scan is never deeper.
const MAX_DEPTH: usize = 128;

#[must_use]
pub fn is_json(path: &str) -> bool {
    path.ends_with(".json")
}

/// Named as a schema file, whatever it holds.
#[must_use]
pub fn is_schema_name(path: &str) -> bool {
    path.ends_with(".schema.json")
}

/// # Errors
/// [`ParseFailure::InvalidJson`] when the text is not one JSON document (or is nested too deep).
pub fn extract(text: &str) -> Result<ContractFacts, ParseFailure> {
    serde_json::from_str::<IgnoredAny>(text).map_err(|_| ParseFailure::InvalidJson)?;
    let mut scan = Scan {
        text,
        pos: 0,
        line: 1,
        counted: 0,
        facts: ContractFacts::default(),
    };
    scan.value(Kind::Schema, true, 0)
        .ok_or(ParseFailure::InvalidJson)?;
    Ok(scan.facts)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An object whose keys are keywords.
    Schema,
    /// An object whose keys are names and whose values are schemas.
    Names,
    /// Anything under a data keyword.
    Data,
}

type Span = (usize, usize);

struct Scan<'a> {
    text: &'a str,
    pos: usize,
    /// The line of offset `counted`.
    line: u32,
    counted: usize,
    facts: ContractFacts,
}

impl Scan<'_> {
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos = self.pos.saturating_add(1);
        }
    }

    /// The string at the position, with its quotes.
    fn string(&mut self) -> Option<Span> {
        let start = self.pos;
        self.pos = self.pos.saturating_add(1);
        loop {
            match self.byte()? {
                b'\\' => self.pos = self.pos.saturating_add(2),
                b'"' => {
                    self.pos = self.pos.saturating_add(1);
                    return Some((start, self.pos));
                }
                _ => self.pos = self.pos.saturating_add(1),
            }
        }
    }

    /// The text of a string token, escapes decoded.
    fn decode(&self, (start, end): Span) -> Option<String> {
        serde_json::from_str(self.text.get(start..end)?).ok()
    }

    /// The line of `offset`. Offsets come in increasing order, so each byte is counted once.
    fn line_at(&mut self, offset: usize) -> Option<NonZeroU32> {
        let seen = self.text.as_bytes().get(self.counted..offset)?;
        let newlines = u32::try_from(seen.iter().filter(|b| **b == b'\n').count()).ok()?;
        self.line = self.line.saturating_add(newlines);
        self.counted = offset;
        NonZeroU32::new(self.line)
    }

    fn value(&mut self, kind: Kind, top: bool, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_space();
        match self.byte()? {
            b'{' => self.object(kind, top, depth),
            b'[' => self.array(kind, depth),
            b'"' => self.string().map(|_| ()),
            _ => {
                // A number, `true`, `false` or `null`.
                while !matches!(
                    self.byte(),
                    None | Some(b',' | b']' | b'}' | b' ' | b'\n' | b'\t' | b'\r')
                ) {
                    self.pos = self.pos.saturating_add(1);
                }
                Some(())
            }
        }
    }

    fn array(&mut self, kind: Kind, depth: usize) -> Option<()> {
        self.pos = self.pos.saturating_add(1);
        // An array of names is not a thing; whatever is in one is data.
        let item = if kind == Kind::Names {
            Kind::Data
        } else {
            kind
        };
        self.skip_space();
        if self.byte()? == b']' {
            self.pos = self.pos.saturating_add(1);
            return Some(());
        }
        loop {
            self.value(item, false, depth.saturating_add(1))?;
            self.skip_space();
            let next = self.byte()?;
            self.pos = self.pos.saturating_add(1);
            match next {
                b',' => {}
                b']' => return Some(()),
                _ => return None,
            }
        }
    }

    fn object(&mut self, kind: Kind, top: bool, depth: usize) -> Option<()> {
        self.pos = self.pos.saturating_add(1);
        self.skip_space();
        if self.byte()? == b'}' {
            self.pos = self.pos.saturating_add(1);
            return Some(());
        }
        loop {
            self.skip_space();
            let key_at = self.string()?;
            let key = self.decode(key_at)?;
            self.skip_space();
            if self.byte()? != b':' {
                return None;
            }
            self.pos = self.pos.saturating_add(1);
            self.skip_space();
            let is_string = self.byte()? == b'"';
            if is_string && kind == Kind::Schema && key == "$ref" {
                let at = self.string()?;
                self.reference(at)?;
            } else if is_string && top && matches!(key.as_str(), "$schema" | "$id") {
                let at = self.string()?;
                self.mark(&key, at)?;
            } else {
                let child = match kind {
                    Kind::Data => Kind::Data,
                    Kind::Names => Kind::Schema,
                    Kind::Schema if NAME_MAPS.contains(&key.as_str()) => Kind::Names,
                    Kind::Schema if DATA_KEYWORDS.contains(&key.as_str()) => Kind::Data,
                    Kind::Schema => Kind::Schema,
                };
                self.value(child, false, depth.saturating_add(1))?;
            }
            self.skip_space();
            let next = self.byte()?;
            self.pos = self.pos.saturating_add(1);
            match next {
                b',' => {}
                b'}' => return Some(()),
                _ => return None,
            }
        }
    }

    fn reference(&mut self, at: Span) -> Option<()> {
        let target = self.decode(at)?;
        let line = self.line_at(at.0)?;
        if is_valid_name(&target) {
            self.facts.refs.push(ContractRef {
                target,
                lines: Lines {
                    start: line,
                    end: line,
                },
            });
        }
        Some(())
    }

    /// A string `$schema` or `$id` at the top level. The last one of a repeated key wins, as in a
    /// parsed document.
    fn mark(&mut self, key: &str, at: Span) -> Option<()> {
        self.facts.marked = true;
        if key == "$id" {
            let text = self.decode(at)?;
            let id = text.split('#').next().unwrap_or_default();
            self.facts.id = is_valid_name(id).then(|| id.to_owned());
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(text: &str) -> Vec<(String, u32)> {
        extract(text)
            .unwrap()
            .refs
            .into_iter()
            .map(|r| (r.target, r.lines.start.get()))
            .collect()
    }

    #[test]
    fn the_top_level_decides_whether_a_file_is_marked() {
        assert!(extract("{\"$schema\": \"x\"}").unwrap().marked);
        assert!(extract("{\"$id\": \"x\"}").unwrap().marked);
        assert!(!extract("{\"$id\": 1}").unwrap().marked);
        assert!(!extract("{\"a\": {\"$id\": \"x\"}}").unwrap().marked);
        assert!(!extract("[{\"$id\": \"x\"}]").unwrap().marked);
        assert!(!extract("null").unwrap().marked);
    }

    #[test]
    fn an_id_loses_its_fragment_and_a_bad_one_is_no_id() {
        assert_eq!(
            extract("{\"$id\": \"urn:a#frag\"}").unwrap().id.as_deref(),
            Some("urn:a")
        );
        assert_eq!(extract("{\"$id\": \"#only\"}").unwrap().id, None);
        assert_eq!(extract("{\"$id\": \"\"}").unwrap().id, None);
        let long = format!("{{\"$id\": \"{}\"}}", "x".repeat(300));
        let facts = extract(&long).unwrap();
        assert!(facts.marked);
        assert_eq!(facts.id, None);
    }

    #[test]
    fn lines_follow_newlines_only_and_count_each_byte_once() {
        let text = "{\r\n \"allOf\": [\r\n  {\"$ref\": \"a\"},\r\n\r\n  {\"$ref\": \"b\"}]}\r\n";
        assert_eq!(refs(text), [("a".to_owned(), 3), ("b".to_owned(), 5)]);
    }

    #[test]
    fn strings_with_escaped_quotes_and_braces_do_not_confuse_the_scan() {
        let text = "{\"description\": \"a \\\" } { [ $ref\", \"items\": {\"$ref\": \"x\"}}";
        assert_eq!(refs(text), [("x".to_owned(), 1)]);
    }

    #[test]
    fn a_ref_that_is_not_a_string_or_not_a_valid_name_is_dropped() {
        assert_eq!(refs("{\"$ref\": {\"a\": 1}}"), []);
        assert_eq!(refs("{\"$ref\": \"\"}"), []);
        assert_eq!(refs("{\"$ref\": \"a\\u0000b\"}"), []);
    }

    #[test]
    fn a_document_that_is_not_json_is_refused() {
        for text in ["", "{", "{} {}", "{\"a\": 1,}", "\u{feff}{}", "{'a': 1}"] {
            assert_eq!(extract(text), Err(ParseFailure::InvalidJson), "{text:?}");
        }
    }

    #[test]
    fn the_keyword_lists_are_pinned_to_the_config_version() {
        use sha2::{Digest, Sha256};
        let text = format!("{NAME_MAPS:?}|{DATA_KEYWORDS:?}");
        let hash: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hash, PINNED_LISTS_HASH,
            "the contract keyword lists changed: bump CONFIG_VERSION and update PINNED_LISTS_HASH"
        );
    }

    const PINNED_LISTS_HASH: &str =
        "77a3ca8b0568dec19c2429b08b902834eecc9219400585307c70b3cf835ba698";
}
