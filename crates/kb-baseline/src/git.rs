//! Runs git against one repository, only ever with an argument array and a rebuilt environment.
//!
//! Inherited `GIT_*` variables are dropped, system and global config are off, `HOME` is a sandbox
//! directory, and signing, line-ending conversion and network protocols are switched off on the
//! command line, and every transport is named as `never` (a repository's own `protocol.<name>.allow`
//! would override `protocol.allow`; `GIT_ALLOW_PROTOCOL` is set empty as well and wins over config).
//! Lazy fetching and signature display are off. The `git` program is found once in the absolute
//! entries of `PATH`, so an empty or relative entry cannot run a planted `git`. Nothing is passed
//! through a shell, so no text of a fixture is read as a command.
//!
//! This mirrors `kb-graph-cli`'s `git.rs` and does not share it: that one carries time and output
//! limits and repository checks this crate does not need, and a shared crate for one option list
//! is more than the list. Change both when one changes.
//!
//! [`Git::read_only`] opens a repository that already exists on disk and refuses a partial clone
//! and a git directory outside the repository. [`Git::new`] is for a repository this crate builds
//! from a fixture, where there is nothing to refuse.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::error::Error;

/// Options on every git call. They override whatever a config file says.
const GIT_OPTIONS: [&str; 30] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.commitGraph=false",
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
    "-c",
    "log.showSignature=false",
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

/// The first executable `git` in the absolute entries of `PATH`, looked up once.
fn git_program() -> Result<&'static Path, Error> {
    use std::os::unix::fs::PermissionsExt;
    static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("git"))
                .find(|candidate| {
                    std::fs::metadata(candidate)
                        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                })
        })
        .as_deref()
        .ok_or_else(|| Error::new("git", "not found in an absolute entry of PATH"))
}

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
        let git = Self::new(repo, parent.clone(), PathBuf::from("/dev/null"), parent);
        git.refuse_unsafe_repository()?;
        Ok(git)
    }

    /// Refuses a repository whose git directory is outside it (a `.git` file or `commondir` that
    /// points elsewhere would read another repository's objects and config) and a partial clone
    /// (a missing object would be fetched from its promisor remote, whose URL can name a program).
    fn refuse_unsafe_repository(&self) -> Result<(), Error> {
        let refuse = |why: &str| Error::new(self.repo.display(), why);
        let mut common = PathBuf::new();
        for args in [
            ["rev-parse", "--path-format=absolute", "--absolute-git-dir"],
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ] {
            let out = self.run(&args, &[])?;
            match Path::new(out.trim_end_matches('\n')).canonicalize() {
                Ok(dir) if dir.starts_with(&self.repo) => common = dir,
                _ => {
                    return Err(refuse(
                        "the repository's git directory is outside it; refusing to read it",
                    ));
                }
            }
        }
        // Config is read with its includes, as git reads it.
        let set = self.succeeds(&["config", "--includes", "--get", "extensions.partialclone"])?;
        let promisor = self.succeeds(&[
            "config",
            "--includes",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ])?;
        // The pack directory of the common directory (a `.git` file may point elsewhere inside
        // the repository). Only a missing directory is no promisor pack; any other error refuses.
        let pack = match std::fs::read_dir(common.join("objects/pack")) {
            Ok(dir) => dir.into_iter().any(|entry| {
                entry.map_or(true, |e| {
                    e.path().extension().is_some_and(|x| x == "promisor")
                })
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        };
        if set || promisor || pack {
            return Err(refuse(
                "the repository is a partial clone; refusing to read it",
            ));
        }
        Ok(())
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
        let mut cmd = self.command(args, &[])?;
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
        self.command(args, env)?.output().map_err(|err| {
            Error::new(
                format!("git {}", subcommand(args)),
                format!("cannot start git: {err}"),
            )
        })
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Result<Command, Error> {
        let mut cmd = Command::new(git_program()?);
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
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .envs(env.iter().copied());
        Ok(cmd)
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::Git;
    use std::path::{Path, PathBuf};

    const ENV: [(&str, &str); 6] = [
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ("GIT_AUTHOR_DATE", "2026-01-02T09:00:00Z"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ("GIT_COMMITTER_DATE", "2026-01-02T09:00:00Z"),
    ];

    /// An empty repository with one commit under a canonical temporary root.
    fn repo(name: &str, root: &Path) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir(&path).expect("mkdir");
        let config = root.join("gitconfig");
        std::fs::write(&config, "").expect("config");
        let git = Git::new(path.clone(), root.to_owned(), config, root.to_owned());
        git.run(&["init", "-q", "--initial-branch=main"], &[])
            .expect("init");
        git.run(&["commit", "-q", "--allow-empty", "-m", "m"], &ENV)
            .expect("commit");
        path
    }

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canon");
        (dir, root)
    }

    fn append_config(repo: &Path, text: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .expect("open config");
        file.write_all(text.as_bytes()).expect("write config");
    }

    fn refusal(repo: &Path) -> String {
        Git::read_only(repo).expect_err("refused").to_string()
    }

    #[test]
    fn a_repository_config_cannot_widen_a_transport() {
        let (_dir, root) = root();
        let source = repo("source", &root);
        let target = repo("target", &root);
        append_config(&target, "[protocol \"file\"]\n\tallow = always\n");
        let git = Git::read_only(&target).expect("open");
        let url = format!("file://{}", source.display());
        git.run(&["ls-remote", &url], &[])
            .expect_err("a file transport must stay off");
    }

    #[test]
    fn every_git_call_has_lazy_fetch_and_protocols_off_and_an_absolute_program() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        let git = Git::read_only(&target).expect("open");
        let cmd = git.command(&["log"], &[]).expect("command");
        assert!(Path::new(cmd.get_program()).is_absolute());
        let env = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env("GIT_NO_LAZY_FETCH").as_deref(), Some("1"));
        assert_eq!(env("GIT_ALLOW_PROTOCOL").as_deref(), Some(""));
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        for option in [
            "core.fsmonitor=false",
            "core.commitGraph=false",
            "log.showSignature=false",
            "protocol.ext.allow=never",
            "protocol.file.allow=never",
            "protocol.ssh.allow=never",
            "protocol.http.allow=never",
            "protocol.https.allow=never",
            "protocol.git.allow=never",
        ] {
            assert!(args.iter().any(|a| a == option), "missing {option}");
        }
    }

    #[test]
    fn a_partial_clone_config_is_refused() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        append_config(
            &target,
            "[remote \"origin\"]\n\turl = ext::sh -c touch% pwned\n\tpromisor = true\n",
        );
        assert!(refusal(&target).contains("partial clone"));
    }

    #[test]
    fn a_partial_clone_setting_reached_through_an_include_is_refused() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        std::fs::write(
            root.join("extra"),
            "[extensions]\n\tpartialclone = origin\n",
        )
        .expect("include");
        let include = format!("[include]\n\tpath = {}\n", root.join("extra").display());
        append_config(&target, &include);
        assert!(refusal(&target).contains("partial clone"));
    }

    #[test]
    fn a_promisor_pack_is_refused() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        std::fs::create_dir_all(target.join(".git/objects/pack")).expect("pack dir");
        std::fs::write(target.join(".git/objects/pack/pack-1.promisor"), "").expect("promisor");
        assert!(refusal(&target).contains("partial clone"));
    }

    #[test]
    fn a_promisor_pack_behind_a_git_file_inside_the_repository_is_refused() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        std::fs::rename(target.join(".git"), target.join("gd")).expect("move git dir");
        std::fs::write(target.join(".git"), "gitdir: gd\n").expect("gitfile");
        std::fs::create_dir_all(target.join("gd/objects/pack")).expect("pack dir");
        std::fs::write(target.join("gd/objects/pack/pack-1.promisor"), "").expect("promisor");
        assert!(refusal(&target).contains("partial clone"));
    }

    #[test]
    fn a_git_directory_outside_the_repository_is_refused() {
        let (_dir, root) = root();
        let elsewhere = repo("elsewhere", &root);
        let target = root.join("target");
        std::fs::create_dir(&target).expect("mkdir");
        let pointer = format!("gitdir: {}\n", elsewhere.join(".git").display());
        std::fs::write(target.join(".git"), pointer).expect("gitfile");
        assert!(refusal(&target).contains("outside"));
    }

    #[test]
    fn an_ordinary_repository_is_read() {
        let (_dir, root) = root();
        let target = repo("target", &root);
        let git = Git::read_only(&target).expect("open");
        let head = git.run(&["rev-parse", "HEAD"], &[]).expect("head");
        assert_eq!(head.trim().len(), 40);
    }
}
