//! Runs git against one repository, only with an argument array and a rebuilt environment.
//!
//! The caller's `GIT_*` variables are dropped (so `GIT_DIR`, `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY`
//! and `GIT_ALTERNATE_OBJECT_DIRECTORIES` cannot point git elsewhere), replace objects and the
//! commit graph are off, system and global config are empty, every transport is disallowed, lazy
//! fetching is off, and discovery stops at the directory above the repository. Only plumbing that
//! reads objects runs, so no hook, filter, textconv or fsmonitor of the repository is started.
//! Nothing goes through a shell.
//!
//! The `git` program is found once, in the absolute entries of `PATH` only (an empty or relative
//! entry such as `.` would run a `git` planted in the directory being read), and that path is
//! used for every call. Every call has a time limit and an output limit; a child over either is
//! killed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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

/// Default time limit of one git call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Output limit of a call that expects a short answer.
const SMALL_OUTPUT: usize = 1024 * 1024;
/// How much of git's stderr is kept for the error message.
const STDERR_KEEP: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(2);

/// How much output a call may produce before it is killed.
#[derive(Debug, Clone, Copy)]
pub struct Cap {
    pub bytes: usize,
    /// Most NUL bytes (entries of a `-z` listing).
    pub nuls: usize,
}

impl Cap {
    #[must_use]
    pub const fn bytes(bytes: usize) -> Self {
        Self {
            bytes,
            nuls: usize::MAX,
        }
    }
}

#[derive(Debug)]
pub enum Output {
    Complete(Vec<u8>),
    /// The child wrote more than the cap and was killed.
    Exceeded,
}

#[derive(Debug)]
pub struct Git {
    program: PathBuf,
    repo: PathBuf,
    ceiling: PathBuf,
    timeout: Duration,
}

/// The first executable `git` in the absolute entries of `PATH`.
fn find_git() -> Result<PathBuf, Error> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("git"))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| Error::new("git", "not found in an absolute entry of PATH"))
}

impl Git {
    /// # Errors
    /// The path cannot be resolved, or is not a repository that is safe to read (see
    /// [`Git::refuse_unsafe_repository`]).
    pub fn open(repo: &Path, timeout: Duration) -> Result<Self, Error> {
        let repo = repo
            .canonicalize()
            .map_err(|err| Error::new(repo.display(), format!("cannot open: {err}")))?;
        let ceiling = repo
            .parent()
            .ok_or_else(|| Error::new(repo.display(), "repository has no parent directory"))?
            .to_owned();
        let git = Self {
            program: find_git()?,
            repo,
            ceiling,
            timeout,
        };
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

    /// Refuses what makes git read objects, parents or config from somewhere the caller did not
    /// name, or fetch: a git directory outside the repository, a symlink in the object store,
    /// refs or config, grafts, alternates, and partial clones.
    fn refuse_unsafe_repository(&self) -> Result<(), Error> {
        let gitdir =
            self.inside_repo(&["rev-parse", "--path-format=absolute", "--absolute-git-dir"])?;
        let common =
            self.inside_repo(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        self.refuse_symlinks(&gitdir, &common)?;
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

    /// A symlink in the object store, the refs or the config files would make git read another
    /// repository's content (which then ends up in a batch). None is followed: any is refused.
    fn refuse_symlinks(&self, gitdir: &Path, common: &Path) -> Result<(), Error> {
        let refuse = |path: &Path| {
            Error::new(
                self.repo.display(),
                format!(
                    "{} is a symlink or cannot be read; refusing to read the repository",
                    path.strip_prefix(&self.repo).unwrap_or(path).display()
                ),
            )
        };
        for dir in [gitdir, common] {
            for file in ["config", "HEAD", "packed-refs", "shallow"] {
                match std::fs::symlink_metadata(dir.join(file)) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(refuse(&dir.join(file)));
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(refuse(&dir.join(file))),
                }
            }
        }
        let mut roots = vec![common.join("objects"), common.join("refs")];
        if gitdir != common {
            roots.push(gitdir.join("refs"));
        }
        roots
            .iter()
            .try_for_each(|root| walk_no_symlinks(root).map_err(|path| refuse(&path)))
    }

    /// A partial clone fetches a missing object from its promisor remote, and that remote's URL
    /// can name a program (`ext::`, or ssh with `core.sshCommand`). `GIT_NO_LAZY_FETCH` stops it
    /// on a new git; this refusal covers an older one. The config is read with its includes, as
    /// git reads it.
    fn refuse_partial_clone(&self, common: &Path) -> Result<(), Error> {
        let refuse = || {
            Error::new(
                self.repo.display(),
                "the repository is a partial clone; refusing to read it",
            )
        };
        let set = self.succeeds(&["config", "--includes", "--get", "extensions.partialclone"])?;
        let promisor = self.succeeds(&[
            "config",
            "--includes",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ])?;
        if set || promisor {
            return Err(refuse());
        }
        match std::fs::read_dir(common.join("objects/pack")) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(refuse()),
            Ok(entries) => {
                let found = entries.into_iter().any(|entry| {
                    entry.map_or(true, |e| {
                        e.path().extension().is_some_and(|x| x == "promisor")
                    })
                });
                if found { Err(refuse()) } else { Ok(()) }
            }
        }
    }

    /// Exit 0 is yes, exit 1 is no, anything else is an error.
    pub fn succeeds(&self, args: &[&str]) -> Result<bool, Error> {
        match self.exec(args, &[], Cap::bytes(SMALL_OUTPUT))?.0 {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Error::new(
                format!("git {}", name(args)),
                "unexpected exit status",
            )),
        }
    }

    /// Runs git and returns its stdout.
    ///
    /// # Errors
    /// Git cannot start, exits non-zero, runs over its time limit or writes over 1 MiB.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        match self.run_capped(args, &[], Cap::bytes(SMALL_OUTPUT))? {
            Output::Complete(bytes) => Ok(bytes),
            Output::Exceeded => Err(Error::new(
                format!("git {}", name(args)),
                "more output than the limit",
            )),
        }
    }

    /// Like [`Git::run`] with `stdin` as input and a chosen output cap. Past the cap the child
    /// is killed and the answer is [`Output::Exceeded`].
    ///
    /// # Errors
    /// Git cannot start, exits non-zero, or runs over its time limit.
    pub fn run_capped(&self, args: &[&str], stdin: &[u8], cap: Cap) -> Result<Output, Error> {
        match self.exec(args, stdin, cap)? {
            (_, Output::Exceeded) => Ok(Output::Exceeded),
            (Some(0), out) => Ok(out),
            (_, _) => Err(Error::new(format!("git {}", name(args)), "failed")),
        }
    }

    /// Returns the exit code (None: killed by a signal) and the output.
    fn exec(&self, args: &[&str], stdin: &[u8], cap: Cap) -> Result<(Option<i32>, Output), Error> {
        let label = format!("git {}", name(args));
        let fail = |why: String| Error::new(&label, why);
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| fail(format!("cannot run git: {err}")))?;
        let deadline = Instant::now() + self.timeout;
        let exceeded = Arc::new(AtomicBool::new(false));
        // Threads are not joined: a grandchild that keeps a pipe open must not hold us up.
        let input = child.stdin.take();
        let data = stdin.to_vec();
        std::thread::spawn(move || {
            if let Some(mut input) = input {
                // A child that exits early closes the pipe; its exit status says why.
                let _ = input.write_all(&data);
            }
        });
        let out = child
            .stdout
            .take()
            .map(|pipe| drain(pipe, cap, Some(&exceeded)));
        let err = child
            .stderr
            .take()
            .map(|pipe| drain(pipe, Cap::bytes(STDERR_KEEP), None));
        let Some(status) = self.wait(&mut child, deadline, &exceeded, &label)? else {
            return Ok((None, Output::Exceeded));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let stdout = out
            .and_then(|rx| rx.recv_timeout(left).ok())
            .unwrap_or_default();
        if exceeded.load(Ordering::SeqCst) {
            return Ok((status.code(), Output::Exceeded));
        }
        if status.code() != Some(0) && status.code() != Some(1) {
            let stderr = err
                .and_then(|rx| rx.recv_timeout(left).ok())
                .unwrap_or_default();
            let text = String::from_utf8_lossy(&stderr);
            return Err(fail(text.lines().next().unwrap_or("failed").to_owned()));
        }
        Ok((status.code(), Output::Complete(stdout)))
    }

    /// Waits for the child. None: it wrote over its cap and was killed.
    fn wait(
        &self,
        child: &mut std::process::Child,
        deadline: Instant,
        exceeded: &AtomicBool,
        label: &str,
    ) -> Result<Option<std::process::ExitStatus>, Error> {
        loop {
            if exceeded.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            match child.try_wait() {
                Ok(Some(status)) => return Ok(Some(status)),
                Ok(None) => {}
                Err(err) => return Err(Error::new(label, format!("cannot wait for git: {err}"))),
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let secs = self.timeout.as_secs();
                return Err(Error::new(label, format!("timed out after {secs}s")));
            }
            std::thread::sleep(POLL);
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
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

fn name<'a>(args: &[&'a str]) -> &'a str {
    args.first().copied().unwrap_or("git")
}

/// Reads `pipe` on its own thread and sends what it read when the pipe closes or the cap is
/// passed. With `exceeded` the reader stops and raises the flag at the cap; without it the reader
/// keeps draining and only keeps the first `cap.bytes`.
fn drain<R: Read + Send + 'static>(
    mut pipe: R,
    cap: Cap,
    exceeded: Option<&Arc<AtomicBool>>,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let flag = exceeded.map(Arc::clone);
    std::thread::spawn(move || {
        let (mut data, mut nuls) = (Vec::new(), 0_usize);
        let mut buf = vec![0_u8; 64 * 1024];
        while let Ok(n) = pipe.read(&mut buf) {
            let Some(chunk) = buf.get(..n).filter(|chunk| !chunk.is_empty()) else {
                break;
            };
            nuls = nuls.saturating_add(chunk.iter().filter(|b| **b == 0).count());
            let over = data.len().saturating_add(n) > cap.bytes || nuls > cap.nuls;
            if over {
                if let Some(flag) = &flag {
                    flag.store(true, Ordering::SeqCst);
                    break;
                }
            } else {
                data.extend_from_slice(chunk);
            }
        }
        let _ = tx.send(data);
    });
    rx
}

/// Walks `root` without following anything; a symlink, or an entry that cannot be read, is an
/// error carrying its path. A missing `root` is fine.
fn walk_no_symlinks(root: &Path) -> Result<(), PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.file_type().is_symlink() => return Err(root.to_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(root.to_owned()),
        Ok(_) => {}
    }
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(dir),
        };
        for entry in entries {
            let entry = entry.map_err(|_| dir.clone())?;
            let kind = entry.file_type().map_err(|_| entry.path())?;
            if kind.is_symlink() {
                return Err(entry.path());
            }
            if kind.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}
