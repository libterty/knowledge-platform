//! Facts of one Rust file. They depend on the bytes alone, never on the path or on other files:
//! that is what makes them cacheable by content. Resolution against the rest of the tree is
//! `link.rs`.
//!
//! Not followed: calls inside macro invocations (their arguments are token trees), calls of
//! tuple-struct and enum-variant constructors (a last segment that starts with a capital),
//! functions nested in function bodies (their calls count for the enclosing function).
//!
//! Local bindings shadow module items, see `bindings.rs`. Every name a function binds anywhere in
//! its body (`let`, parameters, closure parameters, `for`, `match` and `if let` patterns, nested
//! `fn`, `const` and `static`, every identifier in a macro call) makes a single-segment call of
//! that name unknown; local types, generics and block-scoped imports also hide longer paths; a
//! glob import in a function hides every path in it. A `use` at the top level of a function body
//! binds only inside that function; a `use` in a block, a closure or a nested `fn` binds nothing
//! we follow. The initializer of a `const` or `static` is treated as a function body.

use crate::bindings::{Bindings, identifiers};
use crate::event::{dynamic_is_unknown, literal_name, role_of};
use crate::facts::{
    Call, Callee, DefKind, EventSite, FileFacts, Lines, Literal, Origin, Use, unraw,
};
use crate::parse::{Limits, ParseFailure, parse_rust};
use crate::use_tree::{expand_use, segments};
use std::collections::HashMap;
use std::num::NonZeroU32;
use tree_sitter::Node;

/// # Errors
/// A [`ParseFailure`] when the file has a syntax error, is too deep, or takes too long.
pub fn extract(source: &str, limits: &Limits) -> Result<FileFacts, ParseFailure> {
    let tree = parse_rust(source, limits)?;
    let mut walker = Walker {
        src: source.as_bytes(),
        facts: FileFacts::default(),
        ctxs: vec![Ctx::default()],
        bindings: Bindings::default(),
        next_fn: 0,
        caller_ids: HashMap::new(),
    };
    let mut stack = vec![(tree.root_node(), 0_usize, 0_usize)];
    while let Some((node, ctx, depth)) = stack.pop() {
        if depth > limits.max_depth {
            return Err(ParseFailure::TooDeep);
        }
        if let Some(inner) = walker.visit(node, ctx) {
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, inner, depth + 1)));
        }
    }
    Ok(walker.finish())
}

#[derive(Clone, Default)]
enum ImplKind {
    #[default]
    Outside,
    /// `impl Foo`, `impl Tr for Foo<T>`: a plain local type name; the origin says which kind.
    Named(String, Origin),
    /// Default methods of a trait: `Self` is whatever implements it.
    Trait(String),
    /// `impl Tr for other::X`, `impl<T> Tr for T`, `impl Tr for &X`: no name to qualify by.
    Opaque,
}

#[derive(Clone, Default)]
struct Ctx {
    scope: Vec<String>,
    impl_kind: ImplKind,
    caller: Option<String>,
    fn_id: Option<usize>,
    /// The body block of the function `fn_id` names; `None` for a const or static initializer.
    body: Option<usize>,
    /// Generic parameters of the enclosing items.
    generics: Vec<String>,
    /// Inside `mod m { .. }` written in a function body.
    local_mod: bool,
    /// Inside an item that carries `#[cfg(..)]` or `#[cfg_attr(..)]`.
    cfg: bool,
    /// Inside an inline module that has `#[path]`: its `mod x;` are not where we would look.
    path_mod: bool,
}

struct Walker<'s> {
    src: &'s [u8],
    facts: FileFacts,
    ctxs: Vec<Ctx>,
    bindings: Bindings,
    next_fn: usize,
    /// The index of each name in `facts.callers`.
    caller_ids: HashMap<String, usize>,
}

pub(super) fn line(row: usize) -> NonZeroU32 {
    u32::try_from(row.saturating_add(1))
        .ok()
        .and_then(NonZeroU32::new)
        .unwrap_or(NonZeroU32::MAX)
}

fn lines_of(node: Node) -> Lines {
    Lines {
        start: line(node.start_position().row),
        end: line(node.end_position().row),
    }
}

fn is_ident(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

impl Walker<'_> {
    /// Calls of a name the function binds itself are calls of that binding, not of a module item.
    fn finish(mut self) -> FileFacts {
        for call in &mut self.facts.calls {
            if let Callee::Path(segs) = &call.callee
                && self.bindings.shadows(call.fn_id, segs)
            {
                call.callee = Callee::Member {
                    name: segs.join("::"),
                };
            }
        }
        let bindings = &self.bindings;
        self.facts.events.retain(|event| match &event.call.callee {
            // Only a single name can be a local binding; a longer path starts at a module or a
            // crate. A glob or a macro in the function does not hide an event call.
            Callee::Path(segs) => match segs.as_slice() {
                [name] => !bindings.binds_local(event.call.fn_id, name),
                _ => true,
            },
            Callee::Member { .. } => true,
        });
        for used in &mut self.facts.uses {
            if used.fn_id.is_some() && self.bindings.shadows(used.fn_id, &used.path) {
                used.opaque = true;
            }
            if used.opaque {
                used.alias = None;
            }
        }
        self.facts
    }

    fn fn_key(&self, ctx: usize) -> Option<usize> {
        self.ctxs.get(ctx).and_then(|c| c.fn_id)
    }

    /// Pattern identifiers: values.
    fn bind(&mut self, node: Option<Node>, ctx: usize) {
        let key = self.fn_key(ctx);
        for name in node.map(|n| identifiers(n, self.src)).unwrap_or_default() {
            self.bindings.local(key, name);
        }
    }

    /// A type, module or other item declared inside a function hides path heads too.
    fn bind_item(&mut self, node: Node, ctx: usize) {
        if let (Some(name), true) = (self.field_text(node, "name"), self.fn_key(ctx).is_some()) {
            self.bindings.item(self.fn_key(ctx), name);
        }
    }

    fn text(&self, node: Node) -> &str {
        unraw(node.utf8_text(self.src).unwrap_or_default())
    }

    fn field_text(&self, node: Node, field: &str) -> Option<String> {
        node.child_by_field_name(field)
            .map(|n| self.text(n).to_owned())
    }

    /// The arguments of a macro are token trees: any identifier in them may bind or use a name,
    /// and outside a function the macro may define items in this scope.
    fn macro_call(&mut self, node: Node, ctx: usize) {
        self.include_literal(node, ctx);
        let key = self.fn_key(ctx);
        if key.is_none() {
            self.facts.macro_scopes.push(self.ctx(ctx).scope);
        }
        for name in identifiers(node, self.src) {
            self.bindings.both(key, name);
        }
        // A macro used as a statement may declare items or import names into the function.
        let as_statement = node
            .parent()
            .is_some_and(|p| matches!(p.kind(), "expression_statement" | "block"));
        if let (Some(id), true) = (key, as_statement) {
            self.bindings.glob(id);
        }
    }

    /// The index in `facts.callers` of the definition `ctx` is in, adding the name the first
    /// time; `None` outside any function. The name is kept once per file, not once per site.
    fn caller_id(&mut self, ctx: usize) -> Option<usize> {
        let name = self.ctxs.get(ctx)?.caller.as_deref()?;
        if let Some(&id) = self.caller_ids.get(name) {
            return Some(id);
        }
        let id = self.facts.callers.len();
        self.facts.callers.push(name.to_owned());
        self.caller_ids.insert(name.to_owned(), id);
        Some(id)
    }

    /// A whole plain string literal, which may name a contract. `include` marks the argument of
    /// `include_str!` or `include_bytes!`. Any other node gives nothing, and the attributes are
    /// never read for literals (`#[doc = ".."]`, `#[cfg(feature = "..")]` are text for the
    /// compiler, not names): the caller skips their children.
    fn literal(&mut self, node: Node, ctx: usize, include: bool) {
        if !matches!(node.kind(), "string_literal" | "raw_string_literal") {
            return;
        }
        let Some(text) = literal_name(node.utf8_text(self.src).unwrap_or_default()) else {
            return;
        };
        let caller = self.caller_id(ctx);
        self.facts.literals.push(Literal {
            text: text.to_owned(),
            caller,
            include,
            lines: lines_of(node),
        });
    }

    /// The only literal of an `include_str!` or `include_bytes!` is a path to a file. No other
    /// macro gives a literal: its arguments are token trees we do not read.
    fn include_literal(&mut self, node: Node, ctx: usize) {
        let named = node
            .child_by_field_name("macro")
            .map(|name| self.text(name).rsplit("::").next().unwrap_or_default());
        if !matches!(named, Some("include_str" | "include_bytes")) {
            return;
        }
        let mut cursor = node.walk();
        let Some(tokens) = node
            .children(&mut cursor)
            .find(|c| c.kind() == "token_tree")
        else {
            return;
        };
        let mut inner = tokens.walk();
        let mut args = tokens
            .named_children(&mut inner)
            .filter(|c| !matches!(c.kind(), "line_comment" | "block_comment"));
        if let (Some(only), None) = (args.next(), args.next()) {
            self.literal(only, ctx, true);
        }
    }

    /// The context the children are walked in, or `None` to skip them.
    fn visit(&mut self, node: Node, ctx: usize) -> Option<usize> {
        match node.kind() {
            "function_item" => Some(self.function(node, ctx)),
            "function_signature_item" => {
                if matches!(self.ctx(ctx).impl_kind, ImplKind::Trait(_)) {
                    self.define(node, ctx, DefKind::Function);
                }
                // In a function body this is an `extern` block item: it binds the name.
                self.bind_item(node, ctx);
                Some(ctx)
            }
            "impl_item" => Some(self.impl_block(node, ctx)),
            "trait_item" => {
                self.define(node, ctx, DefKind::Trait);
                self.bind_item(node, ctx);
                Some(self.impl_block(node, ctx))
            }
            "mod_item" => Some(self.module(node, ctx)),
            "struct_item" | "enum_item" | "union_item" | "type_item" => {
                self.define(node, ctx, DefKind::Type);
                self.bind_item(node, ctx);
                Some(ctx)
            }
            "let_declaration" | "let_condition" | "for_expression" | "parameter" | "match_arm" => {
                self.bind(node.child_by_field_name("pattern"), ctx);
                Some(ctx)
            }
            "closure_parameters" => {
                self.bind(Some(node), ctx);
                Some(ctx)
            }
            "const_item" | "static_item" => Some(self.constant(node, ctx)),
            "use_declaration" => {
                self.uses(node, ctx);
                None
            }
            "call_expression" => {
                self.call(node, ctx);
                Some(ctx)
            }
            "macro_invocation" => {
                self.macro_call(node, ctx);
                None
            }
            // A `macro_rules!` body is a template: its literals are never in code that runs.
            "macro_definition" => None,
            "attribute_item" | "inner_attribute_item" | "string_literal" | "raw_string_literal" => {
                self.literal(node, ctx, false);
                None
            }
            _ => Some(ctx),
        }
    }

    fn ctx(&self, at: usize) -> Ctx {
        self.ctxs.get(at).cloned().unwrap_or_default()
    }

    fn push(&mut self, ctx: Ctx) -> usize {
        self.ctxs.push(ctx);
        self.ctxs.len() - 1
    }

    fn call(&mut self, node: Node, ctx: usize) {
        let Some(callee) = node
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        else {
            return;
        };
        // Only the fields a call keeps are copied: the caller's name is kept once per file, not
        // copied per call (a long name with many calls would cost their product).
        let (scope, fn_id, impl_type, local_mod) = self.ctxs.get(ctx).map_or_else(
            || (Vec::new(), None, None, false),
            |here| {
                let impl_type = match &here.impl_kind {
                    ImplKind::Named(ty, _) => Some(ty.clone()),
                    _ => None,
                };
                (here.scope.clone(), here.fn_id, impl_type, here.local_mod)
            },
        );
        let callee = match callee {
            Callee::Path(segs) if local_mod => Callee::Member {
                name: segs.join("::"),
            },
            other => other,
        };
        let call = Call {
            scope,
            fn_id,
            impl_type,
            caller: self.caller_id(ctx),
            callee,
            lines: lines_of(node),
        };
        self.event_site(node, &call);
        self.facts.calls.push(call);
    }

    /// A call of a name in the event lists. A macro never gets here: its arguments are not walked.
    fn event_site(&mut self, node: Node, call: &Call) {
        let last = match &call.callee {
            Callee::Path(segs) => segs.last(),
            Callee::Member { name } => Some(name),
        };
        let Some((last, role)) = last.and_then(|name| Some((name, role_of(name)?))) else {
            return;
        };
        let mut cursor = node.walk();
        let first = node.child_by_field_name("arguments").and_then(|args| {
            args.named_children(&mut cursor)
                .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
        });
        // No argument names no event.
        let Some(first) = first else {
            return;
        };
        let name = matches!(first.kind(), "string_literal" | "raw_string_literal")
            .then(|| literal_name(first.utf8_text(self.src).unwrap_or_default()))
            .flatten()
            .map(str::to_owned);
        if name.is_none() && !dynamic_is_unknown(last) {
            return;
        }
        self.facts.events.push(EventSite {
            role,
            call: call.clone(),
            name,
        });
    }

    fn callee(&self, func: Node) -> Option<Callee> {
        match func.kind() {
            "generic_function" => self.callee(func.child_by_field_name("function")?),
            "field_expression" => Some(Callee::Member {
                name: self.field_text(func, "field")?,
            }),
            "identifier" | "scoped_identifier" => self.path_callee(self.text(func)),
            _ => None,
        }
    }

    fn path_callee(&self, text: &str) -> Option<Callee> {
        let segs = segments(text);
        let last = segs.last()?;
        if last.starts_with(char::is_uppercase) {
            return None;
        }
        let plain = segs
            .iter()
            .enumerate()
            .all(|(i, s)| (i == 0 && s.is_empty()) || is_ident(s));
        if plain {
            Some(Callee::Path(segs))
        } else {
            // `<T as Trait>::f` and the like: only the name is known.
            is_ident(last).then(|| Callee::Member { name: last.clone() })
        }
    }

    fn uses(&mut self, node: Node, ctx: usize) {
        let here = self.ctx(ctx);
        let cfg = here.cfg || has_cfg_attribute(node, self.src);
        let at_top = here.fn_id.is_some() && node.parent().map(|p| p.id()) == here.body;
        for (path, alias, at) in expand_use(node, self.src) {
            if let (Some(id), "use_wildcard") = (here.fn_id, at.kind()) {
                self.bindings.glob(id);
            }
            // Inside a function, only a `use` at the top of its body binds a name we follow.
            let follow = here.fn_id.is_none() || at_top;
            if let (false, Some(name)) = (follow, &alias) {
                self.bindings.both(here.fn_id, name.clone());
            }
            if let (true, Some(name)) = (cfg && follow, &alias) {
                // May or may not bind: hide the name from calls like a local binding.
                self.bindings.both(here.fn_id, name.clone());
            }
            self.facts.uses.push(Use {
                scope: here.scope.clone(),
                fn_id: here.fn_id,
                path,
                alias: alias.filter(|_| follow && !here.local_mod),
                opaque: here.local_mod,
                cfg,
                lines: lines_of(at),
            });
        }
    }
}

mod items;
use items::has_cfg_attribute;
#[cfg(test)]
mod tests;
