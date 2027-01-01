//! Event calls: which callee names publish or subscribe, and which string literals may become
//! an event id. The lists are configuration of the builder, fixed in code and not read from the
//! repository under analysis. They shape the facts, so changing one needs a new
//! `CONFIG_VERSION` (a test pins their hash).
//!
//! Detection is textual: the last segment of the callee path (`bus.publish(..)`,
//! `events::emit(..)`) is compared with the lists, with no type information. An edge made this
//! way is at best inferred. `listen` is left out on purpose: it is what servers and sockets
//! call, and a literal first argument there is an address, not an event.

use crate::facts::EventRole;

pub const PUBLISH_NAMES: &[&str] = &["publish", "emit", "send_event", "dispatch_event"];
pub const SUBSCRIBE_NAMES: &[&str] = &["subscribe", "on", "add_listener"];
/// Names too common to guess at: with a first argument that is not a string literal they give
/// no claim at all, where any other listed name gives an unknown one.
pub const QUIET_WHEN_DYNAMIC: &[&str] = &["on"];

/// The longest event name that becomes part of a node id, in bytes.
pub const MAX_EVENT_NAME_BYTES: usize = 256;

#[must_use]
pub fn role_of(callee: &str) -> Option<EventRole> {
    if PUBLISH_NAMES.contains(&callee) {
        Some(EventRole::Publish)
    } else if SUBSCRIBE_NAMES.contains(&callee) {
        Some(EventRole::Subscribe)
    } else {
        None
    }
}

/// Unicode format characters (general category Cf) that show nothing or change how the text
/// around them is shown: soft hyphen, Arabic marks, zero-width and direction marks and
/// overrides, word joiners and invisible operators, the byte order mark, interlinear
/// annotation, and the tag characters.
fn is_format(c: char) -> bool {
    matches!(c,
        '\u{AD}' | '\u{600}'..='\u{605}' | '\u{61C}' | '\u{6DD}' | '\u{70F}'
        | '\u{890}'..='\u{891}' | '\u{8E2}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}' | '\u{E0020}'..='\u{E007F}')
}

/// Source text is data: a name is an id only when it is short, non-empty and has no control
/// or invisible format character (NUL, newline, escape codes, direction overrides). Anything
/// else is treated as a name we cannot read.
#[must_use]
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_EVENT_NAME_BYTES
        && !name.chars().any(|c| c.is_control() || is_format(c))
}

/// Whether a call of `callee` with a first argument that is not a literal makes an unknown
/// claim.
#[must_use]
pub fn dynamic_is_unknown(callee: &str) -> bool {
    !QUIET_WHEN_DYNAMIC.contains(&callee)
}

/// The text of a plain string literal (`"x"` or `r#"x"#`), or `None` when the token is anything
/// else, has an escape sequence (we do not decode), or is not a valid name.
#[must_use]
pub fn literal_name(token: &str) -> Option<&str> {
    let inner = if let Some(rest) = token.strip_prefix('r') {
        let hashes = rest.len() - rest.trim_start_matches('#').len();
        let fence = "#".repeat(hashes);
        rest.get(hashes..)?
            .strip_prefix('"')?
            .strip_suffix(&format!("\"{fence}"))?
    } else {
        token.strip_prefix('"')?.strip_suffix('"')?
    };
    // A backslash is an escape in a normal string and ambiguous in a raw one: neither is read.
    (!inner.contains('\\') && is_valid_name(inner)).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn plain_and_raw_literals_give_their_text() {
        assert_eq!(literal_name("\"a.b\""), Some("a.b"));
        assert_eq!(literal_name("r\"a\""), Some("a"));
        assert_eq!(literal_name("r##\"a\"#b\"##"), Some("a\"#b"));
        assert_eq!(literal_name("\"\""), None);
        assert_eq!(literal_name("\"a\\nb\""), None);
        assert_eq!(literal_name("b\"a\""), None);
        assert_eq!(literal_name("r#\"a\""), None);
        assert_eq!(literal_name("name"), None);
        assert_eq!(literal_name("\"a\u{0}b\""), None);
    }

    #[test]
    fn the_lists_are_pinned_to_the_config_version() {
        let text = format!(
            "{PUBLISH_NAMES:?}|{SUBSCRIBE_NAMES:?}|{QUIET_WHEN_DYNAMIC:?}|{MAX_EVENT_NAME_BYTES}"
        );
        let hash: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hash, PINNED_LISTS_HASH,
            "the event lists changed: bump CONFIG_VERSION and update PINNED_LISTS_HASH"
        );
    }

    const PINNED_LISTS_HASH: &str =
        "78e998e689741e7e54d66d954dee6ba3a3104010f8362eed7ef52422f4b2ae33";
}
