//! Names a function binds that can hide a module item, collected while walking one file.
//!
//! The rule is blanket and order-blind: a name bound anywhere in a function hides the module item
//! of that name everywhere in that function. Values hide single-segment calls (`f()`); types,
//! generics and block-scoped imports also hide the first segment of a longer path (`T::f()`);
//! a glob import inside a function hides every path in it.

use crate::facts::unraw;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

type Names = BTreeMap<Option<usize>, BTreeSet<String>>;

#[derive(Default)]
pub struct Bindings {
    values: Names,
    types: Names,
    /// Names a `let`, parameter, closure parameter, pattern or nested item binds, not the names
    /// a macro merely mentions.
    locals: Names,
    globs: BTreeSet<usize>,
}

/// Every identifier below `node` (patterns, macro token trees). More than the bound names when
/// a pattern names a path, which only makes the result more cautious.
pub fn identifiers(node: Node, src: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "identifier" | "shorthand_field_identifier") {
            found.push(unraw(n.utf8_text(src).unwrap_or_default()).to_owned());
        } else {
            let mut cursor = n.walk();
            stack.extend(n.children(&mut cursor));
        }
    }
    found
}

impl Bindings {
    pub fn value(&mut self, key: Option<usize>, name: String) {
        self.values.entry(key).or_default().insert(name);
    }

    /// A name bound by a pattern: it also counts as a real local binding.
    pub fn local(&mut self, key: Option<usize>, name: String) {
        self.locals.entry(key).or_default().insert(name.clone());
        self.value(key, name);
    }

    /// A type or function declared inside a function: a real local binding of both kinds.
    pub fn item(&mut self, key: Option<usize>, name: String) {
        self.locals.entry(key).or_default().insert(name.clone());
        self.both(key, name);
    }

    /// Whether function `fn_id` itself binds `name` (not a glob, and not a name only a macro
    /// mentions): the single-segment callee `name` is then that binding, not a module item.
    pub fn binds_local(&self, fn_id: Option<usize>, name: &str) -> bool {
        self.locals
            .get(&fn_id)
            .is_some_and(|set| set.contains(name))
    }

    pub fn ty(&mut self, key: Option<usize>, name: String) {
        self.types.entry(key).or_default().insert(name);
    }

    pub fn both(&mut self, key: Option<usize>, name: String) {
        self.value(key, name.clone());
        self.ty(key, name);
    }

    pub fn glob(&mut self, fn_id: usize) {
        self.globs.insert(fn_id);
    }

    /// Whether the path `segs`, written in function `fn_id`, may name something the function
    /// binds itself.
    pub fn shadows(&self, fn_id: Option<usize>, segs: &[String]) -> bool {
        if fn_id.is_some_and(|id| self.globs.contains(&id)) {
            return true;
        }
        let names = if segs.len() == 1 {
            &self.values
        } else {
            &self.types
        };
        let head = segs.first();
        head.zip(names.get(&fn_id))
            .is_some_and(|(h, set)| set.contains(h))
    }
}
