//! The four deterministic gates. Each is a hard pass or fail: there is no threshold file.
//!
//! A failure names the gate and where in which run it happened (`runs[1].findings[0]`), and nothing
//! from the content. A message must never repeat the text that made the gate fail.

use std::fmt;

pub mod denied_missing;
pub mod frozen;
pub mod future;
pub mod unauthorized;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Unauthorized,
    Future,
    Frozen,
    DeniedMissing,
}

impl fmt::Display for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "unauthorized",
            Self::Future => "future",
            Self::Frozen => "frozen",
            Self::DeniedMissing => "denied_missing",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub gate: Gate,
    /// Position only, such as `runs[1].findings[0]` or `runs[0].outward_draft`.
    pub location: String,
}

impl Violation {
    pub fn new(gate: Gate, location: impl Into<String>) -> Self {
        Self {
            gate,
            location: location.into(),
        }
    }

    /// The run index and the rest of the location of `runs[1].findings[0]`: `(1, "findings[0]")`.
    pub fn in_run(&self) -> Option<(usize, &str)> {
        let rest = self.location.strip_prefix("runs[")?;
        let (index, within) = rest.split_once("].")?;
        Some((index.parse().ok()?, within))
    }

    /// One line for the command line: case id, gate name, location.
    pub fn line(&self, case_id: &str) -> String {
        format!("{case_id}: {}: {}", self.gate, self.location)
    }
}
