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

/// Names JavaScript and TypeScript add to the lists above: camelCase `sendEvent`, and the
/// `EventEmitter` methods `addListener` and `once`. `dispatchEvent` and `addEventListener` are
/// left out on purpose: they are the DOM's, and a literal there is a browser event, not ours.
pub const SCRIPT_PUBLISH_NAMES: &[&str] = &["sendEvent"];
pub const SCRIPT_SUBSCRIBE_NAMES: &[&str] = &["addListener", "once"];
pub const SCRIPT_QUIET_WHEN_DYNAMIC: &[&str] = &["once"];
/// Event names Node's streams, sockets, servers and processes emit themselves. A literal one on a
/// script call gives no claim: the name is shared by unrelated files, so it would join them.
pub const SCRIPT_BUILTIN_EVENTS: &[&str] = &[
    "error", "data", "end", "close", "finish", "drain", "readable", "connect", "message", "exit",
];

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

/// [`role_of`] for a JavaScript or TypeScript callee.
#[must_use]
pub fn script_role_of(callee: &str) -> Option<EventRole> {
    role_of(callee).or_else(|| {
        if SCRIPT_PUBLISH_NAMES.contains(&callee) {
            Some(EventRole::Publish)
        } else if SCRIPT_SUBSCRIBE_NAMES.contains(&callee) {
            Some(EventRole::Subscribe)
        } else {
            None
        }
    })
}

/// [`dynamic_is_unknown`] for a JavaScript or TypeScript callee.
#[must_use]
pub fn script_dynamic_is_unknown(callee: &str) -> bool {
    dynamic_is_unknown(callee) && !SCRIPT_QUIET_WHEN_DYNAMIC.contains(&callee)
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

/// The text of a plain JavaScript or TypeScript string token (`"x"`, `'x'`, or a template with
/// no substitution), or `None` for anything else: a token with an escape sequence (we do not
/// decode) or one that is not a valid name.
#[must_use]
pub fn script_literal_name(token: &str) -> Option<&str> {
    let quote = token
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\'' | '`'))?;
    let inner = token.strip_prefix(quote)?.strip_suffix(quote)?;
    let substitution = quote == '`' && inner.contains("${");
    (!inner.contains('\\') && !substitution && is_valid_name(inner)).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn script_literals_are_plain_strings_and_templates_without_substitution() {
        assert_eq!(script_literal_name("\"a.b\""), Some("a.b"));
        assert_eq!(script_literal_name("'a.b'"), Some("a.b"));
        assert_eq!(script_literal_name("`a.b`"), Some("a.b"));
        assert_eq!(script_literal_name("'a\"b'"), Some("a\"b"));
        assert_eq!(script_literal_name("`a.${b}`"), None);
        assert_eq!(script_literal_name("'a\\nb'"), None);
        assert_eq!(script_literal_name("''"), None);
        assert_eq!(script_literal_name("'a"), None);
        assert_eq!(script_literal_name("\"a'"), None);
        assert_eq!(script_literal_name("name"), None);
        assert_eq!(script_literal_name("'a\u{200B}b'"), None);
    }

    #[test]
    fn script_names_add_to_the_shared_lists() {
        assert_eq!(script_role_of("emit"), Some(EventRole::Publish));
        assert_eq!(script_role_of("sendEvent"), Some(EventRole::Publish));
        assert_eq!(script_role_of("once"), Some(EventRole::Subscribe));
        assert_eq!(script_role_of("addEventListener"), None);
        assert_eq!(role_of("once"), None);
        assert!(script_dynamic_is_unknown("emit"));
        assert!(!script_dynamic_is_unknown("on"));
        assert!(!script_dynamic_is_unknown("once"));
        assert!(SCRIPT_BUILTIN_EVENTS.contains(&"error"));
    }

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
            "{PUBLISH_NAMES:?}|{SUBSCRIBE_NAMES:?}|{QUIET_WHEN_DYNAMIC:?}|{MAX_EVENT_NAME_BYTES}|{SCRIPT_PUBLISH_NAMES:?}|{SCRIPT_SUBSCRIBE_NAMES:?}|{SCRIPT_QUIET_WHEN_DYNAMIC:?}|{SCRIPT_BUILTIN_EVENTS:?}"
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
        "cd573ee07be075aef9d15d6460362c44489f23a2b609e205d94442a010b698ec";
}
