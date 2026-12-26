//! One error shape for the command line: where it happened and why, nothing else.

use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    location: String,
    reason: String,
}

impl Error {
    pub fn new(location: impl fmt::Display, reason: impl fmt::Display) -> Self {
        Self {
            location: location.to_string(),
            reason: reason.to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location, self.reason)
    }
}

impl std::error::Error for Error {}
