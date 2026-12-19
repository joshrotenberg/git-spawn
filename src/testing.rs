//! Test support (feature `testing`).
//!
//! - [`TestRepo`]: throwaway repositories for integration tests, isolated
//!   from the machine's git configuration.
//! - [`RecordingRunner`]: a fake [`GitRunner`] for unit tests of code that
//!   uses this crate. It records every [`Invocation`] and returns scripted
//!   results, so no `git` binary or repository is needed.
//!
//! # Fixtures
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> git_spawn::Result<()> {
//! use git_spawn::testing::TestRepo;
//!
//! let fixture = TestRepo::with_origin().await?;
//! let sha = fixture
//!     .commit("add greeting", &[("src/hello.txt", "hi\n")])
//!     .await?;
//! assert_eq!(fixture.resolve("HEAD").await?, Some(sha));
//! assert!(fixture.branch_exists("main").await?);
//! assert_eq!(
//!     fixture.remote_url("origin").await?.as_deref(),
//!     fixture.origin().map(|o| o.path().to_str().unwrap())
//! );
//! # Ok(())
//! # }
//! ```
//!
//! # Fake runner
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> git_spawn::Result<()> {
//! use git_spawn::testing::{RecordingRunner, Scripted};
//! use git_spawn::{CommandDefaults, GitCommand, Repository};
//!
//! let runner = RecordingRunner::new();
//! runner.on_subcommand("rev-parse", Scripted::stdout("0123abcd\n"));
//!
//! let repo = Repository::new_unchecked("/work/repo")
//!     .with_defaults(CommandDefaults::new().runner(runner.clone()));
//! assert_eq!(repo.resolve("HEAD").await?.as_deref(), Some("0123abcd"));
//!
//! let calls = runner.invocations();
//! assert_eq!(calls[0].args_lossy(), ["rev-parse", "--verify", "--quiet", "HEAD"]);
//! # Ok(())
//! # }
//! ```

use crate::command::{CommandOutput, GitCommand};
use crate::defaults::{CommandDefaults, NULL_HOOKS_PATH};
use crate::error::{Error, Result};
use crate::execution::{
    CaptureReport, CleanupReport, ExecutionFailure, ExecutionFailureKind, OutputStream,
};
use crate::output::ProcessStatus;
use crate::repo::Repository;
use crate::runner::{GitRunner, Invocation};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A scripted result for one invocation.
#[derive(Clone)]
pub struct Scripted(Outcome);

impl fmt::Debug for Scripted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Outcome::Exit { code, .. } => write!(f, "Scripted::Exit({code})"),
            Outcome::Signaled { signal } => write!(f, "Scripted::Signaled({signal})"),
            Outcome::Failure { kind, .. } => write!(f, "Scripted::Failure({kind:?})"),
            Outcome::Error(_) => f.write_str("Scripted::Error"),
        }
    }
}

#[derive(Clone)]
enum Outcome {
    Exit {
        code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    Signaled {
        signal: i32,
    },
    Failure {
        kind: ExecutionFailureKind,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    Error(Arc<dyn Fn() -> Error + Send + Sync>),
}

impl Scripted {
    /// Exit 0 with this stdout.
    pub fn stdout(stdout: impl Into<Vec<u8>>) -> Self {
        Self::exit(0).with_stdout(stdout)
    }

    /// Exit 0 with no output.
    #[must_use]
    pub fn success() -> Self {
        Self::exit(0)
    }

    /// Exit with `code` and no output.
    #[must_use]
    pub fn exit(code: i32) -> Self {
        Self(Outcome::Exit {
            code,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    /// Exit with `code` and this stderr, the usual shape of a git failure.
    pub fn failure(code: i32, stderr: impl Into<Vec<u8>>) -> Self {
        Self::exit(code).with_stderr(stderr)
    }

    /// Killed by `signal` (no exit code).
    #[must_use]
    pub fn signaled(signal: i32) -> Self {
        Self(Outcome::Signaled { signal })
    }

    /// The execution timed out after `timeout`.
    #[must_use]
    pub fn timed_out(timeout: Duration) -> Self {
        Self::execution_failure(ExecutionFailureKind::TimedOut { timeout })
    }

    /// The execution was cancelled.
    #[must_use]
    pub fn cancelled() -> Self {
        Self::execution_failure(ExecutionFailureKind::Cancelled)
    }

    /// Stdout exceeded a capture limit of `limit` bytes.
    #[must_use]
    pub fn capture_limit(limit: usize) -> Self {
        Self::execution_failure(ExecutionFailureKind::CaptureLimit {
            stream: OutputStream::Stdout,
            limit,
        })
    }

    /// Any execution failure kind.
    #[must_use]
    pub fn execution_failure(kind: ExecutionFailureKind) -> Self {
        Self(Outcome::Failure {
            kind,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    /// Return an arbitrary error (for example `Error::Io` for a spawn
    /// failure). The closure runs once per use.
    pub fn error(make: impl Fn() -> Error + Send + Sync + 'static) -> Self {
        Self(Outcome::Error(Arc::new(make)))
    }

    /// Set stdout (partial output for an execution failure).
    #[must_use]
    pub fn with_stdout(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        match &mut self.0 {
            Outcome::Exit { stdout, .. } | Outcome::Failure { stdout, .. } => {
                *stdout = bytes.into();
            }
            Outcome::Signaled { .. } | Outcome::Error(_) => {}
        }
        self
    }

    /// Set stderr (partial output for an execution failure).
    #[must_use]
    pub fn with_stderr(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        match &mut self.0 {
            Outcome::Exit { stderr, .. } | Outcome::Failure { stderr, .. } => {
                *stderr = bytes.into();
            }
            Outcome::Signaled { .. } | Outcome::Error(_) => {}
        }
        self
    }

    fn produce(&self) -> Result<CommandOutput> {
        match &self.0 {
            Outcome::Exit {
                code,
                stdout,
                stderr,
            } => Ok(CommandOutput {
                stdout: stdout.clone(),
                stderr: stderr.clone(),
                status: ProcessStatus::Exited { code: *code },
                exit_code: *code,
                success: *code == 0,
            }),
            Outcome::Signaled { signal } => Ok(CommandOutput {
                stdout: Vec::new(),
                stderr: Vec::new(),
                status: ProcessStatus::Signaled {
                    signal: *signal,
                    core_dumped: false,
                },
                exit_code: -1,
                success: false,
            }),
            Outcome::Failure {
                kind,
                stdout,
                stderr,
            } => Err(Error::Execution {
                failure: Box::new(ExecutionFailure {
                    kind: kind.clone(),
                    status: None,
                    stdout: stdout.clone(),
                    stderr: stderr.clone(),
                    cleanup: CleanupReport::default(),
                    capture: CaptureReport::default(),
                }),
            }),
            Outcome::Error(make) => Err(make()),
        }
    }
}

type Matcher = Box<dyn Fn(&Invocation) -> bool + Send + Sync>;

#[derive(Default)]
struct State {
    rules: Vec<(Matcher, Scripted)>,
    queue: VecDeque<Scripted>,
    fallback: Option<Scripted>,
    calls: Vec<Invocation>,
}

/// A fake runner that records invocations and returns scripted results.
///
/// For each invocation it uses, in order: the first matching rule added
/// with [`on`](Self::on) or [`on_subcommand`](Self::on_subcommand) (rules
/// are reused), then the next result queued with [`push`](Self::push), then
/// the [`otherwise`](Self::otherwise) result. With none of those it returns
/// [`Error::Custom`], so an unexpected command fails the test.
///
/// Clones share state: keep one clone to inspect
/// [`invocations`](Self::invocations) after handing another to a command.
#[derive(Clone, Default)]
pub struct RecordingRunner {
    state: Arc<Mutex<State>>,
}

impl fmt::Debug for RecordingRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("RecordingRunner")
            .field("rules", &state.rules.len())
            .field("queued", &state.queue.len())
            .field("calls", &state.calls.len())
            .finish()
    }
}

impl RecordingRunner {
    /// A runner with nothing scripted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Answer every invocation matching `matcher` with `result`.
    pub fn on(
        &self,
        matcher: impl Fn(&Invocation) -> bool + Send + Sync + 'static,
        result: Scripted,
    ) -> &Self {
        self.lock().rules.push((Box::new(matcher), result));
        self
    }

    /// Answer every invocation whose subcommand (the first argument after
    /// global options) is `name`.
    pub fn on_subcommand(&self, name: &'static str, result: Scripted) -> &Self {
        self.on(
            move |invocation| invocation.subcommand().is_some_and(|s| s == name),
            result,
        )
    }

    /// Queue a result for the next invocation no rule matches.
    pub fn push(&self, result: Scripted) -> &Self {
        self.lock().queue.push_back(result);
        self
    }

    /// The result for invocations nothing else answers.
    pub fn otherwise(&self, result: Scripted) -> &Self {
        self.lock().fallback = Some(result);
        self
    }

    /// Every invocation so far, in order.
    #[must_use]
    pub fn invocations(&self) -> Vec<Invocation> {
        self.lock().calls.clone()
    }

    /// The argv of every invocation so far, decoded lossily.
    #[must_use]
    pub fn argv(&self) -> Vec<Vec<String>> {
        self.lock()
            .calls
            .iter()
            .map(Invocation::args_lossy)
            .collect()
    }

    /// Forget recorded invocations; scripted results are kept.
    pub fn clear_invocations(&self) {
        self.lock().calls.clear();
    }
}

#[async_trait]
impl GitRunner for RecordingRunner {
    async fn run(&self, invocation: Invocation) -> Result<CommandOutput> {
        let mut state = self.lock();
        let scripted = state
            .rules
            .iter()
            .find(|(matcher, _)| matcher(&invocation))
            .map(|(_, result)| result.clone())
            .or_else(|| state.queue.pop_front())
            .or_else(|| state.fallback.clone());
        let subcommand = invocation
            .subcommand()
            .map(|s| s.to_string_lossy().into_owned());
        state.calls.push(invocation);
        drop(state);
        match scripted {
            Some(result) => result.produce(),
            None => Err(Error::custom(format!(
                "RecordingRunner: nothing scripted for `git {}`",
                subcommand.unwrap_or_default()
            ))),
        }
    }
}

/// Commit timestamps start here (2023-11-14) and advance one second per
/// fixture commit, so commit ids are reproducible.
const BASE_TIMESTAMP: u64 = 1_700_000_000;

/// Local configuration written into every fixture repository.
pub const FIXTURE_CONFIG: &[(&str, &str)] = &[
    ("user.name", "Test User"),
    ("user.email", "test@example.com"),
    ("commit.gpgsign", "false"),
    ("tag.gpgsign", "false"),
    ("core.autocrlf", "false"),
    ("core.hooksPath", NULL_HOOKS_PATH),
    ("core.fsmonitor", "false"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
];

/// Defaults that isolate commands from the machine's git configuration,
/// using `home` as the home directory.
///
/// - `GIT_CONFIG_GLOBAL` points at an empty file in `home`, and `HOME` /
///   `XDG_CONFIG_HOME` at `home` itself (older git ignores
///   `GIT_CONFIG_GLOBAL`).
/// - `GIT_CONFIG_NOSYSTEM=1` skips the system config.
/// - Inherited `GIT_*` repository variables are scrubbed, prompts are
///   disabled, and hooks and fsmonitor are turned off for each command.
///
/// The global config file is created if missing.
pub fn isolated_defaults(home: &Path) -> crate::Result<CommandDefaults> {
    let global = home.join("gitconfig");
    if !global.exists() {
        std::fs::write(&global, "").map_err(crate::Error::from)?;
    }
    Ok(CommandDefaults::no_hooks()
        .scrub_git_env()
        .env("GIT_CONFIG_GLOBAL", global.as_os_str())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", home.as_os_str())
        .env("XDG_CONFIG_HOME", home.as_os_str()))
}

/// A temporary repository on `main`, removed on drop.
///
/// Commands run through [`Deref`](std::ops::Deref) to the [`Repository`],
/// which carries [`isolated_defaults`]. The repository's local config holds
/// [`FIXTURE_CONFIG`]: a fixed identity, no signing, no CRLF conversion and
/// no hooks, so results do not depend on the developer's machine.
#[derive(Debug)]
pub struct TestRepo {
    dir: tempfile::TempDir,
    repo: Repository,
    origin: Option<Repository>,
    commits: AtomicU64,
}

impl TestRepo {
    /// An empty repository with no commits.
    pub async fn new() -> crate::Result<Self> {
        let dir = tempfile::tempdir().map_err(crate::Error::from)?;
        let defaults = isolated_defaults(dir.path())?;
        let repo = init(&dir.path().join("repo"), false, &defaults).await?;
        for (key, value) in FIXTURE_CONFIG {
            let mut set = crate::ConfigCommand::set(*key, *value);
            set.scope(crate::command::config::ConfigScope::Local);
            repo.scope_command(&mut set);
            set.execute().await?;
        }
        Ok(Self {
            dir,
            repo,
            origin: None,
            commits: AtomicU64::new(0),
        })
    }

    /// A repository tracking a bare `origin`: one initial commit, pushed
    /// to `origin/main` with upstream set, and `origin/HEAD` pointing at it.
    pub async fn with_origin() -> crate::Result<Self> {
        let mut fixture = Self::new().await?;
        let defaults = isolated_defaults(fixture.dir.path())?;
        let origin_path = fixture.dir.path().join("origin.git");
        let origin = init(&origin_path, true, &defaults).await?;
        let url = origin_path.to_string_lossy().into_owned();
        fixture
            .repo
            .remote(crate::RemoteCommand::add("origin", url))
            .execute()
            .await?;
        fixture
            .commit("initial commit", &[("README.md", "fixture\n")])
            .await?;
        let mut push = fixture.repo.push();
        push.remote("origin").refspec("main").set_upstream().quiet();
        push.execute().await?;
        fixture
            .repo
            .symbolic_ref(crate::SymbolicRefCommand::set(
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ))
            .execute()
            .await?;
        fixture.origin = Some(origin);
        Ok(fixture)
    }

    /// The repository handle.
    #[must_use]
    pub fn repo(&self) -> &Repository {
        &self.repo
    }

    /// The bare origin, for fixtures made with
    /// [`with_origin`](Self::with_origin).
    #[must_use]
    pub fn origin(&self) -> Option<&Repository> {
        self.origin.as_ref()
    }

    /// The temporary directory holding the repository (`repo/`), the
    /// origin (`origin.git/`) and the isolated home.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Write `contents` to `path` (relative to the working tree), creating
    /// parent directories.
    pub fn write(
        &self,
        path: impl AsRef<Path>,
        contents: impl AsRef<[u8]>,
    ) -> crate::Result<PathBuf> {
        let full = self.repo.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(crate::Error::from)?;
        }
        std::fs::write(&full, contents).map_err(crate::Error::from)?;
        Ok(full)
    }

    /// Write `files`, stage them, commit with `message` and return the new
    /// commit id. An empty `files` makes an empty commit.
    ///
    /// Author and committer dates are fixed and advance one second per
    /// commit, so the same sequence of commits gives the same ids.
    pub async fn commit(&self, message: &str, files: &[(&str, &str)]) -> crate::Result<String> {
        for (path, contents) in files {
            self.write(path, contents)?;
        }
        if !files.is_empty() {
            let mut add = self.repo.add();
            add.paths(files.iter().map(|(path, _)| *path));
            add.execute().await?;
        }
        let n = self.commits.fetch_add(1, Ordering::Relaxed);
        let date = format!("{} +0000", BASE_TIMESTAMP + n);
        let mut commit = self.repo.commit();
        commit
            .message(message)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
        if files.is_empty() {
            commit.arg("--allow-empty");
        }
        commit.execute().await?;
        self.repo
            .resolve("HEAD")
            .await?
            .ok_or_else(|| crate::Error::custom("HEAD did not resolve after commit"))
    }

    /// Take the directory guard and the handle apart. The directory is
    /// removed when the guard drops.
    #[must_use]
    pub fn into_parts(self) -> (tempfile::TempDir, Repository) {
        (self.dir, self.repo)
    }
}

impl std::ops::Deref for TestRepo {
    type Target = Repository;

    fn deref(&self) -> &Repository {
        &self.repo
    }
}

/// `git init [--bare] <path>` on `main`, without `--initial-branch` (which
/// needs git 2.28).
async fn init(path: &Path, bare: bool, defaults: &CommandDefaults) -> crate::Result<Repository> {
    std::fs::create_dir_all(path).map_err(crate::Error::from)?;
    let mut init = crate::InitCommand::in_directory(path);
    init.quiet();
    if bare {
        init.bare();
    }
    defaults.apply_to(init.get_executor_mut());
    init.execute().await?;
    let repo = Repository::new_unchecked(path).with_defaults(defaults.clone());
    repo.symbolic_ref(crate::SymbolicRefCommand::set("HEAD", "refs/heads/main"))
        .execute()
        .await?;
    Ok(repo)
}
