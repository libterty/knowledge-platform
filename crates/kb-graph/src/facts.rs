//! What one Rust file holds that the linker needs. Nothing here depends on the path.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// `r#match` is the name `match`.
#[must_use]
pub fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefKind {
    /// A function or a method: the only kind a call can resolve to.
    Function,
    /// A struct or an enum.
    Type,
    Trait,
    /// `mod x { .. }`.
    Module,
    /// `mod x;`: the module is in another file.
    ModuleDecl,
    /// `#[path = ".."] mod x;`: the file is not the conventional one, and we do not follow it.
    PathModule,
}

/// Where a definition sits. Only free functions and inherent methods can be the target of a
/// call: a trait's methods are reached through dispatch the tree does not fully show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Free,
    /// `impl Type { fn m() }`.
    Inherent,
    /// `impl Trait for Type { fn m() }`.
    TraitImpl,
    /// A method declared or given a default in `trait Tr { .. }`.
    TraitBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Def {
    /// Inside the file: `Type::method`, `inner::f`. Inline modules prefix it.
    pub qname: String,
    pub kind: DefKind,
    pub origin: Origin,
    /// Under `#[cfg(..)]` or `#[cfg_attr(..)]` (its own, or an enclosing item's): it may not
    /// exist, or may be another item, in a given build.
    pub cfg: bool,
    pub lines: Lines,
    /// First line of the item with the attributes and doc comments right above it.
    pub lead: NonZeroU32,
}

/// An `impl` block outside functions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplSpan {
    /// From the first attribute or the `impl` keyword to the line of the opening brace.
    pub header: Lines,
    /// The whole block, attributes included.
    pub whole: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Use {
    /// The inline modules the declaration sits in.
    pub scope: Vec<String>,
    /// The function the declaration sits in; `None` at module level.
    pub fn_id: Option<usize>,
    /// A leading `::` is an empty first segment.
    pub path: Vec<String>,
    pub alias: Option<String>,
    /// Not followed: inside a function-local module, or the path may name something the
    /// function binds itself. The import is unknown and binds no alias.
    pub opaque: bool,
    /// Under `#[cfg(..)]` or `#[cfg_attr(..)]`: the name may be bound to something else, or not.
    pub cfg: bool,
    pub lines: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Callee {
    Path(Vec<String>),
    /// A method call `x.name()`, or any call whose target we do not follow: only the text is
    /// known, and the claim is unknown.
    Member {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub scope: Vec<String>,
    pub fn_id: Option<usize>,
    /// The type of the enclosing `impl` when `Self` is that one local type; never for a trait.
    pub impl_type: Option<String>,
    /// The enclosing definition; `None` outside any function.
    pub caller: Option<String>,
    pub callee: Callee,
    pub lines: Lines,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFacts {
    /// The inline module scope of each macro invocation outside a function: a macro may define
    /// items there.
    pub macro_scopes: Vec<Vec<String>>,
    pub defs: Vec<Def>,
    /// Lines of the items marked `#[test]` or `#[cfg(test)]` (an item, a module or an impl): code
    /// that only a test build runs.
    pub test_spans: Vec<Lines>,
    /// `impl` blocks outside functions: a change to a header changes every method in the block.
    pub impls: Vec<ImplSpan>,
    pub uses: Vec<Use>,
    pub calls: Vec<Call>,
}

impl FileFacts {
    /// Whether every line range is well formed. Facts read back from a cache are checked with
    /// this: a range the parser could not have made is a corrupt entry.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        let ok = |lines: &Lines| lines.start <= lines.end;
        self.defs.iter().all(|d| ok(&d.lines))
            && self.test_spans.iter().all(ok)
            && self.impls.iter().all(|i| ok(&i.header) && ok(&i.whole))
            && self.uses.iter().all(|u| ok(&u.lines))
            && self.calls.iter().all(|c| ok(&c.lines))
    }
}
