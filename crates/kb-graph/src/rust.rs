//! Facts of one Rust file. They depend on the bytes alone, never on the path or on other files:
//! that is what makes them cacheable by content. Resolution against the rest of the tree is
//! `link.rs`.
//!
//! Not followed: calls inside macro invocations (their arguments are token trees), calls of
//! tuple-struct and enum-variant constructors (a last segment that starts with a capital),
//! functions nested in function bodies (their calls count for the enclosing function).
//!
//! Local bindings shadow module items. Every name a function binds anywhere in its body (`let`,
//! parameters, closure parameters, `for`, `match` and `if let` patterns, nested `fn`, `const`
//! and `static`) makes a single-segment call of that name unknown, wherever the binding sits
//! in the body. A function-local `use` binds only inside that function.

use crate::facts::{Call, Callee, Def, DefKind, FileFacts, Lines, Use};
use crate::parse::{Limits, ParseFailure, parse_rust};
use crate::use_tree::{expand_use, segments};
use std::collections::{BTreeMap, BTreeSet};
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
        locals: BTreeMap::new(),
        next_fn: 0,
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
    /// `impl Foo`, `impl Tr for Foo<T>`: a plain local type name.
    Named(String),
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
}

struct Walker<'s> {
    src: &'s [u8],
    facts: FileFacts,
    ctxs: Vec<Ctx>,
    /// Names bound per function (`None`: code outside any function).
    locals: BTreeMap<Option<usize>, BTreeSet<String>>,
    next_fn: usize,
}

fn line(row: usize) -> NonZeroU32 {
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
            let Callee::Path(segs) = &call.callee else {
                continue;
            };
            let [name] = segs.as_slice() else {
                continue;
            };
            let shadowed = self
                .locals
                .get(&call.fn_id)
                .is_some_and(|names| names.contains(name));
            if shadowed {
                call.callee = Callee::Member {
                    on_self: false,
                    name: name.clone(),
                };
            }
        }
        self.facts
    }

    fn bind(&mut self, node: Option<Node>, ctx: usize) {
        let key = self.ctxs.get(ctx).and_then(|c| c.fn_id);
        let mut stack: Vec<Node> = node.into_iter().collect();
        while let Some(n) = stack.pop() {
            if matches!(n.kind(), "identifier" | "shorthand_field_identifier") {
                let name = self.text(n).to_owned();
                self.locals.entry(key).or_default().insert(name);
            } else {
                let mut cursor = n.walk();
                stack.extend(n.children(&mut cursor));
            }
        }
    }

    fn text(&self, node: Node) -> &str {
        node.utf8_text(self.src).unwrap_or_default()
    }

    fn field_text(&self, node: Node, field: &str) -> Option<String> {
        node.child_by_field_name(field)
            .map(|n| self.text(n).to_owned())
    }

    /// The context the children are walked in, or `None` to skip them.
    fn visit(&mut self, node: Node, ctx: usize) -> Option<usize> {
        match node.kind() {
            "function_item" => Some(self.function(node, ctx)),
            "impl_item" => Some(self.impl_block(node, ctx)),
            "trait_item" => {
                self.define(node, ctx, DefKind::Trait);
                Some(self.impl_block(node, ctx))
            }
            "mod_item" => Some(self.module(node, ctx)),
            "struct_item" | "enum_item" => {
                self.define(node, ctx, DefKind::Type);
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
            "const_item" | "static_item" => {
                if self.ctxs.get(ctx).is_some_and(|c| c.fn_id.is_some()) {
                    self.bind(node.child_by_field_name("name"), ctx);
                }
                Some(ctx)
            }
            "use_declaration" => {
                self.uses(node, ctx);
                None
            }
            "call_expression" => {
                self.call(node, ctx);
                Some(ctx)
            }
            "macro_invocation" => None,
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

    /// `None` when the item has no name a path could reach (inside an opaque `impl`).
    fn qualified(ctx: &Ctx, name: &str) -> Option<String> {
        let mut parts: Vec<&str> = ctx.scope.iter().map(String::as_str).collect();
        match &ctx.impl_kind {
            ImplKind::Outside => {}
            ImplKind::Named(ty) | ImplKind::Trait(ty) => parts.push(ty),
            ImplKind::Opaque => return None,
        }
        parts.push(name);
        Some(parts.join("::"))
    }

    fn define(&mut self, node: Node, ctx: usize, kind: DefKind) {
        let here = self.ctx(ctx);
        if here.fn_id.is_some() {
            return;
        }
        let qname = self
            .field_text(node, "name")
            .and_then(|name| Self::qualified(&here, &name));
        if let Some(qname) = qname {
            self.facts.defs.push(Def {
                qname,
                kind,
                lines: lines_of(node),
            });
        }
    }

    fn function(&mut self, node: Node, ctx: usize) -> usize {
        let here = self.ctx(ctx);
        if here.fn_id.is_some() {
            // Nested in a body: a local binding of the enclosing function.
            self.bind(node.child_by_field_name("name"), ctx);
            return ctx;
        }
        self.define(node, ctx, DefKind::Function);
        let caller = self
            .field_text(node, "name")
            .and_then(|name| Self::qualified(&here, &name));
        self.next_fn += 1;
        self.push(Ctx {
            caller,
            fn_id: Some(self.next_fn),
            ..here
        })
    }

    fn impl_block(&mut self, node: Node, ctx: usize) -> usize {
        let impl_kind = if node.kind() == "impl_item" {
            self.impl_kind(node)
        } else {
            self.field_text(node, "name")
                .map_or(ImplKind::Opaque, ImplKind::Trait)
        };
        let here = self.ctx(ctx);
        self.push(Ctx { impl_kind, ..here })
    }

    /// A name only when the implemented type is one plain identifier that is not a generic
    /// parameter of the impl.
    fn impl_kind(&self, node: Node) -> ImplKind {
        let plain = node
            .child_by_field_name("type")
            .and_then(|t| match t.kind() {
                "type_identifier" => Some(t),
                "generic_type" => t
                    .child_by_field_name("type")
                    .filter(|inner| inner.kind() == "type_identifier"),
                _ => None,
            });
        let Some(name) = plain.map(|t| self.text(t).to_owned()) else {
            return ImplKind::Opaque;
        };
        if self.type_parameters(node).contains(&name) {
            ImplKind::Opaque
        } else {
            ImplKind::Named(name)
        }
    }

    fn type_parameters(&self, node: Node) -> Vec<String> {
        let Some(list) = node.child_by_field_name("type_parameters") else {
            return Vec::new();
        };
        let mut cursor = list.walk();
        let mut names = Vec::new();
        for param in list.named_children(&mut cursor) {
            let mut inner = param.walk();
            let first = param
                .named_children(&mut inner)
                .find(|c| matches!(c.kind(), "type_identifier" | "identifier"));
            names.extend(first.map(|n| self.text(n).to_owned()));
        }
        names
    }

    fn module(&mut self, node: Node, ctx: usize) -> usize {
        let has_body = node.child_by_field_name("body").is_some();
        let kind = if has_body {
            DefKind::Module
        } else {
            DefKind::ModuleDecl
        };
        self.define(node, ctx, kind);
        let (Some(name), true) = (self.field_text(node, "name"), has_body) else {
            return ctx;
        };
        let mut inner = self.ctx(ctx);
        inner.scope.push(name);
        self.push(inner)
    }

    fn call(&mut self, node: Node, ctx: usize) {
        let Some(callee) = node
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        else {
            return;
        };
        let here = self.ctx(ctx);
        self.facts.calls.push(Call {
            scope: here.scope,
            fn_id: here.fn_id,
            impl_type: match here.impl_kind {
                ImplKind::Named(ty) => Some(ty),
                _ => None,
            },
            caller: here.caller,
            callee,
            lines: lines_of(node),
        });
    }

    fn callee(&self, func: Node) -> Option<Callee> {
        match func.kind() {
            "generic_function" => self.callee(func.child_by_field_name("function")?),
            "field_expression" => Some(Callee::Member {
                on_self: func
                    .child_by_field_name("value")
                    .is_some_and(|v| v.kind() == "self"),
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
            is_ident(last).then(|| Callee::Member {
                on_self: false,
                name: last.clone(),
            })
        }
    }

    fn uses(&mut self, node: Node, ctx: usize) {
        let here = self.ctx(ctx);
        for (path, alias, at) in expand_use(node, self.src) {
            self.facts.uses.push(Use {
                scope: here.scope.clone(),
                fn_id: here.fn_id,
                path,
                alias,
                lines: lines_of(at),
            });
        }
    }
}

#[cfg(test)]
mod tests;
