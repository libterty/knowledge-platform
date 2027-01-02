//! What one Rust file holds that the linker needs. Nothing here depends on the path.

use crate::event::is_valid_name;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// `r#match` is the name `match`.
#[must_use]
pub fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct Def {
    /// Inside the file: `Type::method`, `inner::f`. Inline modules prefix it.
    pub qname: String,
    pub kind: DefKind,
    pub origin: Origin,
    /// Under `#[cfg(..)]` or `#[cfg_attr(..)]` (its own, or an enclosing item's): it may not
    /// exist, or may be another item, in a given build. In a JavaScript or TypeScript file: its
    /// name is also assigned or bound to something else, so a call of the name may not reach it.
    pub cfg: bool,
    pub lines: Lines,
    /// First line of the item with the attributes and doc comments right above it.
    pub lead: NonZeroU32,
}

/// An `impl` block outside functions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImplSpan {
    /// From the first attribute or the `impl` keyword to the line of the opening brace.
    pub header: Lines,
    /// The whole block, attributes included.
    pub whole: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub enum Callee {
    Path(Vec<String>),
    /// A method call `x.name()`, or any call whose target we do not follow: only the text is
    /// known, and the claim is unknown.
    Member {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub scope: Vec<String>,
    pub fn_id: Option<usize>,
    /// The type of the enclosing `impl` when `Self` is that one local type; never for a trait.
    pub impl_type: Option<String>,
    /// The enclosing definition, as an index into [`FileFacts::callers`]; `None` outside any
    /// function. The name is kept once per definition, not once per call.
    pub caller: Option<usize>,
    pub callee: Callee,
    pub lines: Lines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum EventRole {
    Publish,
    Subscribe,
}

/// A call whose callee name is in one of the event lists (`event.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSite {
    pub role: EventRole,
    /// The call itself, so the linker can tell a call of a function of this crate from one of
    /// an event bus.
    pub call: Call,
    /// The first argument when it is a plain string literal that is a valid name; `None` when
    /// it is anything else.
    pub name: Option<String>,
}

/// A whole plain string literal (`event::literal_name`) that may name a contract: the linker
/// compares it with the paths, file names and `$id`s of the contract files of the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Literal {
    pub text: String,
    /// The enclosing definition, as an index into [`FileFacts::callers`]; `None` outside any
    /// function. The name is kept once per definition, not once per literal.
    pub caller: Option<usize>,
    /// The argument of `include_str!` or `include_bytes!`: a path relative to this file, not a
    /// name to compare.
    pub include: bool,
    pub lines: Lines,
}

/// A `$ref` string of a JSON Schema file, where it is a schema keyword (not inside `enum`,
/// `const`, `examples` or `default`, and not a property name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractRef {
    pub target: String,
    pub lines: Lines,
}

/// What a JSON file says about being a contract. Whether it is one also depends on its name
/// (`*.schema.json`), which is the linker's to know, not the facts'.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractFacts {
    /// The top level is an object with a string `$schema` or `$id`.
    pub marked: bool,
    /// The top-level `$id` without its fragment, when it is a valid name.
    pub id: Option<String>,
    pub refs: Vec<ContractRef>,
}

/// What an `import` declaration binds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ImportBinding {
    /// `import { name as local }`.
    Named { name: String, local: String },
    /// `import local from`.
    Default { local: String },
    /// `import * as local from`.
    Namespace { local: String },
    /// Binds nothing we follow: `import "x"`, `export .. from "x"`, `require("x")`, `import("x")`.
    Nothing,
}

/// A module the file reads, by the text of its specifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub spec: String,
    pub bound: ImportBinding,
    pub lines: Lines,
}

/// A name a file exports for a function or class it defines: `export function f`,
/// `export { f as g }`, `export default f`. Re-exports are not listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    /// `default` for the default export.
    pub name: String,
    /// The name of the definition in this file.
    pub local: String,
}

/// What a JavaScript or TypeScript file has besides the parts of [`FileFacts`] it shares with
/// Rust: its definitions are `defs`, its calls `calls`, and a test block `test_spans`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptFacts {
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub events: Vec<EventSite>,
    pub literals: Vec<Literal>,
    /// The distinct qualified names of the definitions that hold a call or a literal.
    pub callers: Vec<String>,
    /// Set for a JSON file, whose facts have nothing else: the language in the cache key says
    /// which parser made them.
    pub contract: Option<ContractFacts>,
    /// Set for a JavaScript or TypeScript file.
    pub script: Option<ScriptFacts>,
}

/// Bump when any type in this file changes shape. `cache.rs` puts it in every cache key and
/// entry, and a test pins a hash of this file's code so a change cannot go unnoticed.
pub const FACTS_SCHEMA: u32 = 7;

impl FileFacts {
    /// Whether facts read back from a cache could have come from parsing `source`: every line
    /// range is well formed and inside the file, and no count or string is longer than a parse
    /// of that many bytes could make. A cache entry is data derived from untrusted source and
    /// may have been replaced, so a value the parser could not have produced is refused.
    #[must_use]
    pub fn is_plausible_for(&self, source: &[u8]) -> bool {
        let last = u32::try_from(source.iter().filter(|b| **b == b'\n').count())
            .map_or(u32::MAX, |n| n.saturating_add(1));
        let ok = |lines: &Lines| lines.start <= lines.end && lines.end.get() <= last;
        let max_items = source.len().saturating_add(1);
        let max_text = source.len().saturating_mul(2).saturating_add(64);
        let short = |text: &String| text.len() <= max_text;
        let path = |parts: &Vec<String>| parts.len() <= max_items && parts.iter().all(short);
        let callers = self.callers.len();
        let call_ok = |c: &Call| {
            ok(&c.lines)
                && path(&c.scope)
                && c.impl_type.as_ref().is_none_or(short)
                && c.caller.is_none_or(|id| id < callers)
                && match &c.callee {
                    Callee::Path(parts) => path(parts),
                    Callee::Member { name } => short(name),
                }
        };
        self.macro_scopes.len() <= max_items
            && self.macro_scopes.iter().all(path)
            && self.defs.len() <= max_items
            && self
                .defs
                .iter()
                .all(|d| ok(&d.lines) && d.lead.get() <= last && short(&d.qname))
            && self.test_spans.len() <= max_items
            && self.test_spans.iter().all(ok)
            && self.impls.len() <= max_items
            && self.impls.iter().all(|i| ok(&i.header) && ok(&i.whole))
            && self.uses.len() <= max_items
            && self.uses.iter().all(|u| {
                ok(&u.lines)
                    && path(&u.scope)
                    && path(&u.path)
                    && u.alias.as_ref().is_none_or(short)
            })
            && self.calls.len() <= max_items
            && self.calls.iter().all(call_ok)
            && self.events.len() <= max_items
            && self
                .events
                .iter()
                .all(|e| call_ok(&e.call) && e.name.as_ref().is_none_or(|n| is_valid_name(n)))
            && self.contract_side_is_plausible(last, max_items, max_text)
    }

    /// The literals and the contract facts: same bounds as above. `last` is the last line of the
    /// source, `max_items` the most items and `max_text` the longest text it could hold.
    fn contract_side_is_plausible(&self, last: u32, max_items: usize, max_text: usize) -> bool {
        let ok = |lines: &Lines| lines.start <= lines.end && lines.end.get() <= last;
        self.literals.len() <= max_items
            && self.callers.len() <= max_items
            && self.callers.iter().all(|c| c.len() <= max_text)
            && self.literals.iter().all(|l| {
                ok(&l.lines)
                    && is_valid_name(&l.text)
                    && l.caller.is_none_or(|c| c < self.callers.len())
            })
            && self.contract.as_ref().is_none_or(|c| {
                c.refs.len() <= max_items
                    && c.refs
                        .iter()
                        .all(|r| ok(&r.lines) && is_valid_name(&r.target))
                    && c.id.as_ref().is_none_or(|id| is_valid_name(id))
            })
            && self
                .script
                .as_ref()
                .is_none_or(|s| s.is_plausible(last, max_items, max_text))
    }
}

impl ScriptFacts {
    /// Same bounds as [`FileFacts::is_plausible_for`]: `last` is the last line of the source,
    /// `max_items` the most items and `max_text` the longest text it could hold.
    fn is_plausible(&self, last: u32, max_items: usize, max_text: usize) -> bool {
        let ok = |lines: &Lines| lines.start <= lines.end && lines.end.get() <= last;
        let short = |text: &String| text.len() <= max_text;
        self.imports.len() <= max_items
            && self.imports.iter().all(|i| {
                ok(&i.lines)
                    && short(&i.spec)
                    && match &i.bound {
                        ImportBinding::Named { name, local } => short(name) && short(local),
                        ImportBinding::Default { local } | ImportBinding::Namespace { local } => {
                            short(local)
                        }
                        ImportBinding::Nothing => true,
                    }
            })
            && self.exports.len() <= max_items
            && self
                .exports
                .iter()
                .all(|e| short(&e.name) && short(&e.local))
    }
}
