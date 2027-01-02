//! Guarded parsing, borrowed in spirit from repo-context-review's `callgraph.rs`: a time limit,
//! a tree with a syntax error is refused, and a panic becomes a failure of that one file.

use std::ops::ControlFlow;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};
use tree_sitter::{ParseOptions, ParseState, Parser, Tree};

pub const PARSE_TIMEOUT: Duration = Duration::from_secs(2);
pub const MAX_AST_DEPTH: usize = 512;

/// Bounds on one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub parse_timeout: Duration,
    /// Deepest syntax tree that is walked.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            parse_timeout: PARSE_TIMEOUT,
            max_depth: MAX_AST_DEPTH,
        }
    }
}

/// Why a file gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseFailure {
    NotUtf8,
    Syntax,
    TooDeep,
    Timeout,
    /// A JSON file that is not one valid JSON document (or nests deeper than JSON parsers allow).
    InvalidJson,
    Panic,
    /// The path appears twice in the tree.
    DuplicatePath,
}

impl ParseFailure {
    /// A stable word for reports. It never carries file content.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotUtf8 => "not_utf8",
            Self::Syntax => "syntax",
            Self::TooDeep => "too_deep",
            Self::Timeout => "timeout",
            Self::InvalidJson => "invalid_json",
            Self::Panic => "panic",
            Self::DuplicatePath => "duplicate_path",
        }
    }
}

/// Runs `work`; a panic becomes [`ParseFailure::Panic`]. The main defence is code that cannot
/// panic (clippy denies unwrap, expect, indexing and panic!), this catches what remains.
pub fn guarded<T>(work: impl FnOnce() -> Result<T, ParseFailure>) -> Result<T, ParseFailure> {
    std::panic::catch_unwind(AssertUnwindSafe(work)).unwrap_or(Err(ParseFailure::Panic))
}

/// Parses Rust `source`, see [`parse_with`].
pub fn parse_rust(source: &str, limits: &Limits) -> Result<Tree, ParseFailure> {
    parse_with(source, &tree_sitter_rust::LANGUAGE.into(), limits)
}

/// Parses `source` with `grammar`, giving up after `limits.parse_timeout`. A tree with a syntax
/// error is a failure: it has no reliable edges.
pub fn parse_with(
    source: &str,
    grammar: &tree_sitter::Language,
    limits: &Limits,
) -> Result<Tree, ParseFailure> {
    // The parser reads offsets as u32.
    if u32::try_from(source.len()).is_err() {
        return Err(ParseFailure::Syntax);
    }
    let mut parser = Parser::new();
    parser
        .set_language(grammar)
        .map_err(|_| ParseFailure::Syntax)?;
    let bytes = source.as_bytes();
    let started = Instant::now();
    let mut progress = |_: &ParseState| {
        if started.elapsed() > limits.parse_timeout {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser
        .parse_with_options(
            &mut |offset, _| bytes.get(offset..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        )
        .ok_or(ParseFailure::Timeout)?;
    if tree.root_node().has_error() {
        return Err(ParseFailure::Syntax);
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_a_failure_of_the_file() {
        let result: Result<(), _> = guarded(|| panic!("boom"));
        assert_eq!(result, Err(ParseFailure::Panic));
    }

    #[test]
    fn a_result_passes_through() {
        assert_eq!(guarded(|| Ok(3)), Ok(3));
        assert_eq!(
            guarded::<()>(|| Err(ParseFailure::Syntax)),
            Err(ParseFailure::Syntax)
        );
    }

    #[test]
    fn valid_code_parses_and_a_syntax_error_does_not() {
        assert!(parse_rust("fn a() {}", &Limits::default()).is_ok());
        assert_eq!(
            parse_rust("fn a( {", &Limits::default()).err(),
            Some(ParseFailure::Syntax)
        );
    }
}
