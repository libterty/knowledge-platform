//! Builds a case's history into a real git repository, the same bytes on every machine.
//!
//! Git is only ever started through [`Git`], with an argument array and a rebuilt environment, so
//! nothing in a fixture (messages, paths, file content) is interpreted as a command. `HOME` is a
//! sandbox inside the output directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::case::LoadedCase;
use crate::error::Error;
use crate::git::Git;
use crate::history::{History, Step};
use crate::time::Timestamp;
use crate::treecheck::{self, Tree};

/// Name of the repository directory inside the output directory.
pub const REPO_DIR: &str = "repo";
const SANDBOX_DIR: &str = ".sandbox";

/// The SHA of every step that was built, in history order.
#[derive(Debug)]
pub struct Built {
    pub steps: Vec<(String, String)>,
    /// SHA of the case's `head` step, if it was built.
    pub head: Option<String>,
    /// Only for [`build_for_review`]: everything the build wrote to the repository, read from the
    /// fixture, each as (what it is, its text): step and branch names, commit messages, author,
    /// every file's repo-relative path and content. Empty for [`build`].
    pub texts: Vec<(&'static str, String)>,
}

impl Built {
    pub fn sha(&self, step: &str) -> Option<&str> {
        self.steps
            .iter()
            .find(|(name, _)| name == step)
            .map(|(_, sha)| sha.as_str())
    }

    /// Compares every built SHA with the one the history locks in.
    pub fn check(&self, history: &History) -> Result<(), Error> {
        for (name, sha) in &self.steps {
            let want = history
                .step(name)
                .map_or("", |step| step.expected_sha.as_str());
            if want != sha {
                return Err(Error::new(
                    format!("history.json step {name:?}"),
                    format!("expected_sha is {want}, but the build produced {sha}"),
                ));
            }
        }
        Ok(())
    }
}

/// Builds the steps dated at or before `up_to` (all of them when `None`) into `out/repo`.
/// Everything is validated and read before the first file is written.
pub fn build(case: &LoadedCase, out: &Path, up_to: Option<&Timestamp>) -> Result<Built, Error> {
    let steps = case
        .history
        .steps
        .iter()
        .filter(|step| up_to.is_none_or(|limit| step.date <= *limit))
        .collect();
    build_steps(case, out, steps, None)
}

/// Checks what a build will write, given as (place, text) pairs, before it is written.
pub type Screen<'a> = dyn Fn(&[(&'static str, String)]) -> Result<(), Error> + 'a;

/// Builds what a reviewer may see: the head step and its ancestors dated at or before `as_of`.
/// A step on another branch is left out even when it is dated before `as_of`, because it is not part
/// of the reviewed change's history.
/// `screen` sees what will be written (see [`Built::texts`]) before anything is: an error there
/// leaves `out` untouched.
pub fn build_for_review(
    case: &LoadedCase,
    out: &Path,
    screen: &Screen<'_>,
) -> Result<Built, Error> {
    let steps = case
        .history
        .steps
        .iter()
        .filter(|step| step.date <= case.case.as_of)
        .filter(|step| {
            case.history
                .is_ancestor_or_self(&step.name, &case.case.head)
        })
        .collect();
    build_steps(case, out, steps, Some(screen))
}

/// With `with_texts`, also lists what is written (see [`Built::texts`]) and refuses a fixture file
/// that is not UTF-8, before anything is written to `out`.
fn build_steps(
    case: &LoadedCase,
    out: &Path,
    steps: Vec<&Step>,
    screen: Option<&Screen<'_>>,
) -> Result<Built, Error> {
    // Only a build for review (with a screen) refuses attributes and verifies its trees: what the
    // reviewer gets must be what was screened. `build` and `check` keep their contract.
    if screen.is_some() {
        refuse_attributes(&steps)?;
    }
    let sources = read_sources(&case.dir, &steps)?;
    let texts = match screen {
        Some(screen) => {
            let texts = source_texts(case, &steps, &sources)?;
            screen(&texts)?;
            texts
        }
        None => Vec::new(),
    };
    prepare_out(out)?;
    let sandbox = out.join(SANDBOX_DIR);
    let result = Builder::new(case, out, &sandbox)
        .and_then(|builder| builder.run(&steps, &sources, screen.is_some()))
        .map(|built| Built { texts, ..built });
    // Best effort: the sandbox only holds an empty home and config.
    let _ = std::fs::remove_dir_all(&sandbox);
    result
}

/// What `Builder` writes for the steps, read from the same fixture bytes. The content of every
/// written file must be UTF-8 (no NUL either; the error names the fixture path, never the content).
fn source_texts(
    case: &LoadedCase,
    steps: &[&Step],
    sources: &Sources,
) -> Result<Vec<(&'static str, String)>, Error> {
    let author = &case.history.author;
    let mut texts = vec![
        ("commit author", author.name.clone()),
        ("commit author", author.email.clone()),
    ];
    for step in steps {
        texts.push(("step name", step.name.clone()));
        texts.push(("branch name", step.branch.clone()));
        texts.push(("commit message", step.message.clone()));
        // Git writes the date into the author and committer lines as Unix seconds.
        texts.push(("commit date", step.date.as_str().to_owned()));
        texts.push(("commit date", step.date.unix_seconds().to_string()));
        texts.extend(
            step.delete
                .iter()
                .map(|path| ("file path", path.as_str().to_owned())),
        );
        for (path, source) in &step.write {
            let bytes = sources.get(source.as_str()).map_or(&[][..], Vec::as_slice);
            // A NUL is how UTF-16 text without a byte order mark looks as UTF-8.
            let content = std::str::from_utf8(bytes)
                .ok()
                .filter(|text| !text.contains('\0'))
                .ok_or_else(|| {
                    let at = case.dir.join(source.as_str());
                    Error::new(at.display(), "fixture file is not UTF-8 text")
                })?;
            texts.push(("file path", path.as_str().to_owned()));
            texts.push(("file content", content.to_owned()));
        }
    }
    Ok(texts)
}

/// A `.gitattributes` file (any case, any directory) lets git store other bytes than the fixture
/// has: a working-tree encoding, line endings or a filter turn the text the screen read into other
/// text in the blob. Refused before anything is written; the error names the fixture path only.
fn refuse_attributes(steps: &[&Step]) -> Result<(), Error> {
    for step in steps {
        let hit = step.write.keys().find(|path| {
            path.as_str()
                .split('/')
                .any(|part| part.eq_ignore_ascii_case(".gitattributes"))
        });
        if let Some(path) = hit {
            return Err(Error::new(
                format!("history.json step {:?} write", step.name),
                format!(
                    "{path}: a .gitattributes file is not allowed (git could store other bytes than the fixture has)"
                ),
            ));
        }
    }
    Ok(())
}

/// For every path that the reviewed revisions (`base` and `head`) hold, the most lines it has in
/// either. Other steps, such as a side branch or a fix dated after `as_of`, do not count. A line
/// counts with or without its final newline. Reads the fixture files as a build does.
pub fn max_line_counts(case: &LoadedCase) -> Result<HashMap<String, usize>, Error> {
    let steps: Vec<&Step> = case.history.steps.iter().collect();
    let sources = read_sources(&case.dir, &steps)?;
    let trees = expected_trees(&steps, &sources);
    let reviewed = [case.case.base.as_str(), case.case.head.as_str()];
    let mut counts: HashMap<String, usize> = HashMap::new();
    for tree in reviewed.iter().filter_map(|name| trees.get(name)) {
        for (path, bytes) in tree {
            let newlines = bytes.iter().filter(|&&byte| byte == b'\n').count();
            let lines = newlines + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
            let most = counts.entry((*path).to_owned()).or_default();
            *most = (*most).max(lines);
        }
    }
    Ok(counts)
}

/// The files each step's commit must hold, by step name: its parent's files with the step's writes
/// and deletes applied, as the fixture's own bytes.
fn expected_trees<'a>(steps: &[&'a Step], sources: &'a Sources) -> HashMap<&'a str, Tree<'a>> {
    let mut trees: HashMap<&str, Tree<'_>> = HashMap::new();
    for step in steps {
        let mut tree = step
            .parent
            .as_deref()
            .and_then(|parent| trees.get(parent))
            .cloned()
            .unwrap_or_default();
        for (path, source) in &step.write {
            let bytes = sources.get(source.as_str()).map_or(&[][..], Vec::as_slice);
            tree.insert(path.as_str(), bytes);
        }
        for path in &step.delete {
            tree.remove(path.as_str());
        }
        trees.insert(step.name.as_str(), tree);
    }
    trees
}

type Sources = HashMap<String, Vec<u8>>;

/// Reads every fixture file the selected steps copy. A source must be a regular file (not a link)
/// whose real location is inside the case's real `files/` directory, so a link in any directory of
/// the path cannot lead outside the case.
fn read_sources(dir: &Path, steps: &[&Step]) -> Result<Sources, Error> {
    let mut sources = Sources::new();
    let mut files_dir: Option<PathBuf> = None;
    for step in steps {
        for source in step.write.values() {
            let path = dir.join(source.as_str());
            let refuse = |why: &str| Error::new(path.display(), why);
            let root = match &files_dir {
                Some(root) => root,
                None => files_dir.insert(canonical_files_dir(dir)?),
            };
            let is_file = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file());
            let real = path.canonicalize().ok().filter(|_| is_file);
            let Some(real) = real else {
                return Err(refuse("fixture file is missing or not a regular file"));
            };
            if !real.starts_with(root) {
                return Err(refuse("fixture file is outside the case's files directory"));
            }
            let bytes = std::fs::read(&real).map_err(|err| Error::new(path.display(), err))?;
            sources.insert(source.as_str().to_owned(), bytes);
        }
    }
    Ok(sources)
}

fn canonical_files_dir(dir: &Path) -> Result<PathBuf, Error> {
    let files = dir.join("files");
    let is_dir = std::fs::symlink_metadata(&files).is_ok_and(|meta| meta.is_dir());
    files
        .canonicalize()
        .ok()
        .filter(|_| is_dir)
        .ok_or_else(|| Error::new(files.display(), "files directory is missing or a link"))
}

fn prepare_out(out: &Path) -> Result<(), Error> {
    if out.exists() && std::fs::read_dir(out).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(Error::new(
            out.display(),
            "output directory must not exist or must be empty",
        ));
    }
    std::fs::create_dir_all(out).map_err(|err| Error::new(out.display(), err))
}

struct Builder<'a> {
    case: &'a LoadedCase,
    repo: PathBuf,
    git: Git,
}

impl<'a> Builder<'a> {
    fn new(case: &'a LoadedCase, out: &Path, sandbox: &Path) -> Result<Self, Error> {
        let io = |path: &Path| {
            let location = path.display().to_string();
            move |err: std::io::Error| Error::new(&location, err)
        };
        // Canonical, so GIT_CEILING_DIRECTORIES matches what git sees (macOS: /var -> /private/var).
        let ceiling = out.canonicalize().map_err(io(out))?;
        let home = ceiling.join(SANDBOX_DIR).join("home");
        std::fs::create_dir_all(&home).map_err(io(sandbox))?;
        let config = ceiling.join(SANDBOX_DIR).join("gitconfig");
        std::fs::write(&config, "").map_err(io(&config))?;
        let repo = ceiling.join(REPO_DIR);
        std::fs::create_dir(&repo).map_err(io(&repo))?;
        let git = Git::new(repo.clone(), home, config, ceiling);
        Ok(Self { case, repo, git })
    }

    fn run(&self, steps: &[&Step], sources: &Sources, verify: bool) -> Result<Built, Error> {
        self.git(
            &[
                "init",
                "-q",
                "--object-format=sha1",
                "--initial-branch=main",
                "--template=",
            ],
            &[],
        )?;
        // Checkouts run without the fixture's identity, so a reflog would record the local user's
        // name, login and host, and the reviewer model reads `.git`. Write no reflog at all.
        self.git(&["config", "core.logAllRefUpdates", "false"], &[])?;
        // On macOS git would turn paths, branch names and messages into NFC; keep the fixture's
        // own bytes, which are what the screen checked.
        self.git(&["config", "core.precomposeunicode", "false"], &[])?;
        let mut built: Vec<(String, String)> = Vec::new();
        for step in steps {
            let sha = self.apply(step, &built, sources)?;
            built.push((step.name.clone(), sha));
        }
        let expected = if verify {
            expected_trees(steps, sources)
        } else {
            HashMap::new()
        };
        for (name, sha) in &built {
            if let Some(tree) = expected.get(name.as_str()) {
                treecheck::verify(&self.git, sha, tree)?;
            }
        }
        let head = built
            .iter()
            .find(|(name, _)| *name == self.case.case.head)
            .map(|(_, sha)| sha.clone());
        // Detached at the head step's SHA: a branch name could point at a later step that extends it.
        if let Some(sha) = &head {
            self.git(&["checkout", "-q", "--detach", sha], &[])?;
            // Rebuild the index from the tree so its entries carry no stat data (time of the run,
            // the operator's uid); the reviewer model reads `.git`.
            self.git(&["read-tree", sha], &[])?;
        }
        Ok(Built {
            steps: built,
            head,
            texts: Vec::new(),
        })
    }

    /// Puts the repository at the step's parent, writes the step's files and commits them.
    fn apply(
        &self,
        step: &Step,
        built: &[(String, String)],
        sources: &Sources,
    ) -> Result<String, Error> {
        let refname = format!("refs/heads/{}", step.branch);
        match step.parent.as_deref() {
            None => self.git(&["symbolic-ref", "HEAD", &refname], &[])?,
            Some(parent) => {
                let sha = built
                    .iter()
                    .find(|(name, _)| name == parent)
                    .map(|(_, sha)| sha.as_str())
                    .ok_or_else(|| {
                        Error::new(format!("step {:?}", step.name), "parent was not built")
                    })?;
                self.git(&["checkout", "-q", "-B", &step.branch, sha], &[])?
            }
        };
        self.write_files(step, sources)?;
        self.git(&["add", "--all", "--force"], &[])?;
        self.commit(step)?;
        Ok(self.git(&["rev-parse", "HEAD"], &[])?.trim().to_owned())
    }

    fn write_files(&self, step: &Step, sources: &Sources) -> Result<(), Error> {
        let at = |what: &str| format!("history.json step {:?} {what}", step.name);
        for (target, source) in &step.write {
            let path = self.repo.join(target.as_str());
            let bytes = sources
                .get(source.as_str())
                .ok_or_else(|| Error::new(at("write"), format!("{source} was not read")))?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| Error::new(at("write"), format!("{target}: {err}")))?;
            }
            std::fs::write(&path, bytes)
                .map_err(|err| Error::new(at("write"), format!("{target}: {err}")))?;
        }
        for target in &step.delete {
            std::fs::remove_file(self.repo.join(target.as_str()))
                .map_err(|err| Error::new(at("delete"), format!("{target}: {err}")))?;
        }
        Ok(())
    }

    fn commit(&self, step: &Step) -> Result<(), Error> {
        let author = &self.case.history.author;
        let date = step.date.as_str();
        let env = [
            ("GIT_AUTHOR_NAME", author.name.as_str()),
            ("GIT_AUTHOR_EMAIL", author.email.as_str()),
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_NAME", author.name.as_str()),
            ("GIT_COMMITTER_EMAIL", author.email.as_str()),
            ("GIT_COMMITTER_DATE", date),
        ];
        let args = [
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "--cleanup=verbatim",
            "-m",
            &step.message,
        ];
        self.git(&args, &env).map(drop)
    }

    fn git(&self, args: &[&str], env: &[(&str, &str)]) -> Result<String, Error> {
        self.git.run(args, env)
    }
}
