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

const GIT_OPTIONS: [&str; 6] = [
    "-c",
    "core.commitGraph=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.fsmonitor=false",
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
        git.refuse_grafts_and_alternates()?;
        Ok(git)
    }

    fn refuse_grafts_and_alternates(&self) -> Result<(), Error> {
        let out = self.run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let common = PathBuf::from(String::from_utf8_lossy(&out).trim_end_matches('\n'));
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
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_CEILING_DIRECTORIES", &self.ceiling)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TZ", "UTC")
            .env("LC_ALL", "C");
        cmd
    }
}
