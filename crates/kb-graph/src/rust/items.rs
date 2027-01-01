//! Item handling of the walker: definitions, functions, impls, modules and constants.

use super::{Ctx, ImplKind, Walker};
use crate::facts::{Def, DefKind, ImplSpan, Lines, Origin};
use crate::rust::{line, lines_of};
use std::num::NonZeroU32;
use tree_sitter::Node;

impl Walker<'_> {
    /// `None` when the item has no name a path could reach (inside an opaque `impl`).
    pub(super) fn qualified(ctx: &Ctx, name: &str) -> Option<String> {
        let mut parts: Vec<&str> = ctx.scope.iter().map(String::as_str).collect();
        match &ctx.impl_kind {
            ImplKind::Outside => {}
            ImplKind::Named(ty, _) | ImplKind::Trait(ty) => parts.push(ty),
            ImplKind::Opaque => return None,
        }
        parts.push(name);
        Some(parts.join("::"))
    }

    pub(super) fn origin(ctx: &Ctx) -> Origin {
        match &ctx.impl_kind {
            ImplKind::Outside | ImplKind::Opaque => Origin::Free,
            ImplKind::Named(_, origin) => *origin,
            ImplKind::Trait(_) => Origin::TraitBody,
        }
    }

    pub(super) fn define(&mut self, node: Node, ctx: usize, kind: DefKind) {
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
                origin: Self::origin(&here),
                cfg: here.cfg || has_cfg_attribute(node, self.src),
                lines: lines_of(node),
                lead: lead_line(node),
            });
        }
    }

    /// Records the lines of an item marked as test code. Not inside a function body.
    fn mark_test(&mut self, node: Node, ctx: usize) {
        if self.ctx(ctx).fn_id.is_none() && has_test_attribute(node, self.src) {
            self.facts.test_spans.push(lines_of(node));
        }
    }

    pub(super) fn function(&mut self, node: Node, ctx: usize) -> usize {
        self.mark_test(node, ctx);
        let here = self.ctx(ctx);
        let own_generics = self.type_parameters(node);
        if let Some(outer) = here.fn_id {
            // Nested in a body: a local binding of the enclosing function.
            self.bind(node.child_by_field_name("name"), ctx);
            for name in own_generics {
                self.bindings.ty(Some(outer), name);
            }
            return ctx;
        }
        self.define(node, ctx, DefKind::Function);
        let caller = self
            .field_text(node, "name")
            .and_then(|name| Self::qualified(&here, &name));
        self.next_fn += 1;
        let id = self.next_fn;
        let generics = [here.generics.clone(), own_generics].concat();
        for name in &generics {
            self.bindings.ty(Some(id), name.clone());
        }
        self.push(Ctx {
            caller,
            fn_id: Some(id),
            body: node.child_by_field_name("body").map(|b| b.id()),
            generics,
            ..here
        })
    }

    /// The initializer of a `const` or `static` may hold items and imports of its own, so it is
    /// walked like a function body.
    pub(super) fn constant(&mut self, node: Node, ctx: usize) -> usize {
        self.mark_test(node, ctx);
        let here = self.ctx(ctx);
        if here.fn_id.is_some() {
            self.bind(node.child_by_field_name("name"), ctx);
            return ctx;
        }
        self.next_fn += 1;
        self.push(Ctx {
            fn_id: Some(self.next_fn),
            body: None,
            ..here
        })
    }

    /// Records an `impl` block outside functions with its header lines.
    fn mark_impl(&mut self, node: Node, ctx: usize) {
        let body = node.child_by_field_name("body");
        if let (None, "impl_item", Some(body)) = (self.ctx(ctx).fn_id, node.kind(), body) {
            let lead = lead_line(node);
            self.facts.impls.push(ImplSpan {
                header: Lines {
                    start: lead,
                    end: line(body.start_position().row),
                },
                whole: Lines {
                    start: lead,
                    end: line(node.end_position().row),
                },
            });
        }
    }

    pub(super) fn impl_block(&mut self, node: Node, ctx: usize) -> usize {
        self.mark_test(node, ctx);
        self.mark_impl(node, ctx);
        let here = self.ctx(ctx);
        let impl_kind = if here.fn_id.is_some() {
            // Defined inside a function: never a target, and it anchors nothing.
            ImplKind::Opaque
        } else if node.kind() == "impl_item" {
            self.impl_kind(node)
        } else {
            self.field_text(node, "name")
                .map_or(ImplKind::Opaque, ImplKind::Trait)
        };
        let generics = [here.generics.clone(), self.type_parameters(node)].concat();
        let cfg = here.cfg || has_cfg_attribute(node, self.src);
        self.push(Ctx {
            impl_kind,
            generics,
            cfg,
            ..here
        })
    }

    /// A name only when the implemented type is one plain identifier that is not a generic
    /// parameter of the impl.
    pub(super) fn impl_kind(&self, node: Node) -> ImplKind {
        let params = self.type_parameters(node);
        // `impl Foo<u8>` and `impl Foo<u16>` are different impls: only `impl<T> Foo<T>` is plain.
        let general = |t: Node| {
            t.child_by_field_name("type_arguments").is_none_or(|args| {
                let mut cursor = args.walk();
                args.named_children(&mut cursor).all(|a| {
                    a.kind() == "lifetime"
                        || (a.kind() == "type_identifier"
                            && params.iter().any(|p| p == self.text(a)))
                })
            })
        };
        let plain = node
            .child_by_field_name("type")
            .and_then(|t| match t.kind() {
                "type_identifier" => Some(t),
                "generic_type" if general(t) => t
                    .child_by_field_name("type")
                    .filter(|inner| inner.kind() == "type_identifier"),
                _ => None,
            });
        let Some(name) = plain.map(|t| self.text(t).to_owned()) else {
            return ImplKind::Opaque;
        };
        let origin = if node.child_by_field_name("trait").is_some() {
            Origin::TraitImpl
        } else {
            Origin::Inherent
        };
        if self.type_parameters(node).contains(&name) {
            ImplKind::Opaque
        } else {
            ImplKind::Named(name, origin)
        }
    }

    pub(super) fn type_parameters(&self, node: Node) -> Vec<String> {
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

    pub(super) fn module(&mut self, node: Node, ctx: usize) -> usize {
        self.mark_test(node, ctx);
        let has_body = node.child_by_field_name("body").is_some();
        let here_path_mod = self.ctx(ctx).path_mod;
        let path_attr = has_path_attribute(node, self.src);
        let kind = match (has_body, path_attr || here_path_mod) {
            (true, _) => DefKind::Module,
            (false, true) => DefKind::PathModule,
            (false, false) => DefKind::ModuleDecl,
        };
        self.define(node, ctx, kind);
        self.bind_item(node, ctx);
        let (Some(name), true) = (self.field_text(node, "name"), has_body) else {
            return ctx;
        };
        let mut inner = self.ctx(ctx);
        inner.scope.push(name);
        inner.local_mod |= inner.fn_id.is_some();
        inner.cfg |= has_cfg_attribute(node, self.src);
        inner.path_mod |= path_attr;
        self.push(inner)
    }
}

/// The attributes right before `node`, without whitespace.
fn attributes(node: Node, src: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        match p.kind() {
            "attribute_item" => found.push(
                p.utf8_text(src)
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect(),
            ),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = p.prev_sibling();
    }
    found
}

/// Whether an attribute right before `node` sets a `path`, alone or inside `cfg_attr`.
pub(super) fn has_path_attribute(node: Node, src: &[u8]) -> bool {
    attributes(node, src).iter().any(|text| {
        ["[path=", "(path=", ",path="]
            .iter()
            .any(|needle| text.contains(needle))
    })
}

/// Whether `node` carries `#[cfg(..)]` or `#[cfg_attr(..)]`.
pub(super) fn has_cfg_attribute(node: Node, src: &[u8]) -> bool {
    attributes(node, src)
        .iter()
        .any(|text| text.starts_with("#[cfg(") || text.starts_with("#[cfg_attr("))
}

/// The first line of `node` together with the attributes and comments right above it (a blank
/// line ends the run).
pub(super) fn lead_line(node: Node) -> NonZeroU32 {
    let mut first = node.start_position().row;
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        let attached = matches!(
            p.kind(),
            "attribute_item" | "line_comment" | "block_comment"
        );
        if !attached || p.end_position().row.saturating_add(1) < first {
            break;
        }
        first = p.start_position().row;
        prev = p.prev_sibling();
    }
    line(first)
}

/// Whether `node` is marked `#[test]` (or a runner's `#[tokio::test(..)]`) or is exactly
/// `#[cfg(test)]`. `#[cfg(all(test, ..))]` and `#[cfg(not(test))]` do not count: the first is
/// not certainly test-only here, the second is the opposite.
pub(super) fn has_test_attribute(node: Node, src: &[u8]) -> bool {
    attributes(node, src).iter().any(|text| {
        let name = text
            .strip_prefix("#[")
            .and_then(|rest| rest.split(['(', ']', '=']).next())
            .unwrap_or_default();
        name == "test" || name.ends_with("::test") || text == "#[cfg(test)]"
    })
}
