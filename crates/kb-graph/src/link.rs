//! Links the per-file facts of a whole tree into relation claims. It reruns over every file on
//! every build: only the parsing is cached, so a build cannot depend on what was cached before.
//!
//! A module maps to a file by the usual conventions: a crate root is `src/lib.rs` (or
//! `src/main.rs` when there is no lib), `foo.rs` and `foo/mod.rs` are module `foo`. A second
//! `main.rs` next to a `lib.rs` and files outside any `src` root are crates of their own, so
//! anything they name outside the file stays unknown. Re-exports (`pub use`) are not followed.
//! A name is resolved only when exactly one definition matches; otherwise it is unknown.

use crate::layout::{crate_roots, locate};
use crate::rust::{Callee, FileFacts, Lines};
use kb_contract::{CodeRevision, Location, NodeRef, NonEmpty, RelationClaim, Resolution};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const CONFIDENCE_RESOLVED: f64 = 1.0;
pub const CONFIDENCE_UNKNOWN: f64 = 0.0;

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
    def_counts: BTreeMap<&'a str, usize>,
    /// (inline scope, alias) -> the distinct paths a `use` binds it to.
    aliases: BTreeMap<(&'a [String], &'a str), Vec<&'a [String]>>,
}

struct Index<'a> {
    files: BTreeMap<&'a str, FileInfo<'a>>,
    /// crate -> module path -> the files that claim it.
    modules: BTreeMap<String, BTreeMap<Vec<String>, Vec<&'a str>>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Found<'a> {
    Module(&'a str),
    Def(&'a str, String),
    Missing,
    Ambiguous,
}

struct Site<'a, 'b> {
    info: &'b FileInfo<'a>,
    scope: &'b [String],
    impl_type: Option<&'b str>,
}

struct Target {
    kind: &'static str,
    id: String,
    resolution: Resolution,
}

impl Target {
    fn symbol(path: &str, qname: &str) -> Self {
        Self::resolved("symbol", format!("{path}::{qname}"))
    }

    fn module(path: &str) -> Self {
        Self::resolved("module", path.to_owned())
    }

    fn resolved(kind: &'static str, id: String) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Resolved,
        }
    }

    fn unknown(kind: &'static str, id: String) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Unknown,
        }
    }
}

fn file_info<'a>(
    path: &'a str,
    facts: &'a FileFacts,
    roots: &BTreeMap<&str, &str>,
) -> FileInfo<'a> {
    let (crate_id, module) = locate(path, roots);
    let mut def_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for def in &facts.defs {
        *def_counts.entry(def.qname.as_str()).or_default() += 1;
    }
    let mut aliases: BTreeMap<(&[String], &str), Vec<&[String]>> = BTreeMap::new();
    for used in &facts.uses {
        if let Some(alias) = &used.alias {
            let bound = aliases
                .entry((used.scope.as_slice(), alias.as_str()))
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
        def_counts,
        aliases,
    }
}

fn node_ref(kind: &str, id: &str) -> Option<NodeRef> {
    Some(NodeRef {
        kind: NonEmpty::parse(kind).ok()?,
        id: NonEmpty::parse(id).ok()?,
    })
}

fn make_claim(
    path: &str,
    revision: &CodeRevision,
    kind: &str,
    from: Option<NodeRef>,
    to: &Target,
    lines: Lines,
) -> Option<RelationClaim> {
    Some(RelationClaim {
        from: from?,
        to: node_ref(to.kind, &to.id)?,
        relation_type: NonEmpty::parse(kind).ok()?,
        location: Some(Location {
            path: NonEmpty::parse(path).ok()?,
            line_start: lines.start,
            line_end: lines.end,
            revision: revision.clone(),
        }),
        resolution: to.resolution,
        confidence: match to.resolution {
            Resolution::Resolved => CONFIDENCE_RESOLVED,
            _ => CONFIDENCE_UNKNOWN,
        },
    })
}

type SortKey<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, u32, u32);

fn sort_key(claim: &RelationClaim) -> SortKey<'_> {
    let (start, end) = claim
        .location
        .as_ref()
        .map_or((0, 0), |l| (l.line_start.get(), l.line_end.get()));
    (
        claim.relation_type.as_str(),
        claim.from.kind.as_str(),
        claim.from.id.as_str(),
        claim.to.kind.as_str(),
        claim.to.id.as_str(),
        start,
        end,
    )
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
            index
                .modules
                .entry(info.crate_id.clone())
                .or_default()
                .entry(info.module.clone())
                .or_default()
                .push(info.path);
            index.files.insert(info.path, info);
        }
        index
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
            let count = self
                .files
                .get(file)
                .and_then(|f| f.def_counts.get(qname.as_str()));
            return match count {
                Some(1) => Found::Def(file, qname),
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

    /// `Err(explicit)` when nothing matches; `explicit` tells if the path named its anchor.
    fn resolve(&self, site: &Site, segs: &[String]) -> Result<Found<'a>, bool> {
        let Some((absolute, explicit)) = Self::anchor(site, segs) else {
            return Err(true);
        };
        match self.lookup(&site.info.crate_id, &absolute) {
            Found::Missing => Err(explicit),
            found => Ok(found),
        }
    }

    fn import_target(&self, site: &Site, path: &[String]) -> Target {
        match self.resolve(site, path) {
            Ok(Found::Def(file, _) | Found::Module(file)) => Target::module(file),
            _ => Target::unknown("external", path.join("::")),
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
            Some(Ok(Found::Def(file, qname))) => Target::symbol(file, &qname),
            _ => Target::unknown("name", name.to_owned()),
        }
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
        } else if let Some(bound) = site.info.aliases.get(&(site.scope, head)) {
            let [path] = bound.as_slice() else {
                return unknown();
            };
            full.splice(..1, path.iter().cloned());
        }
        match self.resolve(site, &full) {
            Ok(Found::Def(file, qname)) => Target::symbol(file, &qname),
            Err(false) if full.len() > 1 => Target::unknown("external", full.join("::")),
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
                impl_type: None,
            };
            let target = self.import_target(&site, &used.path);
            out.extend(emit("imports", file(), &target, used.lines));
        }
        for call in &info.facts.calls {
            let site = Site {
                info,
                scope: &call.scope,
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
