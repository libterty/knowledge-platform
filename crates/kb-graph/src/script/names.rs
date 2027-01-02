//! Which names a scope binds, and what `finish` makes of calls once the whole file is known.

use super::{PendingEvent, Receiver, Walker};
use crate::facts::{Callee, DefKind, EventSite, FileFacts, ImportBinding, Origin};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Every identifier in a pattern (or in the parameters of a function). The defaults and
/// computed keys inside it are read too: a name that only looks bound hides a call, which is
/// the safe side.
fn identifiers<'a>(node: Node, src: &'a [u8]) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) {
            if let Ok(text) = n.utf8_text(src) {
                found.push(text);
            }
        } else {
            let mut cursor = n.walk();
            stack.extend(n.children(&mut cursor));
        }
    }
    found
}

/// The module-level names a call can meet, counted.
struct Module {
    /// Functions defined at the top of the file, by name.
    functions: HashMap<String, usize>,
    /// Names bound by an import.
    imports: HashMap<String, usize>,
    /// Names bound by `import * as`.
    namespaces: Vec<String>,
    /// Names bound by an import of a relative specifier: a file of the tree, not a package.
    from_tree: HashSet<String>,
}

impl Module {
    fn of(facts: &FileFacts) -> Self {
        let mut functions: HashMap<String, usize> = HashMap::new();
        for def in &facts.defs {
            if def.kind == DefKind::Function && def.origin == Origin::Free {
                *functions.entry(def.qname.clone()).or_default() += 1;
            }
        }
        let mut imports: HashMap<String, usize> = HashMap::new();
        let mut namespaces = Vec::new();
        let mut from_tree = HashSet::new();
        for import in facts.script.iter().flat_map(|s| &s.imports) {
            let local = match &import.bound {
                ImportBinding::Named { local, .. } | ImportBinding::Default { local } => local,
                ImportBinding::Namespace { local } => {
                    namespaces.push(local.clone());
                    local
                }
                ImportBinding::Nothing => continue,
            };
            *imports.entry(local.clone()).or_default() += 1;
            if import.spec.starts_with("./") || import.spec.starts_with("../") {
                from_tree.insert(local.clone());
            }
        }
        Self {
            functions,
            imports,
            namespaces,
            from_tree,
        }
    }

    fn binds(&self, name: &str) -> bool {
        self.functions.contains_key(name) || self.imports.contains_key(name)
    }

    fn count(&self, name: &str) -> usize {
        self.functions.get(name).copied().unwrap_or(0)
            + self.imports.get(name).copied().unwrap_or(0)
    }
}

impl Walker<'_> {
    pub(super) fn bind_in(&mut self, scope: usize, node: Option<Node>) {
        let Some(node) = node else {
            return;
        };
        let names: Vec<String> = identifiers(node, self.src)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if let Some(found) = self.scopes.get_mut(scope) {
            found.names.extend(names);
        }
    }

    /// The names in `node` are bound in the function `ctx` is in, not in a `catch` or `for`
    /// inside it: a `var` or a function there is the function's.
    pub(super) fn bind(&mut self, node: Option<Node>, ctx: usize) {
        let mut scope = self.ctx(ctx).scope;
        while let Some(found) = self.scopes.get(scope).filter(|s| s.block) {
            scope = found.parent;
        }
        self.bind_in(scope, node);
    }

    /// An assignment binds nothing new, but it changes what the name is for every reader: the
    /// name is hidden in its own scope and marked for the whole file.
    pub(super) fn assign(&mut self, target: Option<Node>, ctx: usize) {
        // `(f) = g` and `(f)++` assign `f` too.
        let mut target = target;
        while let Some(inner) = target
            .filter(|t| matches!(t.kind(), "parenthesized_expression" | "non_null_expression"))
        {
            target = inner.named_child(0);
        }
        let Some(target) = target
            .filter(|t| matches!(t.kind(), "identifier" | "object_pattern" | "array_pattern"))
        else {
            return;
        };
        self.assigned
            .extend(identifiers(target, self.src).into_iter().map(str::to_owned));
        self.bind(Some(target), ctx);
    }

    /// Whether `scope` or one around it binds `name`.
    fn shadowed(&self, scope: usize, name: &str) -> bool {
        let mut at = scope;
        loop {
            let Some(found) = self.scopes.get(at) else {
                return false;
            };
            if found.names.contains(name) {
                return true;
            }
            if at == 0 {
                return false;
            }
            at = found.parent;
        }
    }

    /// A module-level name that is bound exactly once and never rebound or assigned.
    fn stable(&self, module: &Module, name: &str) -> bool {
        module.count(name) == 1 && !self.assigned.contains(name) && !self.shadowed(0, name)
    }

    /// The callee a claim can rely on: a name something rebinds, or a name bound more than once
    /// at module level, is only a name; `ns.f` needs `ns` to be a namespace import.
    fn settle(&self, callee: Callee, scope: usize, module: &Module) -> Callee {
        match callee {
            Callee::Path(segs) => match segs.as_slice() {
                [name]
                    if self.shadowed(scope, name)
                        || (module.binds(name) && !self.stable(module, name)) =>
                {
                    Callee::Member { name: name.clone() }
                }
                [_] => Callee::Path(segs),
                [head, _]
                    if module.namespaces.contains(head)
                        && !self.shadowed(scope, head)
                        && self.stable(module, head) =>
                {
                    Callee::Path(segs)
                }
                [_, name] => Callee::Member { name: name.clone() },
                _ => Callee::Member {
                    name: segs.last().cloned().unwrap_or_default(),
                },
            },
            member => member,
        }
    }

    /// Whether a built-in event call is the `message` of a bus of ours. Every other built-in name
    /// (`error`, `close`, ..) is also what a pool, a client or a server that a file of the tree
    /// exports emits, so it is never an event; `message` is the name a real cross-language event
    /// is given, and only on a bus: no receiver at all, or a name imported once from a file of
    /// the tree and never rebound. Streams, sockets, `process` and child processes are
    /// parameters, locals and globals.
    fn is_bus_message(&self, event: &PendingEvent, scope: usize, module: &Module) -> bool {
        event.name.as_deref() == Some("message")
            && self.bus_receiver(&event.receiver, scope, module)
    }

    fn bus_receiver(&self, receiver: &Receiver, scope: usize, module: &Module) -> bool {
        match receiver {
            Receiver::Bare => true,
            Receiver::Other => false,
            Receiver::Name(name) => {
                module.from_tree.contains(name)
                    && !self.shadowed(scope, name)
                    && self.stable(module, name)
            }
        }
    }

    pub(super) fn finish(mut self) -> FileFacts {
        self.facts.script = Some(std::mem::take(&mut self.script));
        let module = Module::of(&self.facts);
        let calls = std::mem::take(&mut self.facts.calls);
        let scopes = std::mem::take(&mut self.call_scopes);
        for (at, (mut call, scope)) in calls.into_iter().zip(scopes).enumerate() {
            // Like in Rust, a bare call of a name the code binds itself is no event call.
            let bound_here = matches!(&call.callee, Callee::Path(s) if matches!(s.as_slice(), [n] if self.shadowed(scope, n)));
            call.callee = self.settle(call.callee, scope, &module);
            let event = self
                .events
                .remove(&at)
                .filter(|e| !e.builtin || self.is_bus_message(e, scope, &module));
            if let (Some(event), false) = (event, bound_here) {
                self.facts.events.push(EventSite {
                    role: event.role,
                    call: call.clone(),
                    name: event.name,
                });
            }
            self.facts.calls.push(call);
        }
        let mut defs = std::mem::take(&mut self.facts.defs);
        for def in &mut defs {
            let function = def.kind == DefKind::Function && def.origin == Origin::Free;
            def.cfg = function && !self.stable(&module, &def.qname);
        }
        self.facts.defs = defs;
        self.facts
    }
}
