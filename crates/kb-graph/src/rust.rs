//! Facts of one Rust file. They depend on the bytes alone, never on the path or on other files:
//! that is what makes them cacheable by content. Resolution against the rest of the tree is
//! `link.rs`.
//!
//! Not followed: calls inside macro invocations (their arguments are token trees), calls of
//! tuple-struct and enum-variant constructors (a last segment that starts with a capital),
//! functions nested in function bodies (their calls count for the enclosing function).

use crate::parse::{Limits, ParseFailure, parse_rust};
use std::num::NonZeroU32;
use tree_sitter::Node;

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    /// Inside the file: `Type::method`, `inner::f`. Inline modules prefix it.
    pub qname: String,
    pub lines: Lines,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The inline modules the declaration sits in.
    pub scope: Vec<String>,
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

/// # Errors
/// A [`ParseFailure`] when the file has a syntax error, is too deep, or takes too long.
pub fn extract(source: &str, limits: &Limits) -> Result<FileFacts, ParseFailure> {
    let tree = parse_rust(source, limits)?;
    let mut walker = Walker {
        src: source.as_bytes(),
        facts: FileFacts::default(),
        ctxs: vec![Ctx::default()],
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
    Ok(walker.facts)
}

#[derive(Clone, Default)]
struct Ctx {
    scope: Vec<String>,
    impl_type: Option<String>,
    caller: Option<String>,
    in_fn: bool,
}

struct Walker<'s> {
    src: &'s [u8],
    facts: FileFacts,
    ctxs: Vec<Ctx>,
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

fn segments(text: &str) -> Vec<String> {
    text.split("::")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_ident(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

impl Walker<'_> {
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
                self.define(node, ctx);
                Some(self.impl_block(node, ctx))
            }
            "mod_item" => Some(self.module(node, ctx)),
            "struct_item" | "enum_item" => {
                self.define(node, ctx);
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

    fn qualified(ctx: &Ctx, name: &str) -> String {
        let mut parts: Vec<&str> = ctx.scope.iter().map(String::as_str).collect();
        parts.extend(ctx.impl_type.as_deref());
        parts.push(name);
        parts.join("::")
    }

    fn define(&mut self, node: Node, ctx: usize) {
        let here = self.ctx(ctx);
        if here.in_fn {
            return;
        }
        if let Some(name) = self.field_text(node, "name") {
            self.facts.defs.push(Def {
                qname: Self::qualified(&here, &name),
                lines: lines_of(node),
            });
        }
    }

    fn function(&mut self, node: Node, ctx: usize) -> usize {
        let here = self.ctx(ctx);
        if here.in_fn {
            return ctx;
        }
        self.define(node, ctx);
        let caller = self
            .field_text(node, "name")
            .map(|name| Self::qualified(&here, &name));
        self.push(Ctx {
            caller,
            in_fn: true,
            ..here
        })
    }

    fn impl_block(&mut self, node: Node, ctx: usize) -> usize {
        let name = if node.kind() == "impl_item" {
            node.child_by_field_name("type").map(|t| self.type_name(t))
        } else {
            self.field_text(node, "name")
        };
        let here = self.ctx(ctx);
        self.push(Ctx {
            impl_type: name,
            ..here
        })
    }

    fn type_name(&self, node: Node) -> String {
        let named = match node.kind() {
            "generic_type" => node.child_by_field_name("type").unwrap_or(node),
            _ => node,
        };
        let text = self.text(named);
        text.rsplit("::").next().unwrap_or(text).trim().to_owned()
    }

    fn module(&mut self, node: Node, ctx: usize) -> usize {
        self.define(node, ctx);
        let (Some(name), Some(_)) = (
            self.field_text(node, "name"),
            node.child_by_field_name("body"),
        ) else {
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
            impl_type: here.impl_type,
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
        if segs.iter().all(|s| is_ident(s)) {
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
        let scope = self.ctx(ctx).scope;
        let Some(argument) = node.child_by_field_name("argument") else {
            return;
        };
        let mut stack = vec![(argument, Vec::<String>::new())];
        while let Some((n, prefix)) = stack.pop() {
            let with = |tail: Vec<String>| [prefix.clone(), tail].concat();
            let (path, alias) = match n.kind() {
                "use_list" => {
                    let mut cursor = n.walk();
                    stack.extend(n.named_children(&mut cursor).map(|c| (c, prefix.clone())));
                    continue;
                }
                "scoped_use_list" => {
                    let head = n
                        .child_by_field_name("path")
                        .map(|p| segments(self.text(p)))
                        .unwrap_or_default();
                    if let Some(list) = n.child_by_field_name("list") {
                        stack.push((list, with(head)));
                    }
                    continue;
                }
                "use_as_clause" => (
                    with(segments(&self.field_text(n, "path").unwrap_or_default())),
                    self.field_text(n, "alias"),
                ),
                "use_wildcard" => (with(segments(self.text(n).trim_end_matches('*'))), None),
                "self" => (prefix.clone(), None),
                _ => (with(segments(self.text(n))), None),
            };
            self.push_use(&scope, path, alias, n);
        }
    }

    fn push_use(
        &mut self,
        scope: &[String],
        mut path: Vec<String>,
        alias: Option<String>,
        node: Node,
    ) {
        if path.len() > 1 && path.last().is_some_and(|s| s == "self") {
            path.pop();
        }
        // A glob has no name of its own, and `as _` binds none.
        let alias = if node.kind() == "use_wildcard" {
            None
        } else {
            alias.or_else(|| path.last().cloned()).filter(|a| a != "_")
        };
        if !path.is_empty() {
            self.facts.uses.push(Use {
                scope: scope.to_vec(),
                path,
                alias,
                lines: lines_of(node),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(source: &str) -> FileFacts {
        extract(source, &Limits::default()).unwrap()
    }

    fn uses(source: &str) -> Vec<(String, Option<String>)> {
        let mut found: Vec<_> = facts(source)
            .uses
            .into_iter()
            .map(|u| (u.path.join("::"), u.alias))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn use_trees_expand_to_one_entry_per_name() {
        let got = uses("use std::{fmt, io::{self, Read as R}, collections::*};\nuse a::b as _;\n");
        let want = [
            ("a::b", None),
            ("std::collections", None),
            ("std::fmt", Some("fmt")),
            ("std::io", Some("io")),
            ("std::io::Read", Some("R")),
        ]
        .map(|(p, a)| (p.to_owned(), a.map(str::to_owned)));
        assert_eq!(got, want);
    }

    #[test]
    fn facts_do_not_depend_on_where_the_file_lives() {
        let source = "mod m { fn f() { g(); } }\n";
        assert_eq!(facts(source), facts(source));
        assert_eq!(facts(source).defs.len(), 2);
    }

    #[test]
    fn calls_in_macros_and_nested_fns_are_attributed_or_left_out() {
        let found = facts("fn outer() { fn inner() { a(); } println!(\"{}\", b()); }\n");
        assert_eq!(found.defs.len(), 1);
        assert_eq!(found.calls.len(), 1);
        assert_eq!(found.calls[0].caller.as_deref(), Some("outer"));
    }
}
