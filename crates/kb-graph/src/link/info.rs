//! What the linker keeps of one file.

use crate::facts::{DefKind, FileFacts, Origin};
use crate::layout::locate;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct FileInfo<'a> {
    pub(super) path: &'a str,
    pub(super) facts: &'a FileFacts,
    pub(super) crate_id: String,
    pub(super) module: Vec<String>,
    /// qualified name -> how many definitions have it, and whether the first is callable.
    pub(super) defs: BTreeMap<&'a str, (usize, bool)>,
    /// The `mod x;` declarations of this file, without the ones that are not plain.
    pub(super) decls: BTreeSet<&'a str>,
    /// Module names declared more than once in this file (`mod sys {}` and `mod sys;` under
    /// different `cfg`): nothing below them is followed.
    pub(super) conflicted: BTreeSet<&'a str>,
    /// (inline scope, function of a function-local `use`, alias) -> the distinct paths it binds.
    /// The inline scopes that have a macro invocation outside a function.
    pub(super) macro_scopes: BTreeSet<&'a [String]>,
    /// Reached from both `lib.rs` and `main.rs`: `crate::` means two different roots.
    pub(super) shared: bool,
    pub(super) aliases: BTreeMap<AliasKey<'a>, Vec<&'a [String]>>,
}

pub(super) type AliasKey<'a> = (&'a [String], Option<usize>, &'a str);

pub(super) fn file_info<'a>(
    path: &'a str,
    facts: &'a FileFacts,
    roots: &BTreeMap<&str, &str>,
) -> FileInfo<'a> {
    let (crate_id, module) = locate(path, roots);
    let mut defs: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    let mut modules: BTreeMap<&str, usize> = BTreeMap::new();
    let mut decls = BTreeSet::new();
    for def in &facts.defs {
        let callable = def.kind == DefKind::Function
            && !def.cfg
            && matches!(def.origin, Origin::Free | Origin::Inherent);
        defs.entry(def.qname.as_str()).or_insert((0, callable)).0 += 1;
        if matches!(
            def.kind,
            DefKind::Module | DefKind::ModuleDecl | DefKind::PathModule
        ) {
            *modules.entry(def.qname.as_str()).or_default() += 1;
        }
        if def.kind == DefKind::ModuleDecl {
            decls.insert(def.qname.as_str());
        }
    }
    let conflicted: BTreeSet<&str> = modules
        .into_iter()
        .filter_map(|(name, n)| (n > 1).then_some(name))
        .collect();
    decls.retain(|name| !conflicted.contains(name));
    let mut aliases: BTreeMap<AliasKey, Vec<&[String]>> = BTreeMap::new();
    for used in &facts.uses {
        if let Some(alias) = &used.alias {
            let bound = aliases
                .entry((used.scope.as_slice(), used.fn_id, alias.as_str()))
                .or_default();
            if !bound.contains(&used.path.as_slice()) {
                bound.push(&used.path);
            }
            if used.cfg {
                // It may not exist in a given build: the name is ambiguous.
                bound.push(&[]);
            }
        }
    }
    FileInfo {
        path,
        facts,
        crate_id,
        module,
        defs,
        decls,
        conflicted,
        shared: false,
        macro_scopes: facts.macro_scopes.iter().map(Vec::as_slice).collect(),
        aliases,
    }
}
