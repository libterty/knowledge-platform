//! `import` and `export` declarations, and the calls that load a module by a literal name.

use super::{Walker, lines_of};
use crate::event::script_literal_name;
use crate::facts::{Export, Import, ImportBinding};
use tree_sitter::Node;

/// `import type`, `{ type X }`, `export type`: a name that only exists for the type checker.
fn is_type_only(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|c| c.kind() == "type")
}

impl Walker<'_> {
    /// The specifier of a module when it is a plain string.
    fn spec(&self, node: Node) -> Option<String> {
        matches!(node.kind(), "string").then_some(())?;
        script_literal_name(self.text(node)).map(str::to_owned)
    }

    fn add_import(&mut self, spec: &str, bound: ImportBinding, node: Node) {
        self.script.imports.push(Import {
            spec: spec.to_owned(),
            bound,
            lines: lines_of(node),
        });
    }

    fn identifier_text(&self, node: Option<Node>) -> Option<String> {
        node.filter(|n| n.kind() == "identifier")
            .map(|n| self.text(n).to_owned())
    }

    /// What one `import_clause` binds.
    fn clause_bindings(&self, clause: Node) -> Vec<ImportBinding> {
        let mut found = Vec::new();
        let mut cursor = clause.walk();
        for part in clause.named_children(&mut cursor) {
            match part.kind() {
                "identifier" => found.push(ImportBinding::Default {
                    local: self.text(part).to_owned(),
                }),
                "namespace_import" => {
                    let mut inner = part.walk();
                    let local = part
                        .named_children(&mut inner)
                        .find_map(|c| self.identifier_text(Some(c)));
                    found.extend(local.map(|local| ImportBinding::Namespace { local }));
                }
                "named_imports" => found.extend(self.named_bindings(part)),
                _ => {}
            }
        }
        found
    }

    fn named_bindings(&self, named: Node) -> Vec<ImportBinding> {
        let mut cursor = named.walk();
        named
            .named_children(&mut cursor)
            .filter(|s| s.kind() == "import_specifier" && !is_type_only(*s))
            .filter_map(|s| {
                let name = self.identifier_text(s.child_by_field_name("name"))?;
                let local = match s.child_by_field_name("alias") {
                    Some(alias) => self.identifier_text(Some(alias))?,
                    None => name.clone(),
                };
                Some(ImportBinding::Named { name, local })
            })
            .collect()
    }

    pub(super) fn import(&mut self, node: Node) {
        let Some(spec) = node
            .child_by_field_name("source")
            .and_then(|s| self.spec(s))
        else {
            return;
        };
        // A type-only import is a dependency that binds nothing at run time.
        let type_only = is_type_only(node);
        let mut cursor = node.walk();
        let mut bindings: Vec<ImportBinding> = node
            .named_children(&mut cursor)
            .filter(|c| c.kind() == "import_clause" && !type_only)
            .flat_map(|clause| self.clause_bindings(clause))
            .collect();
        if bindings.is_empty() {
            bindings.push(ImportBinding::Nothing);
        }
        for bound in bindings {
            self.add_import(&spec, bound, node);
        }
    }

    /// `require("x")` and `import("x")` with a plain name: a dependency, with nothing bound that
    /// we follow. `true` when the call is one of them and is not a call of its own.
    pub(super) fn module_request(&mut self, node: Node, func: Node) -> bool {
        let requires = func.kind() == "identifier" && self.text(func) == "require";
        if func.kind() != "import" && !requires {
            return false;
        }
        let Some(args) = node.child_by_field_name("arguments") else {
            return false;
        };
        let mut cursor = args.walk();
        let mut named = args
            .named_children(&mut cursor)
            .filter(|c| c.kind() != "comment");
        let spec = match (named.next(), named.next()) {
            (Some(only), None) => self.spec(only),
            _ => None,
        };
        let Some(spec) = spec else {
            return false;
        };
        self.add_import(&spec, ImportBinding::Nothing, node);
        true
    }

    fn add_export(&mut self, name: &str, local: &str) {
        self.script.exports.push(Export {
            name: name.to_owned(),
            local: local.to_owned(),
        });
    }

    /// The names a declaration that is exported defines.
    fn export_declaration(&mut self, declaration: Node, default: bool) {
        match declaration.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration" => {
                if let Some(name) = self.field_text(declaration, "name") {
                    self.add_export(if default { "default" } else { &name }, &name);
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut cursor = declaration.walk();
                for declarator in declaration
                    .named_children(&mut cursor)
                    .filter(|c| c.kind() == "variable_declarator")
                {
                    let name = self.identifier_text(declarator.child_by_field_name("name"));
                    if let Some(name) = name {
                        self.add_export(&name, &name);
                    }
                }
            }
            _ => {}
        }
    }

    fn export_clause(&mut self, clause: Node) {
        let mut cursor = clause.walk();
        for specifier in clause
            .named_children(&mut cursor)
            .filter(|s| s.kind() == "export_specifier" && !is_type_only(*s))
        {
            let local = self.identifier_text(specifier.child_by_field_name("name"));
            let exported = match specifier.child_by_field_name("alias") {
                Some(alias) => self.identifier_text(Some(alias)),
                None => local.clone(),
            };
            if let (Some(local), Some(exported)) = (local, exported) {
                self.add_export(&exported, &local);
            }
        }
    }

    /// `export ..`: a re-export (`from "x"`) is a dependency and nothing more; the other forms
    /// name what this file offers.
    pub(super) fn export(&mut self, node: Node) {
        if let Some(source) = node.child_by_field_name("source") {
            if let Some(spec) = self.spec(source) {
                self.add_import(&spec, ImportBinding::Nothing, node);
            }
            return;
        }
        if is_type_only(node) {
            return;
        }
        let mut cursor = node.walk();
        let default = node.children(&mut cursor).any(|c| c.kind() == "default");
        if let Some(declaration) = node.child_by_field_name("declaration") {
            self.export_declaration(declaration, default);
        } else if let Some(value) = node.child_by_field_name("value") {
            if let Some(local) = self.identifier_text(Some(value)) {
                self.add_export("default", &local);
            }
        } else if let Some(clause) = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "export_clause")
        {
            self.export_clause(clause);
        }
    }
}
