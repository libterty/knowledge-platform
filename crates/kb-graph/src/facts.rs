//! What one Rust file holds that the linker needs. Nothing here depends on the path.

use std::num::NonZeroU32;

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Free,
    /// `impl Type { fn m() }`.
    Inherent,
    /// `impl Trait for Type { fn m() }`.
    TraitImpl,
    /// A method declared or given a default in `trait Tr { .. }`.
    TraitBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    /// Inside the file: `Type::method`, `inner::f`. Inline modules prefix it.
    pub qname: String,
    pub kind: DefKind,
    pub origin: Origin,
    pub lines: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The inline modules the declaration sits in.
    pub scope: Vec<String>,
    /// The function the declaration sits in; `None` at module level.
    pub fn_id: Option<usize>,
    /// A leading `::` is an empty first segment.
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub lines: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Callee {
    Path(Vec<String>),
    /// `x.name()`; `on_self` when the receiver is `self`.
    Member {
        on_self: bool,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub defs: Vec<Def>,
    pub uses: Vec<Use>,
    pub calls: Vec<Call>,
}
