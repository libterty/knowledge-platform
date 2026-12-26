//! Builds a case's history into a real git repository, the same bytes on every machine.
//!
//! Git is only ever started with an argument array, never through a shell, so nothing in a fixture
//! (messages, paths, file content) is interpreted as a command. The environment is rebuilt for each
//! call: inherited `GIT_*` variables are dropped, system and global config are off, `HOME` is a
//! sandbox inside the output directory, and signing, line-ending conversion and network protocols
//! are switched off on the command line.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::case::LoadedCase;
use crate::error::Error;
use crate::history::{History, Step};
use crate::time::Timestamp;

/// Name of the repository directory inside the output directory.
pub const REPO_DIR: &str = "repo";
const SANDBOX_DIR: &str = ".sandbox";

/// Options on every git call. They override whatever a config file says.
const GIT_OPTIONS: [&str; 12] = [
    "-c",
    "commit.gpgsign=false",
    "-c",
    "core.autocrlf=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.fileMode=false",
    // Platform defaults differ (macOS: true and an unnormalized, case-insensitive disk). Pinned so
    // the same paths give the same tree and SHA everywhere.
    "-c",
    "core.precomposeUnicode=false",
    "-c",
    "core.ignoreCase=false",
];

/// The SHA of every step that was built, in history order.
#[derive(Debug)]
pub struct Built {
    pub steps: Vec<(String, String)>,
    /// SHA of the case's `head` step, if it was built.
    pub head: Option<String>,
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
    let steps: Vec<&Step> = case
        .history
        .steps
        .iter()
        .filter(|step| up_to.is_none_or(|limit| step.date <= *limit))
        .collect();
    let sources = read_sources(&case.dir, &steps)?;
    prepare_out(out)?;
    let sandbox = out.join(SANDBOX_DIR);
    let result =
        Builder::new(case, out, &sandbox).and_then(|builder| builder.run(&steps, &sources));
    // Best effort: the sandbox only holds an empty home and config.
    let _ = std::fs::remove_dir_all(&sandbox);
    result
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
    home: PathBuf,
    config: PathBuf,
    ceiling: PathBuf,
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
        Ok(Self {
            case,
            repo,
            home,
            config,
            ceiling,
        })
    }

    fn run(&self, steps: &[&Step], sources: &Sources) -> Result<Built, Error> {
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
        let mut built: Vec<(String, String)> = Vec::new();
        for step in steps {
            let sha = self.apply(step, &built, sources)?;
            built.push((step.name.clone(), sha));
        }
        let head = built
            .iter()
            .find(|(name, _)| *name == self.case.case.head)
            .map(|(_, sha)| sha.clone());
        // Detached at the head step's SHA: a branch name could point at a later step that extends it.
        if let Some(sha) = &head {
            self.git(&["checkout", "-q", "--detach", sha], &[])?;
        }
        Ok(Built { steps: built, head })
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

    /// Runs one git command and returns its stdout. The error carries the subcommand and git's first
    /// line of complaint, not the arguments.
    fn git(&self, args: &[&str], env: &[(&str, &str)]) -> Result<String, Error> {
        let mut cmd = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(GIT_OPTIONS)
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.ceiling)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .envs(env.iter().copied());
        let subcommand = args.first().copied().unwrap_or("git");
        let out = cmd.output().map_err(|err| {
            Error::new(
                format!("git {subcommand}"),
                format!("cannot start git: {err}"),
            )
        })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let reason = stderr.lines().next().unwrap_or("failed");
            return Err(Error::new(format!("git {subcommand}"), reason));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}
