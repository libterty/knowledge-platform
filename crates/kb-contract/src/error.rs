//! The one error type for reading and validating contract data.

use std::fmt;

/// Why a document is not a valid v1 contract record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractError {
    /// The document has no `schema` field. A missing tag is never read as v1.
    MissingSchema,
    /// The `schema` value is not `<kind>/v<major>`.
    MalformedTag(String),
    /// The kind is right but this crate does not read that major version.
    UnsupportedMajor { kind: String, major: u32 },
    /// The `schema` names another kind of record than the one requested.
    WrongKind { expected: String, found: String },
    /// A field has a wrong type, a missing value, or a value outside its rule.
    Invalid(String),
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSchema => f.write_str("missing `schema` field"),
            Self::MalformedTag(tag) => {
                write!(f, "malformed schema tag {tag:?}, expected <kind>/v<major>")
            }
            Self::UnsupportedMajor { kind, major } => {
                write!(f, "unsupported major version {major} of {kind}")
            }
            Self::WrongKind { expected, found } => {
                write!(f, "expected a {expected} record, found {found}")
            }
            Self::Invalid(reason) => write!(f, "invalid value: {reason}"),
        }
    }
}

impl std::error::Error for ContractError {}
