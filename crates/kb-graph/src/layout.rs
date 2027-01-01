//! Where a file sits in its crate: which crate, and which module path inside it.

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

/// The crate a file belongs to and its module path inside it.
pub fn locate(path: &str, roots: &BTreeMap<&str, &str>) -> (String, Vec<String>) {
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
        assert_eq!(at("x/src/bin/t.rs").1, ["bin", "t"]);
        assert_eq!(at("tools/run.rs"), ("tools/run.rs".into(), vec![]));
    }
}
