//! Runs git against one repository, only with an argument array and a rebuilt environment.
//!
//! The caller's `GIT_*` variables are dropped (so `GIT_DIR`, `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY`
//! and `GIT_ALTERNATE_OBJECT_DIRECTORIES` cannot point git elsewhere), replace objects and the
//! commit graph are off, system and global config are empty, and discovery stops at the directory
//! above the repository. Only plumbing that reads objects runs, so no hook, filter, textconv or
//! fsmonitor of the repository is started. Nothing goes through a shell.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::Error;

/// Repository config cannot start a helper or widen a transport through these.
/// `protocol.<name>.allow` of the repository would override `protocol.allow`, so each transport
/// is named. `GIT_ALLOW_PROTOCOL` (empty) is set too and takes precedence over config.
const GIT_OPTIONS: [&str; 20] = [
    "-c",
    "core.commitGraph=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "log.showSignature=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "protocol.file.allow=never",
    "-c",
    "protocol.ssh.allow=never",
    "-c",
    "protocol.http.allow=never",
    "-c",
    "protocol.https.allow=never",
    "-c",
    "protocol.git.allow=never",
];

#[derive(Debug)]
pub struct Git {
    repo: PathBuf,
    ceiling: PathBuf,
}

impl Git {
    /// # Errors
    /// The path cannot be resolved, or is not a repository that is safe to read: `info/grafts`
    /// and `objects/info/alternates` make git read objects or parents from elsewhere, so they
    /// are refused, as repo-context-review does.
    pub fn open(repo: &Path) -> Result<Self, Error> {
        let repo = repo
            .canonicalize()
            .map_err(|err| Error::new(repo.display(), format!("cannot open: {err}")))?;
        let ceiling = repo
            .parent()
            .ok_or_else(|| Error::new(repo.display(), "repository has no parent directory"))?
            .to_owned();
        let git = Self { repo, ceiling };
        git.refuse_unsafe_repository()?;
        Ok(git)
    }

    /// A path git reports, canonical, and required to lie inside the repository the caller named.
    /// A `.git` file or `commondir` that points elsewhere would make us read another repository
    /// and its config.
    fn inside_repo(&self, args: &[&str]) -> Result<PathBuf, Error> {
        let out = self.run(args)?;
        let text = String::from_utf8_lossy(&out);
        let outside = || {
            Error::new(
                self.repo.display(),
                "the repository's git directory is outside it; pass the repository that holds it",
            )
        };
        let path = Path::new(text.trim_end_matches('\n'))
            .canonicalize()
            .map_err(|_| outside())?;
        path.starts_with(&self.repo)
            .then_some(path)
            .ok_or_else(outside)
    }

    fn refuse_unsafe_repository(&self) -> Result<(), Error> {
        self.inside_repo(&["rev-parse", "--path-format=absolute", "--absolute-git-dir"])?;
        let common =
            self.inside_repo(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        self.refuse_partial_clone(&common)?;
        for (relative, what) in [
            ("info/grafts", "grafts"),
            ("objects/info/alternates", "alternate object stores"),
        ] {
            // Any answer but "not found" refuses: a file we cannot stat may still be read by git.
            match std::fs::symlink_metadata(common.join(relative)) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                _ => {
                    return Err(Error::new(
                        self.repo.display(),
                        format!("the repository uses {what} ({relative}); refusing to read it"),
                    ));
                }
            }
        }
        Ok(())
    }

    /// A partial clone fetches a missing object from its promisor remote, and that remote's URL
    /// can name a program (`ext::`, or ssh with `core.sshCommand`). `GIT_NO_LAZY_FETCH` stops it
    /// on a new git; this refusal covers an older one.
    fn refuse_partial_clone(&self, common: &Path) -> Result<(), Error> {
        let refuse = || {
            Error::new(
                self.repo.display(),
                "the repository is a partial clone; refusing to read it",
            )
        };
        let config = common.join("config");
        let config = config.to_string_lossy();
        // `--file` reads that one file: no include, no other config, no program.
        let set = self.succeeds(&[
            "config",
            "--file",
            &config,
            "--get",
            "extensions.partialclone",
        ])?;
        if set {
            return Err(refuse());
        }
        let packs = common.join("objects/pack");
        match std::fs::read_dir(&packs) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(refuse()),
            Ok(entries) => {
                let promisor = entries.into_iter().any(|entry| {
                    entry.map_or(true, |e| {
                        e.path().extension().is_some_and(|x| x == "promisor")
                    })
                });
                if promisor { Err(refuse()) } else { Ok(()) }
            }
        }
    }

    /// Exit 0 is yes, exit 1 is no, anything else is an error.
    fn succeeds(&self, args: &[&str]) -> Result<bool, Error> {
        let status = self
            .command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| Error::new("git", format!("cannot run git: {err}")))?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Error::new(
                "git config",
                "cannot read the repository config",
            )),
        }
    }

    /// Runs git and returns its stdout.
    ///
    /// # Errors
    /// Git cannot start or exits non-zero; the error has the subcommand and git's first line.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.run_with_input(args, &[])
    }

    /// Like [`Git::run`] with `stdin` as input. The input is written on another thread, so a
    /// large output cannot block the child while the input is still going in.
    ///
    /// # Errors
    /// As [`Git::run`].
    pub fn run_with_input(&self, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, Error> {
        let name = args.first().copied().unwrap_or("git");
        let start = |err: std::io::Error| {
            Error::new(format!("git {name}"), format!("cannot run git: {err}"))
        };
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(start)?;
        let input = child.stdin.take();
        let out = std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Some(mut input) = input {
                    // A child that exits early closes the pipe; its exit status says why.
                    let _ = input.write_all(stdin);
                }
            });
            child.wait_with_output()
        })
        .map_err(start)?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reason = stderr.lines().next().unwrap_or("failed");
        Err(Error::new(format!("git {name}"), reason))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(GIT_OPTIONS)
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", "/dev/null")
            .env("XDG_CONFIG_HOME", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            // Git before 2.45 (except some maintenance releases) ignores this, so the transports
            // are disallowed too and a partial clone is refused.
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_CEILING_DIRECTORIES", &self.ceiling)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TZ", "UTC")
            .env("LC_ALL", "C");
        cmd
    }
}
