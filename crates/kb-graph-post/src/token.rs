//! The bearer token. It comes from a file or from an environment variable the operator names,
//! never from a command line argument (arguments show in `ps`). It is not logged, not in an
//! error and not in `Debug` output.

use std::fmt;
use std::io::Read;
use std::path::Path;

use crate::error::Error;

/// Longest token the service accepts (`MAX_TOKEN_BYTES` in kb-service).
const MAX_TOKEN_BYTES: usize = 512;

#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

impl Token {
    /// The first line of the file, so `echo token > file` works. The file should be readable by
    /// its owner only; that is the operator's to arrange.
    ///
    /// # Errors
    /// The file is missing, is not a regular file, is larger than a token can be, or holds no
    /// valid token. The message names the file, never its content.
    pub fn from_file(path: &Path) -> Result<Self, Error> {
        let fail = |why: &dyn fmt::Display| Error::new(path.display(), why);
        // Follows symlinks on purpose (Kubernetes secret mounts are symlinks). The open does not
        // block on a FIFO, and the type is checked on the handle.
        let file = crate::open::regular_file(path, true)
            .map_err(|err| fail(&format!("cannot be read as a regular file ({err})")))?;
        let mut raw = Vec::new();
        // A few bytes more than the longest token and its line ending: a longer file is refused
        // without reading it all.
        let limit = u64::try_from(MAX_TOKEN_BYTES)
            .unwrap_or(0)
            .saturating_add(3);
        file.take(limit)
            .read_to_end(&mut raw)
            .map_err(|err| fail(&err))?;
        // The first line, taken from the bytes: a multibyte character cut by the limit after it
        // must not reject a valid token.
        let line = raw.split(|byte| *byte == b'\n').next().unwrap_or_default();
        let line = std::str::from_utf8(line).map_err(|_| fail(&"is not UTF-8 text"))?;
        Self::parse(line).map_err(|why| fail(&why))
    }

    /// # Errors
    /// The variable is not set, is not UTF-8, or holds no valid token.
    pub fn from_env(name: &str) -> Result<Self, Error> {
        let fail = |why: &str| Error::new(format!("${name}"), why);
        let value = std::env::var_os(name).ok_or_else(|| fail("is not set"))?;
        let value = value.to_str().ok_or_else(|| fail("is not UTF-8 text"))?;
        Self::parse(value).map_err(|why| fail(&why))
    }

    fn parse(raw: &str) -> Result<Self, String> {
        let token = raw.trim();
        if token.is_empty() {
            return Err("holds no token".to_owned());
        }
        if token.len() > MAX_TOKEN_BYTES {
            return Err(format!("holds a token over {MAX_TOKEN_BYTES} bytes"));
        }
        if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("holds a token with whitespace or control characters".to_owned());
        }
        Ok(Self(token.to_owned()))
    }

    /// The value of the `Authorization` header.
    pub(crate) fn header_value(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_trimmed_and_checked_and_never_printed() {
        let token = Token::parse("  abc123\n").expect("ok");
        assert_eq!(token.header_value(), "Bearer abc123");
        assert!(!format!("{token:?}").contains("abc123"));
        for bad in ["", "   ", "a b", "a\tb", &"x".repeat(MAX_TOKEN_BYTES + 1)] {
            let err = Token::parse(bad).expect_err("bad");
            assert!(!err.contains("a b"), "{err}");
        }
    }
}
