//! Runs git against one repository, only ever with an argument array and a rebuilt environment.
//!
//! Inherited `GIT_*` variables are dropped, system and global config are off, `HOME` is a sandbox
//! directory, and signing, line-ending conversion and network protocols are switched off on the
//! command line. Nothing is passed through a shell, so no text of a fixture is read as a command.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::Error;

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

#[derive(Debug)]
pub struct Git {
    repo: PathBuf,
    home: PathBuf,
    config: PathBuf,
    ceiling: PathBuf,
}

impl Git {
    /// `ceiling` should be canonical so `GIT_CEILING_DIRECTORIES` matches what git sees
    /// (macOS: `/var` is `/private/var`).
    pub fn new(repo: PathBuf, home: PathBuf, config: PathBuf, ceiling: PathBuf) -> Self {
        Self {
            repo,
            home,
            config,
            ceiling,
        }
    }

    /// For reading a finished repository: the directory above it serves as home and ceiling and the
    /// global config is empty.
    pub fn read_only(repo: &Path) -> Result<Self, Error> {
        let io = |err: std::io::Error| Error::new(repo.display(), err);
        let repo = repo.canonicalize().map_err(io)?;
        let parent = repo
            .parent()
            .ok_or_else(|| Error::new(repo.display(), "repository has no parent directory"))?
            .to_owned();
        Ok(Self::new(
            repo,
            parent.clone(),
            PathBuf::from("/dev/null"),
            parent,
        ))
    }

    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// Runs one git command and returns its stdout. The error carries the subcommand and git's first
    /// line of complaint, not the arguments.
    pub fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Result<String, Error> {
        let out = self.output(args, env)?;
        if !out.status.success() {
            return Err(failure(args, &out.stderr));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs one git command with `stdin` as its input and returns its raw stdout. The input is
    /// written on another thread, so a large output cannot block the child while the input is
    /// still going in.
    pub fn run_bytes(&self, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, Error> {
        let mut cmd = self.command(args, &[]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let start = |err: std::io::Error| {
            Error::new(
                format!("git {}", subcommand(args)),
                format!("cannot run git: {err}"),
            )
        };
        let mut child = cmd.spawn().map_err(start)?;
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
        if !out.status.success() {
            return Err(failure(args, &out.stderr));
        }
        Ok(out.stdout)
    }

    /// For yes/no commands such as `merge-base --is-ancestor`: exit 0 is yes, exit 1 is no, anything
    /// else is an error.
    pub fn succeeds(&self, args: &[&str]) -> Result<bool, Error> {
        let out = self.output(args, &[])?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failure(args, &out.stderr)),
        }
    }

    fn output(&self, args: &[&str], env: &[(&str, &str)]) -> Result<std::process::Output, Error> {
        self.command(args, env).output().map_err(|err| {
            Error::new(
                format!("git {}", subcommand(args)),
                format!("cannot start git: {err}"),
            )
        })
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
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
        cmd
    }
}

fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    args.first().copied().unwrap_or("git")
}

fn failure(args: &[&str], stderr: &[u8]) -> Error {
    let stderr = String::from_utf8_lossy(stderr);
    let reason = stderr.lines().next().unwrap_or("failed");
    Error::new(format!("git {}", subcommand(args)), reason)
}
