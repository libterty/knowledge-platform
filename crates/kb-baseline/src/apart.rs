//! Keeps the prepared output away from the cases, which hold the answers (`labels.json`,
//! `external.json`).

use std::path::Path;

use crate::error::Error;

/// The output must not sit inside the cases (next to `labels.json` and `external.json`) or around
/// them: whoever is handed the output directory must not be able to reach the answers.
/// `out_dir` is where the output will resolve (see `planned_path` in `prepare`). Each case path is
/// compared twice: by canonical path, and by file identity, because one directory can have several
/// canonical strings (macOS firmlinks such as `/System/Volumes/Data/...`, bind mounts).
pub fn apart_from_cases<'p>(
    out_dir: &Path,
    case_paths: impl Iterator<Item = &'p Path>,
) -> Result<(), Error> {
    for path in case_paths {
        let cases = path
            .canonicalize()
            .map_err(|err| Error::new(path.display(), err))?;
        let by_name = out_dir.starts_with(&cases) || cases.starts_with(out_dir);
        let by_identity =
            encloses(out_dir, &cases) || (out_dir.exists() && encloses(&cases, out_dir));
        if by_name || by_identity {
            return Err(Error::new(
                out_dir.display(),
                "the output directory must not be inside a case or the cases directory, or contain them",
            ));
        }
    }
    Ok(())
}

/// Whether `inner` is `outer` or lies below it, judged by file identity: `outer` is the same file
/// as `inner` or as any existing ancestor of `inner`.
/// `inner` need not exist yet: only its existing ancestors are compared. Without a file identity
/// to compare (not unix), this is `false` and the canonical-path check stands alone.
pub fn encloses(inner: &Path, outer: &Path) -> bool {
    inner.ancestors().any(|ancestor| same_file(ancestor, outer))
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_a: &Path, _b: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::encloses;

    #[allow(clippy::expect_used)]
    /// `real/dir/sub` and `link` (a link to `real`), under a canonical temporary root.
    fn tree() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canon");
        std::fs::create_dir_all(root.join("real/dir/sub")).expect("mkdir");
        std::fs::create_dir(root.join("other")).expect("mkdir");
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
        (dir, root)
    }

    #[test]
    fn a_path_below_another_name_of_the_same_directory_is_enclosed() {
        let (_dir, root) = tree();
        assert!(encloses(&root.join("link/dir/sub"), &root.join("real/dir")));
        assert!(encloses(&root.join("real/dir"), &root.join("link/dir")));
        assert!(encloses(&root.join("real/dir/sub"), &root.join("link")));
    }

    #[test]
    fn a_path_that_does_not_exist_yet_is_judged_by_its_existing_ancestors() {
        let (_dir, root) = tree();
        assert!(encloses(
            &root.join("link/dir/new/deeper"),
            &root.join("real/dir")
        ));
        assert!(!encloses(
            &root.join("link/dir/new"),
            &root.join("real/dir/sub")
        ));
    }

    #[test]
    fn unrelated_and_enclosing_directions_are_not_confused() {
        let (_dir, root) = tree();
        assert!(!encloses(&root.join("other"), &root.join("real")));
        assert!(!encloses(
            &root.join("real/dir"),
            &root.join("real/dir/sub")
        ));
        assert!(!encloses(&root.join("link/dir"), &root.join("other")));
    }
}
