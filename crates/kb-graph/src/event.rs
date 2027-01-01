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

/// Source text is data: a name is an id only when it is short, non-empty and has no control
/// character (NUL, newline, escape codes). Anything else is treated as a name we cannot read.
#[must_use]
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_EVENT_NAME_BYTES && !name.chars().any(char::is_control)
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
        let inner = token.strip_prefix('"')?.strip_suffix('"')?;
        if inner.contains('\\') {
            return None;
        }
        inner
    };
    is_valid_name(inner).then_some(inner)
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
        let text = format!("{PUBLISH_NAMES:?}|{SUBSCRIBE_NAMES:?}|{MAX_EVENT_NAME_BYTES}");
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
        "9965434ab5e563f2db3f045c7304ecab2d44c69d22e3ab3219fcaa26b5c28676";
}
