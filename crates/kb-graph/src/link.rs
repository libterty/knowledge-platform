//! Links the per-file facts of a whole tree into relation claims. It reruns over every file on
//! every build: only the parsing is cached, so a build cannot depend on what was cached before.
//!
//! A module maps to a file by the conventions of `layout.rs`, and only when its parent declares it
//! with `mod x;`: a file nothing declares is not reachable, so paths into it stay unknown.
//! Re-exports (`pub use`) are not followed. A call resolves only to a free function or an inherent
//! method, and only when exactly one definition matches; anything not provably resolved is
//! unknown. Trait methods never resolve, and `self.m()` or `Self::m()` resolves only when no trait
//! in the tree has a method `m`.
//!
//! Paths follow the 2018 edition rules: a path that names no anchor (`crate`, `self`, `super`,
//! a leading `::`) starts at a name in the current module, in `use` declarations and in
//! expressions alike. A leading `::` is always a crate from outside the tree.

use crate::claim::{Target, make_claim, node_ref, rule, sort_key};
use crate::facts::{Callee, EventRole, FileFacts, Lines, Origin};
use crate::layout::crate_roots;
use kb_contract::{CodeRevision, NodeRef, RelationClaim, Resolution};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub type Facts = BTreeMap<String, Arc<FileFacts>>;

/// The claims of the Rust files in `files`, of the JavaScript and TypeScript files in `scripts`
/// and of the contract files in `contracts`, by path.
#[must_use]
pub fn link(
    files: &Facts,
    scripts: &Facts,
    script_paths: &BTreeSet<String>,
    contracts: &Facts,
    revision: &CodeRevision,
) -> BTreeMap<String, Vec<RelationClaim>> {
    let index = Index::new(files, contracts);
    let mut claims: BTreeMap<String, Vec<RelationClaim>> = index
        .files
        .values()
        .map(|info| (info.path.to_owned(), index.claims(info, revision)))
        .collect();
    claims.extend(Scripts::new(scripts, script_paths, &index.contracts).own_claims(revision));
    claims.extend(index.contracts.own_claims(revision));
    claims
}

mod contract;
use contract::Contracts;

mod script;
use script::Scripts;

mod info;
use info::{FileInfo, file_info};

struct Index<'a> {
    files: BTreeMap<&'a str, FileInfo<'a>>,
    /// crate -> module path -> the files that claim it.
    modules: BTreeMap<String, BTreeMap<Vec<String>, Vec<&'a str>>>,
    /// Names of methods that any trait declares or implements in the tree.
    trait_methods: BTreeSet<&'a str>,
    contracts: Contracts<'a>,
}

#[derive(Debug, PartialEq, Eq)]
enum Found<'a> {
    Module(&'a str),
    /// The file, the qualified name, and whether a call may resolve to it.
    Def(&'a str, String, bool),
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

impl<'a> Index<'a> {
    fn new(files: &'a Facts, contracts: &'a Facts) -> Self {
        let roots = crate_roots(files.keys().map(String::as_str));
        let mut index = Self {
            files: BTreeMap::new(),
            modules: BTreeMap::new(),
            trait_methods: BTreeSet::new(),
            contracts: Contracts::new(contracts),
        };
        for (path, facts) in files {
            let info = file_info(path, facts, &roots);
            index.files.insert(info.path, info);
        }
        index.mark_shared(&roots);
        let traits = files
            .values()
            .flat_map(|f| f.defs.iter())
            .filter(|d| matches!(d.origin, Origin::TraitBody | Origin::TraitImpl));
        index.trait_methods = traits
            .map(|d| d.qname.rsplit("::").next().unwrap_or(&d.qname))
            .collect();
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

    /// A file that the `lib.rs` and the `main.rs` of one directory both declare belongs to two
    /// crates: a path that starts at the crate root is not the same item in both.
    fn mark_shared(&mut self, roots: &BTreeMap<&str, &str>) {
        let mut shared: Vec<(String, String)> = Vec::new();
        for dir in roots.keys() {
            let main = format!("{dir}/main.rs");
            let lib = format!("{dir}/lib.rs");
            let (Some(m), Some(_)) = (self.files.get(main.as_str()), self.files.get(lib.as_str()))
            else {
                continue;
            };
            shared.extend(
                m.decls
                    .iter()
                    .filter(|name| !name.contains("::"))
                    .map(|name| ((*dir).to_owned(), (*name).to_owned())),
            );
        }
        for info in self.files.values_mut() {
            info.shared = info.module.first().is_some_and(|first| {
                shared
                    .iter()
                    .any(|(dir, name)| *dir == info.crate_id && name == first)
            });
        }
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
            let info = self.files.get(file);
            let through_conflict = (1..rest.len()).any(|i| {
                let parent = rest.get(..i).unwrap_or_default().join("::");
                info.is_some_and(|f| f.conflicted.contains(parent.as_str()))
            });
            if through_conflict {
                return Found::Ambiguous;
            }
            let found = info.and_then(|f| f.defs.get(qname.as_str()));
            return match found {
                Some(&(1, callable)) => Found::Def(file, qname, callable),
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
        if site.info.shared && matches!(head, Some("crate" | "super")) {
            return None;
        }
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
            Ok(Found::Def(file, ..) | Found::Module(file)) => Target::module(file, rule::IMPORT),
            Err(Miss::Foreign) => Target::unknown("external", path.join("::"), rule::EXTERNAL_PATH),
            _ => Target::unknown("name", path.join("::"), rule::UNKNOWN_NAME),
        }
    }

    fn call_target(&self, site: &Site, callee: &Callee) -> Target {
        match callee {
            Callee::Member { name } => Target::unknown("name", name.clone(), rule::UNKNOWN_NAME),
            Callee::Path(segs) => self.path_call(site, segs),
        }
    }

    /// The paths a name is bound to by a `use`: the function's own first, then the module's.
    /// The flag is set for the module's.
    fn bound<'s>(site: &'s Site, name: &'s str) -> Option<(&'s Vec<&'s [String]>, bool)> {
        let aliases = &site.info.aliases;
        let own = site
            .fn_id
            .and_then(|id| aliases.get(&(site.scope, Some(id), name)));
        own.map(|paths| (paths, false)).or_else(|| {
            aliases
                .get(&(site.scope, None, name))
                .map(|paths| (paths, true))
        })
    }

    /// Whether the module defines something called `name` itself, next to a `use` of that name.
    fn defined_here(site: &Site, name: &str) -> bool {
        let qname = [site.scope, std::slice::from_ref(&name.to_owned())]
            .concat()
            .join("::");
        site.info.defs.contains_key(qname.as_str())
    }

    fn path_call(&self, site: &Site, segs: &[String]) -> Target {
        let text = segs.join("::");
        let unknown = || Target::unknown("name", text.clone(), rule::UNKNOWN_NAME);
        let mut full = segs.to_vec();
        let head = segs.first().map_or("", String::as_str);
        let mut relative = !matches!(head, "crate" | "self" | "super");
        // The rule that resolves the call, when it resolves.
        let mut by = match head {
            "crate" => rule::CRATE_PATH,
            "self" | "super" => rule::MODULE_PATH,
            _ if segs.len() > 1 => rule::MODULE_PATH,
            _ => rule::SAME_MODULE,
        };
        if head == "Self" {
            by = rule::SELF_TYPE;
            let method = segs.last().map_or("", String::as_str);
            match (site.impl_type, full.first_mut()) {
                (Some(ty), Some(first)) if !self.trait_methods.contains(method) => {
                    ty.clone_into(first);
                }
                _ => return unknown(),
            }
        } else if let Some((bound, in_module)) = Self::bound(site, head) {
            let [path] = bound.as_slice() else {
                return unknown();
            };
            if in_module && Self::defined_here(site, head) {
                return unknown();
            }
            full.splice(..1, path.iter().cloned());
            relative = false;
            by = rule::USE_ALIAS;
        }
        match self.resolve(site, &full) {
            // A macro in this scope may define items that hide or replace the one found.
            Ok(Found::Def(file, _, _))
                if relative
                    && file == site.info.path
                    && site.info.macro_scopes.contains(site.scope) =>
            {
                unknown()
            }
            Ok(Found::Def(file, qname, true)) => Target::symbol(file, &qname, by),
            Err(Miss::Foreign) if full.len() > 1 => {
                Target::unknown("external", full.join("::"), rule::EXTERNAL_PATH)
            }
            _ => unknown(),
        }
    }

    /// `publishes` and `subscribes` claims of the event calls of one file. They never resolve:
    /// a literal name is inferred, and any other first argument is unknown. A call that the
    /// linker resolves to a function of this crate is not an event call.
    fn event_claims(&self, info: &FileInfo, revision: &CodeRevision) -> Vec<RelationClaim> {
        let mut out = Vec::new();
        for event in &info.facts.events {
            let call = &event.call;
            let site = Site {
                info,
                scope: &call.scope,
                fn_id: call.fn_id,
                impl_type: call.impl_type.as_deref(),
            };
            let called = self.call_target(&site, &call.callee);
            if called.resolution == Resolution::Resolved {
                continue;
            }
            let from = match call.caller.and_then(|id| info.facts.callers.get(id)) {
                Some(qname) => node_ref("symbol", &format!("{}::{qname}", info.path)),
                None => node_ref("file", info.path),
            };
            let target = match &event.name {
                Some(name) => Target::event(name),
                None => {
                    let text = match &call.callee {
                        Callee::Path(segs) => segs.join("::"),
                        Callee::Member { name } => name.clone(),
                    };
                    Target::unknown("name", text, rule::EVENT_DYNAMIC)
                }
            };
            let kind = match event.role {
                EventRole::Publish => "publishes",
                EventRole::Subscribe => "subscribes",
            };
            out.extend(make_claim(
                info.path, revision, kind, from, &target, call.lines,
            ));
        }
        out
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
                &Target::symbol(info.path, &def.qname, rule::DEFINE),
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
            let target = if used.opaque {
                Target::unknown("name", used.path.join("::"), rule::UNKNOWN_NAME)
            } else {
                self.import_target(&site, &used.path)
            };
            out.extend(emit("imports", file(), &target, used.lines));
        }
        for call in &info.facts.calls {
            let site = Site {
                info,
                scope: &call.scope,
                fn_id: call.fn_id,
                impl_type: call.impl_type.as_deref(),
            };
            let from = match call.caller.and_then(|id| info.facts.callers.get(id)) {
                Some(qname) => node_ref("symbol", &format!("{}::{qname}", info.path)),
                None => file(),
            };
            let target = self.call_target(&site, &call.callee);
            out.extend(emit("calls", from, &target, call.lines));
        }
        out.extend(self.event_claims(info, revision));
        out.extend(
            self.contracts
                .literal_claims(info.path, info.facts, revision),
        );
        out.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
        out.dedup_by(|a, b| sort_key(a) == sort_key(b));
        out
    }
}
