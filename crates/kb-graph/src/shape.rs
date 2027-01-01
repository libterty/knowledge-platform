//! Where the items of a file sit, as the trace needs them. Claims give each definition the lines
//! of the item itself; a change to an attribute above a function, or to the header of an `impl`,
//! is a change to the function or to every method of the impl, so the lines here are wider.

use crate::diff::LineRange;
use crate::facts::{DefKind, FileFacts};

/// A definition: its node id in claims and its lines, with the attributes and doc comments right
/// above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extent {
    /// `<path>::<qualified name>`.
    pub symbol: String,
    pub range: LineRange,
    /// A `mod x;` declaration: the module's code is in another file.
    pub module_decl: bool,
}

/// An `impl` block outside functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplSpan {
    pub header: LineRange,
    pub whole: LineRange,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    pub symbols: Vec<Extent>,
    pub impls: Vec<ImplSpan>,
    /// Lines of test code: items marked `#[test]` or exactly `#[cfg(test)]`, and what is inside.
    pub tests: Vec<LineRange>,
}

pub(crate) fn shape_of(path: &str, facts: &FileFacts) -> Shape {
    let symbols = facts
        .defs
        .iter()
        .map(|def| Extent {
            symbol: format!("{path}::{}", def.qname),
            range: LineRange {
                start: def.lead.get().min(def.lines.start.get()),
                end: def.lines.end.get(),
            },
            module_decl: def.kind == DefKind::ModuleDecl,
        })
        .collect();
    let impls = facts
        .impls
        .iter()
        .map(|i| ImplSpan {
            header: LineRange::from(&i.header),
            whole: LineRange::from(&i.whole),
        })
        .collect();
    Shape {
        symbols,
        impls,
        tests: facts.test_spans.iter().map(LineRange::from).collect(),
    }
}
