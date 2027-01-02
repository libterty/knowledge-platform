//! The linker for JavaScript and TypeScript files. It reads only the facts of `script.rs`, and it
//! runs over the whole tree on every build, like the Rust linker.
//!
//! A module is a file. A relative specifier (`./x`, `../y/z.js`) names the one file of the tree
//! that is that path, or has it plus one of the extensions `.ts .tsx .js .jsx .mjs .cjs`, or is
//! its `index.*`; a specifier that ends in `.js` also names the `.ts` or `.tsx` file of that name,
//! as TypeScript's ESM projects write it. When no file matches, or more than one does, the
//! import is unknown. A specifier that is not relative is a package (`react`, `node:fs`, a
//! `tsconfig` path alias) and is `external`: no `tsconfig.json`, `package.json` or bundler
//! setting is read.
//!
//! A call resolves to a function only when the file says which one, and only one: the name is a
//! function defined at the top of the same file, or it is imported (`import { f }`, `import f`,
//! or `ns.f` of `import * as ns`) from a file of the tree that exports it under that name, and the
//! name there is a top-level function defined once in that file. Re-exports are not followed;
//! nor are `require`, class members, `this.m()` or `Class.m()`. Anything not provably resolved is
//! unknown, as in Rust.
//!
//! The literals of a file that name a contract file of the tree (`contract.rs`) give `references`
//! claims, as in Rust.

use super::Facts;
use super::contract::{Contracts, dir_of, fold};
use crate::claim::{Target, make_claim, node_ref, rule, sort_key};
use crate::facts::{
    Callee, DefKind, EventRole, FileFacts, ImportBinding, Lines, Origin, ScriptFacts,
};
use kb_contract::{CodeRevision, NodeRef, RelationClaim, Resolution};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const EXTENSIONS: [&str; 6] = ["ts", "tsx", "js", "jsx", "mjs", "cjs"];
/// A specifier that ends like this may name the TypeScript file the compiler turns into it. `.mjs`
/// and `.cjs` come from `.mts` and `.cts`, which are not read.
const TS_OF: [(&str, &[&str]); 2] = [(".js", &[".ts", ".tsx"]), (".jsx", &[".tsx"])];

pub(super) struct ScriptInfo<'a> {
    path: &'a str,
    facts: &'a FileFacts,
    script: &'a ScriptFacts,
    /// Top-level function name -> how many definitions have it, and whether a call may reach it.
    functions: HashMap<&'a str, (usize, bool)>,
    /// Local name -> the imports that bind it, as (specifier, what it binds).
    bound: HashMap<&'a str, Vec<(&'a str, &'a ImportBinding)>>,
    /// Exported name -> the local names it is exported for.
    exports: HashMap<&'a str, Vec<&'a str>>,
}

/// Where a specifier leads.
enum Module<'a> {
    File(&'a str),
    External,
    Missing,
}

pub(super) struct Scripts<'a> {
    files: BTreeMap<&'a str, ScriptInfo<'a>>,
    /// Every script path of the tree, including the ones that gave no facts.
    all: &'a BTreeSet<String>,
    contracts: &'a Contracts<'a>,
}

impl<'a> ScriptInfo<'a> {
    fn new(path: &'a str, facts: &'a FileFacts, script: &'a ScriptFacts) -> Self {
        let mut functions: HashMap<&str, (usize, bool)> = HashMap::new();
        for def in &facts.defs {
            if def.kind == DefKind::Function && def.origin == Origin::Free {
                functions
                    .entry(def.qname.as_str())
                    .or_insert((0, !def.cfg))
                    .0 += 1;
            }
        }
        let mut bound: HashMap<&str, Vec<(&str, &ImportBinding)>> = HashMap::new();
        for import in &script.imports {
            match &import.bound {
                ImportBinding::Named { local, .. }
                | ImportBinding::Default { local }
                | ImportBinding::Namespace { local } => {
                    bound
                        .entry(local.as_str())
                        .or_default()
                        .push((import.spec.as_str(), &import.bound));
                }
                ImportBinding::Nothing => {}
            }
        }
        let mut exports: HashMap<&str, Vec<&str>> = HashMap::new();
        for export in &script.exports {
            exports
                .entry(export.name.as_str())
                .or_default()
                .push(export.local.as_str());
        }
        Self {
            path,
            facts,
            script,
            functions,
            bound,
            exports,
        }
    }

    /// The top-level function `name` of this file that a call from outside may reach, when
    /// it is exported under `exported` exactly once.
    fn callable_export(&self, exported: &str) -> Option<&'a str> {
        let [local] = self.exports.get(exported)?.as_slice() else {
            return None;
        };
        match self.functions.get(local) {
            Some(&(1, true)) => Some(local),
            _ => None,
        }
    }
}

impl<'a> Scripts<'a> {
    pub(super) fn new(
        files: &'a Facts,
        all: &'a BTreeSet<String>,
        contracts: &'a Contracts<'a>,
    ) -> Self {
        let files = files
            .iter()
            .filter_map(|(path, facts)| {
                let script = facts.script.as_ref()?;
                Some((path.as_str(), ScriptInfo::new(path, facts, script)))
            })
            .collect();
        Self {
            files,
            all,
            contracts,
        }
    }

    /// The claims of every script file, by path.
    pub(super) fn own_claims(
        &self,
        revision: &CodeRevision,
    ) -> BTreeMap<String, Vec<RelationClaim>> {
        self.files
            .values()
            .map(|info| (info.path.to_owned(), self.claims(info, revision)))
            .collect()
    }

    /// Where `spec` leads from the file at `from`.
    fn module(&self, from: &str, spec: &str) -> Module<'a> {
        let relative =
            spec.starts_with("./") || spec.starts_with("../") || matches!(spec, "." | "..");
        if !relative {
            return Module::External;
        }
        let Some(base) = fold(dir_of(from), spec) else {
            return Module::Missing;
        };
        // A specifier that names a directory only ever leads to its `index`.
        let directory = matches!(spec, "." | "..")
            || spec.ends_with(['/'])
            || spec.ends_with("/.")
            || spec.ends_with("/..");
        let mut candidates = Vec::new();
        if !directory {
            candidates.push(base.clone());
            candidates.extend(EXTENSIONS.iter().map(|ext| format!("{base}.{ext}")));
            for (suffix, exts) in TS_OF {
                if let Some(stem) = base.strip_suffix(suffix) {
                    candidates.extend(exts.iter().map(|ext| format!("{stem}{ext}")));
                }
            }
        }
        // A directory specifier may be the repository root, whose path is empty.
        let prefix = if base.is_empty() {
            String::new()
        } else {
            format!("{base}/")
        };
        candidates.extend(EXTENSIONS.iter().map(|ext| format!("{prefix}index.{ext}")));
        // A file that was refused or skipped still is the file: it makes the specifier ambiguous.
        let mut found: Vec<&str> = candidates
            .iter()
            .map(String::as_str)
            .filter(|c| self.all.contains(*c))
            .collect();
        found.sort_unstable();
        found.dedup();
        match found.as_slice() {
            [one] => self
                .files
                .get_key_value(*one)
                .map_or(Module::Missing, |(k, _)| Module::File(k)),
            _ => Module::Missing,
        }
    }

    fn import_target(&self, from: &str, spec: &str) -> Target {
        match self.module(from, spec) {
            Module::File(file) => Target::module(file, rule::IMPORT),
            Module::External => Target::unknown("external", spec.to_owned(), rule::EXTERNAL_PATH),
            Module::Missing => Target::unknown("name", spec.to_owned(), rule::UNKNOWN_NAME),
        }
    }

    /// The function `exported` of the module `spec` names, or why it is not one.
    fn through_import(
        &self,
        info: &ScriptInfo,
        spec: &str,
        exported: &str,
        by: &'static str,
    ) -> Target {
        match self.module(info.path, spec) {
            Module::File(file) => {
                let found = self
                    .files
                    .get(file)
                    .and_then(|target| Some((target.path, target.callable_export(exported)?)));
                match found {
                    Some((path, local)) => Target::symbol(path, local, by),
                    None => Target::unknown("name", exported.to_owned(), rule::UNKNOWN_NAME),
                }
            }
            Module::External => Target::unknown(
                "external",
                format!("{spec}::{exported}"),
                rule::EXTERNAL_PATH,
            ),
            Module::Missing => Target::unknown("name", exported.to_owned(), rule::UNKNOWN_NAME),
        }
    }

    fn call_target(&self, info: &ScriptInfo, callee: &Callee) -> Target {
        let unknown = |name: &str| Target::unknown("name", name.to_owned(), rule::UNKNOWN_NAME);
        match callee {
            Callee::Member { name } => unknown(name),
            Callee::Path(segs) => match segs.as_slice() {
                [name] => self.named_call(info, name),
                [head, name] => match info.bound.get(head.as_str()).map(Vec::as_slice) {
                    Some([(spec, ImportBinding::Namespace { .. })]) => {
                        self.through_import(info, spec, name, rule::MODULE_PATH)
                    }
                    _ => unknown(name),
                },
                _ => unknown(segs.last().map_or("", String::as_str)),
            },
        }
    }

    /// `f()`: a function of this file, or an import of one.
    fn named_call(&self, info: &ScriptInfo, name: &str) -> Target {
        let unknown = || Target::unknown("name", name.to_owned(), rule::UNKNOWN_NAME);
        let defined = info.functions.get(name);
        match (info.bound.get(name).map(Vec::as_slice), defined) {
            (None, Some(&(1, true))) => Target::symbol(info.path, name, rule::SAME_MODULE),
            (Some([(spec, ImportBinding::Named { name: imported, .. })]), None) => {
                self.through_import(info, spec, imported, rule::USE_ALIAS)
            }
            (Some([(spec, ImportBinding::Default { .. })]), None) => {
                self.through_import(info, spec, "default", rule::USE_ALIAS)
            }
            _ => unknown(),
        }
    }

    fn event_claims(&self, info: &ScriptInfo, revision: &CodeRevision) -> Vec<RelationClaim> {
        let mut out = Vec::new();
        for event in &info.facts.events {
            let call = &event.call;
            if self.call_target(info, &call.callee).resolution == Resolution::Resolved {
                continue;
            }
            let target = match &event.name {
                Some(name) => Target::event(name),
                None => {
                    let text = match &call.callee {
                        Callee::Path(segs) => segs.last().cloned().unwrap_or_default(),
                        Callee::Member { name } => name.clone(),
                    };
                    Target::unknown("name", text, rule::EVENT_DYNAMIC)
                }
            };
            let kind = match event.role {
                EventRole::Publish => "publishes",
                EventRole::Subscribe => "subscribes",
            };
            let from = caller_node(info, call.caller);
            out.extend(make_claim(
                info.path, revision, kind, from, &target, call.lines,
            ));
        }
        out
    }

    fn claims(&self, info: &ScriptInfo, revision: &CodeRevision) -> Vec<RelationClaim> {
        let emit = |kind: &str, from, to: &Target, lines: Lines| {
            make_claim(info.path, revision, kind, from, to, lines)
        };
        let mut out = Vec::new();
        for def in &info.facts.defs {
            out.extend(emit(
                "defines",
                node_ref("file", info.path),
                &Target::symbol(info.path, &def.qname, rule::DEFINE),
                def.lines,
            ));
        }
        for import in &info.script.imports {
            let target = self.import_target(info.path, &import.spec);
            out.extend(emit(
                "imports",
                node_ref("file", info.path),
                &target,
                import.lines,
            ));
        }
        for call in &info.facts.calls {
            let from = caller_node(info, call.caller);
            let target = self.call_target(info, &call.callee);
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

/// The symbol a call or an event is in, or the file when it is outside any definition.
fn caller_node(info: &ScriptInfo, caller: Option<usize>) -> Option<NodeRef> {
    match caller.and_then(|id| info.facts.callers.get(id)) {
        Some(qname) => node_ref("symbol", &format!("{}::{qname}", info.path)),
        None => node_ref("file", info.path),
    }
}
