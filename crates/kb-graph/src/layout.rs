//! Where a file sits: which crate, and which module path inside it.
//!
//! A crate root is `src/lib.rs` (or `src/main.rs` when there is no lib), `src/bin/<name>.rs` or
//! `src/bin/<name>/main.rs`. Any other file under a root's directory is a module by the usual
//! conventions (`foo.rs`, `foo/mod.rs`); whether it is reachable is decided by the index, which
//! checks that its parent declares it. A second `main.rs` next to a `lib.rs` and files outside
//! any `src` root are crates of their own.

use std::collections::BTreeMap;

/// Crate root directories (`src`, `x/src`) -> their root file.
pub fn crate_roots<'a>(paths: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, &'a str> {
    let mut roots = BTreeMap::new();
    for path in paths {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if (dir == "src" || dir.ends_with("/src")) && matches!(name, "lib.rs" | "main.rs") {
            let root = roots.entry(dir).or_insert(path);
            if name == "lib.rs" {
                *root = path;
            }
        }
    }
    roots
}

fn module_of(rel: &str) -> Option<Vec<String>> {
    let mut segs: Vec<String> = rel
        .strip_suffix(".rs")?
        .split('/')
        .map(str::to_owned)
        .collect();
    if segs.last().is_some_and(|s| s == "mod") {
        segs.pop();
    }
    let entry_point = matches!(segs.as_slice(), [only] if only == "lib" || only == "main");
    (!segs.is_empty() && !entry_point).then_some(segs)
}

/// `[x/]src/bin/<name>.rs` is a crate of its own; so is `[x/]src/bin/<name>/main.rs` with the
/// files below `<name>/`.
fn bin_crate(path: &str) -> Option<(String, Vec<String>)> {
    let at = path.find("src/bin/")?;
    if at != 0 && !path.get(..at)?.ends_with('/') {
        return None;
    }
    let start = at + "src/bin/".len();
    let rest = path.get(start..)?;
    let Some((name, rel)) = rest.split_once('/') else {
        return rest.ends_with(".rs").then(|| (path.to_owned(), Vec::new()));
    };
    let crate_dir = path.get(..start + name.len())?.to_owned();
    if rel == "main.rs" {
        return Some((crate_dir, Vec::new()));
    }
    let module = module_of(rel)?;
    Some((crate_dir, module))
}

/// The crate a file belongs to and its module path inside it. An empty module path is a crate
/// root.
pub fn locate(path: &str, roots: &BTreeMap<&str, &str>) -> (String, Vec<String>) {
    if let Some(found) = bin_crate(path) {
        return found;
    }
    let mut dir = path.rsplit_once('/').map(|(d, _)| d);
    while let Some(d) = dir {
        if let Some(root_file) = roots.get(d) {
            if *root_file == path {
                return (d.to_owned(), Vec::new());
            }
            let module = path
                .strip_prefix(d)
                .and_then(|r| r.strip_prefix('/'))
                .and_then(module_of);
            return match module {
                Some(module) => (d.to_owned(), module),
                None => (path.to_owned(), Vec::new()),
            };
        }
        dir = d.rsplit_once('/').map(|(parent, _)| parent);
    }
    (path.to_owned(), Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_map_to_modules_by_convention() {
        let paths = [
            "src/lib.rs",
            "src/main.rs",
            "src/a.rs",
            "src/b/mod.rs",
            "src/b/c.rs",
            "x/src/main.rs",
            "x/src/bin/t.rs",
            "x/src/bin/tool/main.rs",
            "x/src/bin/tool/util.rs",
            "tools/run.rs",
        ];
        let roots = crate_roots(paths.into_iter());
        let at = |p| locate(p, &roots);
        assert_eq!(at("src/lib.rs"), ("src".into(), vec![]));
        assert_eq!(at("src/main.rs"), ("src/main.rs".into(), vec![]));
        assert_eq!(at("src/a.rs"), ("src".into(), vec!["a".into()]));
        assert_eq!(at("src/b/mod.rs"), ("src".into(), vec!["b".into()]));
        assert_eq!(
            at("src/b/c.rs"),
            ("src".into(), vec!["b".into(), "c".into()])
        );
        assert_eq!(at("x/src/main.rs"), ("x/src".into(), vec![]));
        assert_eq!(at("x/src/bin/t.rs"), ("x/src/bin/t.rs".into(), vec![]));
        assert_eq!(
            at("x/src/bin/tool/main.rs"),
            ("x/src/bin/tool".into(), vec![])
        );
        assert_eq!(
            at("x/src/bin/tool/util.rs"),
            ("x/src/bin/tool".into(), vec!["util".into()])
        );
        assert_eq!(at("tools/run.rs"), ("tools/run.rs".into(), vec![]));
    }
}
