//! Traces a change to what depends on it: from the lines a diff changed, to the symbols they
//! sit in, to the code that calls or imports those symbols, hop by hop, with the location of
//! each hop. A pure function of two [`Build`]s and the changed lines; no git, no I/O.
//!
//! - Changed symbols: the `defines` spans that hold a changed line of their own. A symbol that
//!   exists at head is traced in the head build (its consumers as they are after the change); a
//!   symbol that only exists at base (deleted, renamed, moved, or in a deleted file) is traced in
//!   the base build, because its consumers are gone from head or now point nowhere.
//! - Consumers: incoming resolved `calls` edges, followed up to `max_depth` hops. Each hop is an
//!   edge with its call site (path, lines, revision) and its detection method. `touched_by_diff`
//!   marks a call site on a changed line, so the reader can tell a consumer the diff also edited
//!   from one it left alone.
//! - Tests: a hop whose call site is under a `tests` or `__tests__` directory, in a file called
//!   `tests.rs` or named `x.test.ts` or `x.spec.js`, inside a `#[test]` or `#[cfg(test)]` item, or
//!   inside a `describe`, `it` or `test` block at the top of a script goes to `tests` instead of `consumers`. It is still
//!   followed, so a helper used by tests shows the tests behind it.
//! - Files: incoming resolved `imports` of a changed file's module, followed the same way. An
//!   import names a file, not an item, so a hop here says "depends on this file", not "uses the
//!   changed symbol".
//! - Unknown: an unresolved call whose target name ends in a changed symbol's name is listed in
//!   `possible` with resolution `unknown`. It is never promoted, never followed, and a hit does
//!   not mean the call reaches the symbol. A dynamic call that names nothing (a closure, a trait
//!   object) is invisible: no edge, so the absence of a consumer is not proof of none.
//! - Gaps: a changed file that has no claims on a side (parse error, too large, too many claims)
//!   is listed in `unanalyzed` with the reason, as are the paths the caller passes in.
//!
//! - Events: a changed symbol that publishes an event lists the symbols that subscribe to the
//!   same event as consumers, and one that subscribes lists the publishers, each with resolution
//!   `inferred` (an event name is a string literal found by text, see `event.rs`). They are
//!   one hop, not followed further, and a symbol never lists itself. A `publishes` or
//!   `subscribes` call whose name is not a literal is unknown: it is listed in `possible` for
//!   every changed symbol that has an event edge of the other side, since it may be the same
//!   event.
//!
//! - Contracts: a changed contract file (any changed line) lists the symbols and files whose code
//!   names it, and the contracts whose `$ref` reaches it, as consumers (`changed_contracts`); a
//!   changed symbol lists the contracts it names (`contracts`), including the ones it named at
//!   base. Each hop is an inferred `references` edge, one hop, not followed further. A JSON file
//!   that is not a contract is not traced and is no gap.
//!
//! Only Rust, JavaScript and TypeScript files and contract files are traced. Limits: `max_depth` hops, and `max_hops` hops
//! in all (consumers, tests, importers, contracts and possible consumers together); past either
//! the output says so (`depth_limited`, `truncated`). Output is sorted, so one input gives one
//! document.

mod run;
mod view;
mod walk;

use crate::Build;
use crate::diff::FileChange;
use kb_contract::NodeRef;
use serde::Serialize;
use std::collections::BTreeMap;

pub use run::trace;

pub const TRACE_FORMAT: &str = "kb-graph-trace/v1";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Node {
    pub kind: String,
    pub id: String,
}

impl Node {
    fn of(node: &NodeRef) -> Self {
        Self {
            kind: node.kind.as_str().to_owned(),
            id: node.id.as_str().to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Base,
    Head,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Added,
    Modified,
    /// Only in the base revision.
    Removed,
}

/// One edge of the trace: `consumer` uses `consumes`, at this call site.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Hop {
    /// 1 is a direct consumer of the changed symbol or file.
    pub depth: u32,
    pub consumer: Node,
    pub consumes: Node,
    pub relation: String,
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub revision: String,
    pub method: Option<String>,
    /// `resolved`, or `inferred` for a hop over an event (a `publishes` or `subscribes` edge
    /// found by the text of a call). An unknown edge is never a hop.
    pub resolution: &'static str,
    /// The call site is on a line the diff changed.
    pub touched_by_diff: bool,
}

/// A call that may reach the changed symbol by name. Not a hop.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Possible {
    pub from: Node,
    /// What the call names, as written (`charge`, `billing::charge`).
    pub target: String,
    pub relation: String,
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub revision: String,
    pub method: Option<String>,
    /// Always `unknown`.
    pub resolution: &'static str,
    pub test: bool,
    pub touched_by_diff: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedSymbol {
    /// `<path>::<qualified name>`, the node id in claims.
    pub symbol: String,
    pub name: String,
    pub path: String,
    pub change: Change,
    /// The build the consumers come from: `head`, or `base` for a removed symbol.
    pub traced_in: Side,
    pub revision: String,
    pub line_start: u32,
    pub line_end: u32,
    pub consumers: Vec<Hop>,
    pub tests: Vec<Hop>,
    /// The contracts this symbol names by a string (a `references` edge, inferred), as at head,
    /// plus the ones it named at base. Each hop has the symbol as `consumer` and the contract as
    /// `consumes`.
    pub contracts: Vec<Hop>,
    pub possible: Vec<Possible>,
    /// Some hop at `max_depth` has consumers that were not followed.
    pub depth_limited: bool,
    /// The `max_hops` budget ran out while tracing this symbol.
    pub truncated: bool,
}

/// A contract file with a changed line. Its consumers are one hop of inferred `references`
/// edges: the Rust symbols (or files) whose code names it, and the contracts whose `$ref` reaches
/// it. The hop is not followed further.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedContract {
    /// The contract is the `file` node of this path in claims.
    pub path: String,
    pub change: Change,
    /// The build the consumers come from: `head`, or `base` for a contract that is gone.
    pub traced_in: Side,
    pub revision: String,
    pub consumers: Vec<Hop>,
    pub tests: Vec<Hop>,
    /// The `max_hops` budget ran out while tracing this contract.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub change: Change,
    pub traced_in: Side,
    pub revision: String,
    /// The changed `mod x;` declaration that named this file, when the file itself is not in the
    /// diff.
    pub declared_by: Option<String>,
    /// Changed lines that are inside no definition (a `use`, a `const`, a `static`, a macro, a
    /// comment). The trace follows none of them, so a file with an entry here has an impact it
    /// did not trace.
    pub unattributed: Vec<Unattributed>,
    pub importers: Vec<Hop>,
    pub contracts: Vec<Hop>,
    pub tests: Vec<Hop>,
    pub depth_limited: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Unattributed {
    pub side: Side,
    pub line_start: u32,
    pub line_end: u32,
}

/// The most hops from a change to a consumer that a trace follows, whatever the caller asks.
pub const MAX_DEPTH: u32 = 64;

/// Something the trace could not look at, so a missing consumer there is unknown.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Gap {
    pub path: String,
    /// `None` when the gap is not about one revision (a file type that is not built).
    pub side: Option<Side>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Trace {
    pub format: &'static str,
    pub base: String,
    pub head: String,
    pub max_depth: u32,
    pub max_hops: usize,
    pub changed_symbols: Vec<ChangedSymbol>,
    pub changed_files: Vec<ChangedFile>,
    pub changed_contracts: Vec<ChangedContract>,
    pub unanalyzed: Vec<Gap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceConfig {
    pub max_depth: u32,
    pub max_hops: usize,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_hops: 1000,
        }
    }
}

pub struct TraceInput<'a> {
    pub base: &'a Build,
    pub head: &'a Build,
    /// The changed Rust files with their changed lines, see [`crate::changes_between`].
    pub changes: &'a BTreeMap<String, FileChange>,
    /// Gaps the caller found (changed files of another language, files it could not read).
    pub gaps: Vec<Gap>,
}

/// What a walk found.
#[derive(Default)]
struct Walked {
    consumers: Vec<Hop>,
    tests: Vec<Hop>,
    depth_limited: bool,
    truncated: bool,
}

struct Budget(usize);

impl Budget {
    /// Spends one hop; `false` when none is left.
    fn take(&mut self) -> bool {
        match self.0.checked_sub(1) {
            Some(left) => {
                self.0 = left;
                true
            }
            None => false,
        }
    }
}
