//! Facts of one JavaScript or TypeScript file. Like the Rust facts they depend on the bytes alone,
//! never on the path or on other files, so they can be cached by content. Resolution against the
//! rest of the tree is `link/script.rs`.
//!
//! The walker records top-level functions (`function f`, `const f = () => ..`, `export default
//! function f`), classes with their methods (`Class::method`), and enums, interfaces and type
//! aliases as definitions. Anything nested in a function, and every anonymous function, is part
//! of its enclosing definition: its calls count for that definition, and what it binds hides
//! names from calls inside it.
//!
//! A call is a name (`f()`), or a member of a plain identifier (`ns.f()`), or any other member
//! (`a.b.f()`, `this.f()`, `f?.()`): only the last name is kept, and the claim is unknown.
//! `new X()`, `super()`, computed members and calls of calls are not calls we follow.
//!
//! A name can only be followed when it is bound exactly once at module level (one function or
//! one import) and nothing else in the file binds or assigns it: a parameter, a `let` or `const`,
//! a class, an enum, a `catch` or `for` variable, a nested declaration, an assignment. A call of
//! a name that something in scope rebinds is a call of an unknown callee, and a definition whose
//! name is bound or assigned elsewhere in the file is marked (`Def::cfg`) so that no call from
//! another file reaches it. `with`, `eval` and globals that code adds to `globalThis` are not
//! followed.
//!
//! A `catch (f)` and a `for (let|const f of|in ..)` bind `f` in a scope of their own, for the
//! whole construct; a `var`, a function declaration or an assignment inside them still binds or
//! assigns in the function around them, as the language hoists them.
//!
//! An event call whose first argument is one of Node's own event names (`SCRIPT_BUILTIN_EVENTS`)
//! gives no claim, with one exception: `message`, the name a real cross-language event is given,
//! is a claim when the call has no receiver, or is on a plain name that the file imports once
//! from a relative specifier (a file of the tree) and nothing rebinds or assigns. Every other
//! built-in name (`error`, `close`, `data`, ..) stays out even on such a name, because a pool,
//! a client or a server that a file of the tree exports emits them too, and they would meet at
//! one event node. Parameters, locals, `process`, `this.x`, longer chains and names imported
//! from a package are dropped for `message` as well. This can miss a real event and never
//! joins unrelated streams. The rule is decided in `finish`, when the names are known.
//!
//! A plain string that may name a contract file is kept as a literal, as in Rust: the specifier
//! of an `import`, `export .. from`, `require` or `import()` when it is relative (a path from
//! this file), the value of a `$ref` property (without its `#fragment`), and any other string.
//! A `$ref` without a scheme is always a path from this file, and one with a scheme (`https:`,
//! `urn:`) names an `$id`, as in a contract; it never names a file by its name or by a path from
//! the root of the tree. Any other string is matched as in Rust.

use crate::cache::Language;
use crate::event::{
    SCRIPT_BUILTIN_EVENTS, script_dynamic_is_unknown, script_literal_name, script_role_of,
};
use crate::facts::{Call, Callee, Def, DefKind, EventRole, FileFacts, Lines, Origin, ScriptFacts};
use crate::parse::{Limits, ParseFailure, parse_with};
use crate::rust::line;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use tree_sitter::Node;

mod imports;
mod names;
#[cfg(test)]
mod tests;

/// The calls that open a test: a statement at the top of a file is test code, with what is inside.
const TEST_BLOCKS: &[&str] = &["describe", "it", "test"];

/// # Errors
/// A [`ParseFailure`] when the file has a syntax error, is too deep, or takes too long.
pub fn extract(
    source: &str,
    language: Language,
    limits: &Limits,
) -> Result<FileFacts, ParseFailure> {
    let grammar: tree_sitter::Language = match language {
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        _ => tree_sitter_typescript::LANGUAGE_TSX.into(),
    };
    let tree = parse_with(source, &grammar, limits)?;
    let mut walker = Walker::new(source.as_bytes());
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
struct Ctx {
    /// The definition the code is in; `None` outside any.
    caller: Option<String>,
    /// Index in `Walker::scopes`.
    scope: usize,
}

/// The names one function binds, and the scope around it. Scope 0 is the module.
#[derive(Default)]
struct Scope {
    parent: usize,
    names: HashSet<String>,
    /// A `catch` or a declaring `for`: what is declared inside it (`var`, a function) is the
    /// enclosing function's, so only the variable of the construct itself is bound here.
    block: bool,
}

/// A call of a name in the event lists, waiting for `finish` to settle its callee.
struct PendingEvent {
    role: EventRole,
    name: Option<String>,
    /// The event name is one Node's own objects emit (`SCRIPT_BUILTIN_EVENTS`).
    builtin: bool,
    receiver: Receiver,
}

/// What an event method is called on.
enum Receiver {
    /// `emit(..)`: no receiver.
    Bare,
    /// `x.emit(..)` with a plain name for `x`.
    Name(String),
    /// `this.emit(..)`, `a.b.emit(..)`, `f().emit(..)`: nothing we can tell.
    Other,
}

struct Walker<'s> {
    src: &'s [u8],
    facts: FileFacts,
    script: ScriptFacts,
    ctxs: Vec<Ctx>,
    scopes: Vec<Scope>,
    /// Names assigned anywhere (`f = ..`, `f++`, `[f] = ..`): no call reaches them for sure.
    assigned: HashSet<String>,
    /// The scope of each call of `facts.calls`, same order.
    call_scopes: Vec<usize>,
    /// By index of the call in `facts.calls`.
    events: HashMap<usize, PendingEvent>,
    /// The index of each name in `facts.callers`.
    caller_ids: HashMap<String, usize>,
    /// The string node last read as a contract literal (a specifier, a `$ref`): not read twice.
    handled: Option<usize>,
    /// The statement last counted by `declarator_count`, and its count.
    declarators: (usize, usize),
}

fn lines_of(node: Node) -> Lines {
    Lines {
        start: line(node.start_position().row),
        end: line(node.end_position().row),
    }
}

/// First line of the item with the comments right above it.
fn lead_line(node: Node) -> NonZeroU32 {
    let mut first = node.start_position().row;
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if p.kind() != "comment" || p.end_position().row.saturating_add(1) < first {
            break;
        }
        first = p.start_position().row;
        prev = p.prev_sibling();
    }
    line(first)
}

/// The statement a top-level declaration is: the node itself, or the `export` around it. `None`
/// for anything nested, inside a block, a namespace or a `declare`.
fn top_statement(node: Node) -> Option<Node> {
    let parent = node.parent()?;
    match parent.kind() {
        "program" => Some(node),
        "export_statement" if parent.parent().is_some_and(|g| g.kind() == "program") => {
            Some(parent)
        }
        _ => None,
    }
}

fn is_function_value(node: Node) -> bool {
    matches!(
        node.kind(),
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

impl<'s> Walker<'s> {
    fn new(src: &'s [u8]) -> Self {
        Self {
            src,
            facts: FileFacts::default(),
            script: ScriptFacts::default(),
            ctxs: vec![Ctx::default()],
            scopes: vec![Scope::default()],
            assigned: HashSet::new(),
            call_scopes: Vec::new(),
            events: HashMap::new(),
            caller_ids: HashMap::new(),
            handled: None,
            declarators: (usize::MAX, 0),
        }
    }

    /// How many declarators the statement has, counted once per statement.
    fn declarator_count(&mut self, statement: Node) -> usize {
        if self.declarators.0 != statement.id() {
            let declaration = if statement.kind() == "export_statement" {
                statement.child_by_field_name("declaration")
            } else {
                Some(statement)
            };
            let count = declaration.map_or(0, |d| {
                let mut cursor = d.walk();
                d.children(&mut cursor)
                    .filter(|c| c.kind() == "variable_declarator")
                    .count()
            });
            self.declarators = (statement.id(), count);
        }
        self.declarators.1
    }

    fn text(&self, node: Node) -> &str {
        node.utf8_text(self.src).unwrap_or_default()
    }

    fn field_text(&self, node: Node, field: &str) -> Option<String> {
        node.child_by_field_name(field)
            .map(|n| self.text(n).to_owned())
    }

    fn ctx(&self, at: usize) -> Ctx {
        self.ctxs.get(at).cloned().unwrap_or_default()
    }

    fn push(&mut self, ctx: Ctx) -> usize {
        self.ctxs.push(ctx);
        self.ctxs.len() - 1
    }

    /// The context of the body of a function-like node: a scope of its own, the same caller
    /// unless `caller` names a definition.
    fn enter(&mut self, node: Node, ctx: usize, caller: Option<String>) -> usize {
        let here = self.ctx(ctx);
        let scope = self.scopes.len();
        self.scopes.push(Scope {
            parent: here.scope,
            names: HashSet::new(),
            block: false,
        });
        for field in ["parameters", "parameter"] {
            self.bind_in(scope, node.child_by_field_name(field));
        }
        // A function expression's own name is bound inside it; a method's name is a property.
        if is_function_value(node) {
            self.bind_in(scope, node.child_by_field_name("name"));
        }
        self.push(Ctx {
            caller: caller.or(here.caller),
            scope,
        })
    }

    /// The index in `facts.callers` of the definition `ctx` is in, adding the name the first
    /// time; `None` outside any. The name is kept once per file, not once per site.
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

    fn define(&mut self, qname: String, kind: DefKind, origin: Origin, lines: Lines, lead: Node) {
        self.define_at(qname, kind, origin, lines, lead_line(lead));
    }

    fn define_at(
        &mut self,
        qname: String,
        kind: DefKind,
        origin: Origin,
        lines: Lines,
        lead: NonZeroU32,
    ) {
        self.facts.defs.push(Def {
            qname,
            kind,
            origin,
            cfg: false,
            lines,
            lead,
        });
    }

    /// The context the children are walked in, or `None` to skip them.
    fn visit(&mut self, node: Node, ctx: usize) -> Option<usize> {
        match node.kind() {
            "function_declaration" | "generator_function_declaration" => {
                Some(self.function(node, ctx))
            }
            "arrow_function" | "function_expression" | "function" | "generator_function" => {
                Some(self.enter(node, ctx, None))
            }
            "class_declaration" | "abstract_class_declaration" => Some(self.class(node, ctx)),
            "method_definition" => Some(self.method(node, ctx)),
            "public_field_definition" | "field_definition" => Some(self.field(node, ctx)),
            "variable_declarator" => Some(self.declarator(node, ctx)),
            "interface_declaration" | "type_alias_declaration" => {
                self.type_def(node);
                None
            }
            "catch_clause" | "for_in_statement" => Some(self.catch_or_for(node, ctx)),
            "enum_declaration"
            | "internal_module"
            | "module"
            | "assignment_expression"
            | "augmented_assignment_expression"
            | "update_expression" => {
                self.binding(node, ctx);
                Some(ctx)
            }
            "import_statement" => {
                self.import(node);
                None
            }
            "export_statement" => {
                self.export(node);
                Some(ctx)
            }
            "call_expression" => {
                self.call(node, ctx);
                Some(ctx)
            }
            "pair" | "string" | "template_string" => {
                self.literal(node, ctx);
                Some(ctx)
            }
            // Types and `declare`d names bind nothing at run time.
            "ambient_declaration"
            | "function_signature"
            | "method_signature"
            | "abstract_method_signature"
            | "type_annotation" => None,
            _ => Some(ctx),
        }
    }

    /// The field a `catch` or a `for (let|const ..)` binds its variable in; `None` for any other
    /// node, and for `for (var ..)` and `for (f ..)`, which bind in the function or assign.
    fn block_field(&self, node: Node) -> Option<&'static str> {
        match node.kind() {
            "catch_clause" => Some("parameter"),
            "for_in_statement" => node
                .child_by_field_name("kind")
                .filter(|k| self.text(*k) != "var")
                .map(|_| "left"),
            _ => None,
        }
    }

    /// A `catch` or a `for (x in|of ..)`: a scope of its own for a variable it declares, else
    /// the names it binds or assigns in the function.
    fn catch_or_for(&mut self, node: Node, ctx: usize) -> usize {
        if let Some(field) = self.block_field(node) {
            return self.block_scope(node, ctx, field);
        }
        self.binding(node, ctx);
        ctx
    }

    /// The context of a `catch` or a `for (let ..)`: a scope of its own that binds what `field`
    /// holds, for the whole construct.
    fn block_scope(&mut self, node: Node, ctx: usize, field: &str) -> usize {
        let here = self.ctx(ctx);
        let scope = self.scopes.len();
        self.scopes.push(Scope {
            parent: here.scope,
            names: HashSet::new(),
            block: true,
        });
        self.bind_in(scope, node.child_by_field_name(field));
        self.push(Ctx {
            caller: here.caller,
            scope,
        })
    }

    /// The names a declaration, a `catch`, a `for` or an assignment binds or assigns.
    fn binding(&mut self, node: Node, ctx: usize) {
        match node.kind() {
            "enum_declaration" => {
                self.type_def(node);
                self.bind(node.child_by_field_name("name"), ctx);
            }
            "internal_module" | "module" => self.bind(node.child_by_field_name("name"), ctx),
            // `for (f of xs)` with no `let`, `const` or `var` assigns an existing name.
            "for_in_statement" if node.child_by_field_name("kind").is_none() => {
                self.assign(node.child_by_field_name("left"), ctx);
            }
            "for_in_statement" => self.bind(node.child_by_field_name("left"), ctx),
            "update_expression" => self.assign(node.child_by_field_name("argument"), ctx),
            _ => self.assign(node.child_by_field_name("left"), ctx),
        }
    }

    /// A function declaration: a definition when it is at the top of the file, otherwise a name
    /// its enclosing function binds.
    fn function(&mut self, node: Node, ctx: usize) -> usize {
        let name = self.field_text(node, "name");
        match (top_statement(node), name) {
            (Some(stmt), Some(name)) => {
                self.define(
                    name.clone(),
                    DefKind::Function,
                    Origin::Free,
                    lines_of(stmt),
                    stmt,
                );
                self.enter(node, ctx, Some(name))
            }
            _ => {
                self.bind(node.child_by_field_name("name"), ctx);
                self.enter(node, ctx, None)
            }
        }
    }

    fn class(&mut self, node: Node, ctx: usize) -> usize {
        self.bind(node.child_by_field_name("name"), ctx);
        if let (Some(stmt), Some(name)) = (top_statement(node), self.field_text(node, "name")) {
            self.define(name, DefKind::Type, Origin::Free, lines_of(stmt), stmt);
        }
        ctx
    }

    fn type_def(&mut self, node: Node) {
        if let (Some(stmt), Some(name)) = (top_statement(node), self.field_text(node, "name")) {
            self.define(name, DefKind::Type, Origin::Free, lines_of(stmt), stmt);
        }
    }

    /// The name of the top-level class `member` is directly in.
    fn class_of(&self, member: Node) -> Option<String> {
        let body = member.parent().filter(|p| p.kind() == "class_body")?;
        let class = body
            .parent()
            .filter(|c| matches!(c.kind(), "class_declaration" | "abstract_class_declaration"))?;
        top_statement(class)?;
        self.field_text(class, "name")
    }

    /// `Class::name` for a member of a top-level class whose name is a plain identifier.
    fn member_qname(&self, member: Node, name: Option<Node>) -> Option<String> {
        let name = name.filter(|n| {
            matches!(
                n.kind(),
                "property_identifier" | "private_property_identifier"
            )
        })?;
        Some(format!("{}::{}", self.class_of(member)?, self.text(name)))
    }

    fn method(&mut self, node: Node, ctx: usize) -> usize {
        let qname = self.member_qname(node, node.child_by_field_name("name"));
        if let Some(qname) = &qname {
            self.define(
                qname.clone(),
                DefKind::Function,
                Origin::Inherent,
                lines_of(node),
                node,
            );
        }
        self.enter(node, ctx, qname)
    }

    /// A class field whose value is a function is a method.
    fn field(&mut self, node: Node, ctx: usize) -> usize {
        let name = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("property"));
        let is_function = node
            .child_by_field_name("value")
            .is_some_and(is_function_value);
        let qname = self.member_qname(node, name).filter(|_| is_function);
        if let Some(qname) = &qname {
            self.define(
                qname.clone(),
                DefKind::Function,
                Origin::Inherent,
                lines_of(node),
                node,
            );
        }
        let here = self.ctx(ctx);
        self.push(Ctx {
            caller: qname.or(here.caller),
            scope: here.scope,
        })
    }

    /// `const f = () => ..` at the top of a file defines `f`; any other declarator binds the
    /// names in its pattern.
    fn declarator(&mut self, node: Node, ctx: usize) -> usize {
        let name = node.child_by_field_name("name");
        let function = node
            .child_by_field_name("value")
            .is_some_and(is_function_value);
        let stmt = node.parent().and_then(top_statement);
        match (name.filter(|n| n.kind() == "identifier"), function, stmt) {
            (Some(name), true, Some(stmt)) => {
                let name = self.text(name).to_owned();
                if self.declarator_count(stmt) == 1 {
                    let lines = lines_of(stmt);
                    self.define(name.clone(), DefKind::Function, Origin::Free, lines, stmt);
                } else {
                    // No walk over the siblings for a lead: that is quadratic in a long `var`.
                    let lines = lines_of(node);
                    let lead = lines.start;
                    self.define_at(name.clone(), DefKind::Function, Origin::Free, lines, lead);
                }
                let here = self.ctx(ctx);
                self.push(Ctx {
                    caller: Some(name),
                    scope: here.scope,
                })
            }
            _ => {
                self.bind(name, ctx);
                ctx
            }
        }
    }

    fn call(&mut self, node: Node, ctx: usize) {
        let Some(func) = node.child_by_field_name("function") else {
            return;
        };
        if self.module_request(node, func, ctx) {
            return;
        }
        let Some(callee) = self.callee(func) else {
            return;
        };
        let scope = self.ctx(ctx).scope;
        let at = self.facts.calls.len();
        self.event_site(node, &callee, at);
        self.test_block(node, &callee, ctx);
        let caller = self.caller_id(ctx);
        self.facts.calls.push(Call {
            scope: Vec::new(),
            fn_id: None,
            impl_type: None,
            caller,
            callee,
            lines: lines_of(node),
        });
        self.call_scopes.push(scope);
    }

    /// `f`, or `x.f` with a plain name for `x` (a namespace import, decided in `finish`), or
    /// the bare member name of any other member call.
    fn callee(&self, func: Node) -> Option<Callee> {
        match func.kind() {
            "identifier" => Some(Callee::Path(vec![self.text(func).to_owned()])),
            "member_expression" => {
                let property = func.child_by_field_name("property")?;
                if !matches!(
                    property.kind(),
                    "property_identifier" | "private_property_identifier"
                ) {
                    return None;
                }
                let name = self.text(property).to_owned();
                match func.child_by_field_name("object") {
                    Some(object) if object.kind() == "identifier" => {
                        Some(Callee::Path(vec![self.text(object).to_owned(), name]))
                    }
                    _ => Some(Callee::Member { name }),
                }
            }
            _ => None,
        }
    }

    /// A call of a name in the event lists. The first argument names the event when it is a
    /// plain string; otherwise the call is unknown, or nothing for the names too common to guess.
    fn event_site(&mut self, node: Node, callee: &Callee, at: usize) {
        let last = match callee {
            Callee::Path(segs) => segs.last(),
            Callee::Member { name } => Some(name),
        };
        let Some((last, role)) = last.and_then(|name| Some((name, script_role_of(name)?))) else {
            return;
        };
        let Some(args) = node
            .child_by_field_name("arguments")
            .filter(|a| a.kind() == "arguments")
        else {
            return;
        };
        let mut cursor = args.walk();
        let first = args
            .named_children(&mut cursor)
            .find(|c| c.kind() != "comment");
        // No argument names no event.
        let Some(first) = first else {
            return;
        };
        let name = matches!(first.kind(), "string" | "template_string")
            .then(|| script_literal_name(self.text(first)))
            .flatten()
            .map(str::to_owned);
        if name.is_none() && !script_dynamic_is_unknown(last) {
            return;
        }
        // A built-in event name (`error`, `data`, ..) is an event only on some receivers, which
        // `finish` decides once it knows what the names are bound to.
        let builtin = name
            .as_deref()
            .is_some_and(|n| SCRIPT_BUILTIN_EVENTS.contains(&n));
        let receiver = match callee {
            Callee::Path(segs) => match segs.as_slice() {
                [object, _] => Receiver::Name(object.clone()),
                _ => Receiver::Bare,
            },
            Callee::Member { .. } => Receiver::Other,
        };
        self.events.insert(
            at,
            PendingEvent {
                role,
                name,
                builtin,
                receiver,
            },
        );
    }

    /// `describe(..)`, `it(..)` and `test(..)` as a statement at the top of the file: a test
    /// block, with everything inside.
    fn test_block(&mut self, node: Node, callee: &Callee, ctx: usize) {
        let Callee::Path(segs) = callee else {
            return;
        };
        let statement = node
            .parent()
            .filter(|p| p.kind() == "expression_statement")
            .filter(|s| s.parent().is_some_and(|p| p.kind() == "program"));
        if let (Some(statement), Some(head), 0) = (statement, segs.first(), self.ctx(ctx).scope)
            && TEST_BLOCKS.contains(&head.as_str())
        {
            self.facts.test_spans.push(lines_of(statement));
        }
    }
}
