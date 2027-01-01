//! The names a `use` declaration binds: `use a::{b, c as d, e::*}` is three entries.

use crate::facts::unraw;
use tree_sitter::Node;

/// A path as segments. A leading `::` is an empty first segment.
pub fn segments(text: &str) -> Vec<String> {
    let mut found: Vec<String> = text
        .split("::")
        .map(|s| unraw(s.trim()).to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if text.trim_start().starts_with("::") {
        found.insert(0, String::new());
    }
    found
}

/// (path, alias, node of the entry). A glob and `as _` bind no name.
pub fn expand_use<'t>(
    declaration: Node<'t>,
    src: &[u8],
) -> Vec<(Vec<String>, Option<String>, Node<'t>)> {
    let text = |n: Node| n.utf8_text(src).unwrap_or_default().to_owned();
    let field = |n: Node, name: &str| n.child_by_field_name(name).map(text);
    let mut found = Vec::new();
    let Some(argument) = declaration.child_by_field_name("argument") else {
        return found;
    };
    let mut stack = vec![(argument, Vec::<String>::new())];
    while let Some((n, prefix)) = stack.pop() {
        let with = |tail: Vec<String>| [prefix.clone(), tail].concat();
        let (mut path, alias) = match n.kind() {
            "use_list" => {
                let mut cursor = n.walk();
                stack.extend(n.named_children(&mut cursor).map(|c| (c, prefix.clone())));
                continue;
            }
            "scoped_use_list" => {
                let head = field(n, "path").map(|p| segments(&p)).unwrap_or_default();
                if let Some(list) = n.child_by_field_name("list") {
                    stack.push((list, with(head)));
                }
                continue;
            }
            "use_as_clause" => (
                with(segments(&field(n, "path").unwrap_or_default())),
                field(n, "alias").map(|a| unraw(&a).to_owned()),
            ),
            "use_wildcard" => (with(segments(text(n).trim_end_matches('*'))), None),
            "self" => (prefix.clone(), None),
            _ => (with(segments(&text(n))), None),
        };
        if path.len() > 1 && path.last().is_some_and(|s| s == "self") {
            path.pop();
        }
        let alias = if n.kind() == "use_wildcard" {
            None
        } else {
            alias.or_else(|| path.last().cloned()).filter(|a| a != "_")
        };
        if !path.is_empty() {
            found.push((path, alias, n));
        }
    }
    found
}
