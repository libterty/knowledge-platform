//! Links the per-file facts of a whole tree into relation claims. It reruns over every file on
//! every build: only the parsing is cached, so a build cannot depend on what was cached before.
//!
//! A module maps to a file by the conventions of `layout.rs`, and only when its parent declares it
//! with `mod x;`: a file nothing declares is not reachable, so paths into it stay unknown.
//! Re-exports (`pub use`) are not followed. A call resolves only to a function or method, and
//! only when exactly one definition matches; anything not provably resolved is unknown.
//!
//! Paths follow the 2018 edition rules: a path that names no anchor (`crate`, `self`, `super`,
//! a leading `::`) starts at a name in the current module, in `use` declarations and in
//! expressions alike. A leading `::` is always a crate from outside the tree.

use crate::claim::{Target, make_claim, node_ref, sort_key};
use crate::facts::{Callee, DefKind, FileFacts, Lines};
use crate::layout::{crate_roots, locate};
use kb_contract::{CodeRevision, NodeRef, RelationClaim};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub type Facts = BTreeMap<String, Arc<FileFacts>>;

#[must_use]
pub fn link(files: &Facts, revision: &CodeRevision) -> BTreeMap<String, Vec<RelationClaim>> {
    let index = Index::new(files);
    index
        .files
        .values()
        .map(|info| (info.path.to_owned(), index.claims(info, revision)))
        .collect()
}

struct FileInfo<'a> {
    path: &'a str,
    facts: &'a FileFacts,
    crate_id: String,
    module: Vec<String>,
    /// qualified name -> how many definitions have it, and the kind of the first.
    defs: BTreeMap<&'a str, (usize, DefKind)>,
    /// The `mod x;` declarations of this file.
    decls: BTreeSet<&'a str>,
    /// (inline scope, function of a function-local `use`, alias) -> the distinct paths it binds.
    aliases: BTreeMap<AliasKey<'a>, Vec<&'a [String]>>,
}

type AliasKey<'a> = (&'a [String], Option<usize>, &'a str);

struct Index<'a> {
    files: BTreeMap<&'a str, FileInfo<'a>>,
    /// crate -> module path -> the files that claim it.
    modules: BTreeMap<String, BTreeMap<Vec<String>, Vec<&'a str>>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Found<'a> {
    Module(&'a str),
    Def(&'a str, String, DefKind),
    Missing,
    Ambiguous,
}

/// Why a path matched nothing: it was anchored in this crate, or it names something outside.
#[derive(Debug, PartialEq, Eq)]
enum Miss {
    Local,
    Foreign,
}

struct Site<'a, 'b> {
    info: &'b FileInfo<'a>,
    scope: &'b [String],
    fn_id: Option<usize>,
    impl_type: Option<&'b str>,
}

fn file_info<'a>(
    path: &'a str,
    facts: &'a FileFacts,
    roots: &BTreeMap<&str, &str>,
) -> FileInfo<'a> {
    let (crate_id, module) = locate(path, roots);
    let mut defs: BTreeMap<&str, (usize, DefKind)> = BTreeMap::new();
    let mut decls = BTreeSet::new();
    for def in &facts.defs {
        defs.entry(def.qname.as_str()).or_insert((0, def.kind)).0 += 1;
        if def.kind == DefKind::ModuleDecl {
            decls.insert(def.qname.as_str());
        }
    }
    let mut aliases: BTreeMap<AliasKey, Vec<&[String]>> = BTreeMap::new();
    for used in &facts.uses {
        if let Some(alias) = &used.alias {
            let bound = aliases
                .entry((used.scope.as_slice(), used.fn_id, alias.as_str()))
                .or_default();
            if !bound.contains(&used.path.as_slice()) {
                bound.push(&used.path);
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
        aliases,
    }
}

impl<'a> Index<'a> {
    fn new(files: &'a Facts) -> Self {
        let roots = crate_roots(files.keys().map(String::as_str));
        let mut index = Self {
            files: BTreeMap::new(),
            modules: BTreeMap::new(),
        };
        for (path, facts) in files {
            let info = file_info(path, facts, &roots);
            index.files.insert(info.path, info);
        }
        // A parent is registered before its children: it has a shorter module path.
        let mut order: Vec<(usize, &str)> = index
            .files
            .values()
            .map(|i| (i.module.len(), i.path))
            .collect();
        order.sort_unstable();
        for (_, path) in order {
            let Some(info) = index.files.get(path) else {
                continue;
            };
            if index.declared(&info.crate_id, &info.module) {
                let (krate, module) = (info.crate_id.clone(), info.module.clone());
                index
                    .modules
                    .entry(krate)
                    .or_default()
                    .entry(module)
                    .or_default()
                    .push(path);
            }
        }
        index
    }

    /// A crate root is reachable; any other file only if the file of its parent module declares
    /// it with `mod x;` (directly, or inside inline modules).
    fn declared(&self, crate_id: &str, module: &[String]) -> bool {
        let Some((last, parent)) = module.split_last() else {
            return true;
        };
        let Some(modules) = self.modules.get(crate_id) else {
            return false;
        };
        for k in (0..=parent.len()).rev() {
            let Some(files) = parent.get(..k).and_then(|p| modules.get(p)) else {
                continue;
            };
            let inline = parent.get(k..).unwrap_or_default();
            let qname = [inline, std::slice::from_ref(last)].concat().join("::");
            return files.iter().any(|f| {
                self.files
                    .get(f)
                    .is_some_and(|i| i.decls.contains(qname.as_str()))
            });
        }
        false
    }

    /// `segs` is a path from the crate root. The longest prefix that is a module file decides
    /// the file; the rest names a definition in it.
    fn lookup(&self, crate_id: &str, segs: &[String]) -> Found<'a> {
        let Some(modules) = self.modules.get(crate_id) else {
            return Found::Missing;
        };
        for k in (0..=segs.len()).rev() {
            let Some(files) = segs.get(..k).and_then(|prefix| modules.get(prefix)) else {
                continue;
            };
            let [file] = files.as_slice() else {
                return Found::Ambiguous;
            };
            let rest = segs.get(k..).unwrap_or_default();
            if rest.is_empty() {
                return Found::Module(file);
            }
            let qname = rest.join("::");
            let found = self
                .files
                .get(file)
                .and_then(|f| f.defs.get(qname.as_str()));
            return match found {
                Some(&(1, kind)) => Found::Def(file, qname, kind),
                Some(_) => Found::Ambiguous,
                None => Found::Missing,
            };
        }
        Found::Missing
    }

    /// The path from the crate root, and whether the path named its own anchor
    /// (`crate`, `self`, `super`). Without one it is relative to the current module.
    fn anchor(site: &Site, segs: &[String]) -> Option<(Vec<String>, bool)> {
        let head = segs.first().map(String::as_str);
        let mut at = if head == Some("crate") {
            Vec::new()
        } else {
            [site.info.module.clone(), site.scope.to_vec()].concat()
        };
        let mut rest = segs;
        match head {
            Some("crate" | "self") => rest = segs.get(1..)?,
            Some("super") => {
                while rest.first().is_some_and(|s| s == "super") {
                    at.pop()?;
                    rest = rest.get(1..)?;
                }
            }
            _ => {}
        }
        at.extend_from_slice(rest);
        Some((at, matches!(head, Some("crate" | "self" | "super"))))
    }

    /// Whether the first segment names something in the current module: a child module, or an
    /// item defined there. Such a path is anchored in this crate even when it matches nothing.
    fn local_head(&self, site: &Site, head: &str) -> bool {
        let mut at = [site.info.module.clone(), site.scope.to_vec()].concat();
        at.push(head.to_owned());
        let module = self
            .modules
            .get(&site.info.crate_id)
            .is_some_and(|m| m.contains_key(&at));
        let qname = [site.scope, std::slice::from_ref(&head.to_owned())]
            .concat()
            .join("::");
        module || site.info.defs.contains_key(qname.as_str())
    }

    fn resolve(&self, site: &Site, segs: &[String]) -> Result<Found<'a>, Miss> {
        let head = segs.first().map_or("", String::as_str);
        if head.is_empty() {
            return Err(Miss::Foreign);
        }
        let Some((absolute, explicit)) = Self::anchor(site, segs) else {
            return Err(Miss::Local);
        };
        match self.lookup(&site.info.crate_id, &absolute) {
            Found::Missing if explicit || self.local_head(site, head) => Err(Miss::Local),
            Found::Missing => Err(Miss::Foreign),
            found => Ok(found),
        }
    }

    fn import_target(&self, site: &Site, path: &[String]) -> Target {
        match self.resolve(site, path) {
            Ok(Found::Def(file, ..) | Found::Module(file)) => Target::module(file),
            Err(Miss::Foreign) => Target::unknown("external", path.join("::")),
            _ => Target::unknown("name", path.join("::")),
        }
    }

    fn call_target(&self, site: &Site, callee: &Callee) -> Target {
        match callee {
            Callee::Member {
                on_self: true,
                name,
            } => self.self_method(site, name),
            Callee::Member { name, .. } => Target::unknown("name", name.clone()),
            Callee::Path(segs) => self.path_call(site, segs),
        }
    }

    fn self_method(&self, site: &Site, name: &str) -> Target {
        let found = site
            .impl_type
            .map(|ty| self.resolve(site, &[ty.to_owned(), name.to_owned()]));
        match found {
            Some(Ok(Found::Def(file, qname, DefKind::Function))) => Target::symbol(file, &qname),
            _ => Target::unknown("name", name.to_owned()),
        }
    }

    /// The paths a name is bound to by a `use`: the function's own first, then the module's.
    fn bound<'s>(site: &'s Site, name: &'s str) -> Option<&'s Vec<&'s [String]>> {
        let aliases = &site.info.aliases;
        let own = site
            .fn_id
            .and_then(|id| aliases.get(&(site.scope, Some(id), name)));
        own.or_else(|| aliases.get(&(site.scope, None, name)))
    }

    fn path_call(&self, site: &Site, segs: &[String]) -> Target {
        let text = segs.join("::");
        let unknown = || Target::unknown("name", text.clone());
        let mut full = segs.to_vec();
        let head = segs.first().map_or("", String::as_str);
        if head == "Self" {
            match (site.impl_type, full.first_mut()) {
                (Some(ty), Some(first)) => ty.clone_into(first),
                _ => return unknown(),
            }
        } else if let Some(bound) = Self::bound(site, head) {
            let [path] = bound.as_slice() else {
                return unknown();
            };
            full.splice(..1, path.iter().cloned());
        }
        match self.resolve(site, &full) {
            Ok(Found::Def(file, qname, DefKind::Function)) => Target::symbol(file, &qname),
            Err(Miss::Foreign) if full.len() > 1 => Target::unknown("external", full.join("::")),
            _ => unknown(),
        }
    }

    fn claims(&self, info: &FileInfo, revision: &CodeRevision) -> Vec<RelationClaim> {
        let emit = |kind: &str, from: Option<NodeRef>, to: &Target, lines: Lines| {
            make_claim(info.path, revision, kind, from, to, lines)
        };
        let file = || node_ref("file", info.path);
        let mut out = Vec::new();
        for def in &info.facts.defs {
            out.extend(emit(
                "defines",
                file(),
                &Target::symbol(info.path, &def.qname),
                def.lines,
            ));
        }
        for used in &info.facts.uses {
            let site = Site {
                info,
                scope: &used.scope,
                fn_id: used.fn_id,
                impl_type: None,
            };
            let target = self.import_target(&site, &used.path);
            out.extend(emit("imports", file(), &target, used.lines));
        }
        for call in &info.facts.calls {
            let site = Site {
                info,
                scope: &call.scope,
                fn_id: call.fn_id,
                impl_type: call.impl_type.as_deref(),
            };
            let from = match &call.caller {
                Some(qname) => node_ref("symbol", &format!("{}::{qname}", info.path)),
                None => file(),
            };
            let target = self.call_target(&site, &call.callee);
            out.extend(emit("calls", from, &target, call.lines));
        }
        out.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
        out.dedup_by(|a, b| sort_key(a) == sort_key(b));
        out
    }
}
