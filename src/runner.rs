//! A pluggable process layer.
//!
//! Every command builds an [`Invocation`] (resolved program, full argv,
//! working directory, environment, stdin and limits) and hands it to a
//! [`GitRunner`]. By default that is [`ProcessRunner`], which spawns git.
//! Set another runner per command with
//! [`GitCommand::runner`](crate::GitCommand::runner), per executor with
//! [`CommandExecutor::runner`](crate::CommandExecutor::runner), or for a
//! whole [`Repository`](crate::Repository) with
//! [`CommandDefaults::runner`](crate::CommandDefaults::runner).
//!
//! With a custom runner, git is not looked up on `PATH` and its version is
//! not probed: the invocation's program is the configured `git_program`, or
//! `git`. Version requirements are still checked against an
//! `assume_git_version` value when one is set.
//!
//! The `testing` feature ships `testing::RecordingRunner`, a fake that
//! records invocations and returns scripted results.
//!
//! # Blocking execution
//!
//! The `blocking` APIs poll the runner's future without an async runtime, so
//! a custom runner used there must finish without waiting on I/O or timers
//! (the recording fake does). [`ProcessRunner`] handles both modes.
//!
//! # Redirected output
//!
//! With a custom runner, `execute_redirected` runs the invocation with
//! captured output and then copies each stream to its sink.

use crate::command::{CommandExecutor, CommandOutput, StdinMode};
use crate::env::EnvironmentBase;
use crate::error::Result;
use crate::execution::{CancellationToken, OutputLimits};
use async_trait::async_trait;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Everything needed to run one git process.
#[derive(Clone)]
#[non_exhaustive]
pub struct Invocation {
    /// Program to run: an absolute path for [`ProcessRunner`], or the
    /// configured `git_program` (default `git`) for a custom runner.
    pub program: PathBuf,
    /// Full argv after the program: global args, typed args, raw args.
    pub args: Vec<OsString>,
    /// Working directory, if set.
    pub cwd: Option<PathBuf>,
    /// Starting environment.
    pub env_base: EnvironmentBase,
    /// Ordered environment updates; `None` removes a variable.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// Stdin policy.
    pub stdin: StdinMode,
    /// Execution deadline.
    pub timeout: Option<Duration>,
    /// Cancellation token, if any.
    pub cancellation: Option<CancellationToken>,
    /// Capture limits.
    pub output_limits: OutputLimits,
    /// How long cleanup may take after a timeout or cancellation.
    pub cleanup_timeout: Duration,
}

impl Invocation {
    /// The argv, decoded lossily, for assertions and logs.
    #[must_use]
    pub fn args_lossy(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    /// The last update for `key`: `Some(Some(value))` when set,
    /// `Some(None)` when removed, `None` when not touched.
    #[must_use]
    pub fn env_update(&self, key: impl AsRef<OsStr>) -> Option<Option<&OsStr>> {
        let key = key.as_ref();
        self.env
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_deref())
    }

    /// The first argument after the leading global options (`-c k=v`,
    /// `--git-dir X`, ...), usually the git subcommand.
    #[must_use]
    pub fn subcommand(&self) -> Option<&OsStr> {
        let mut args = self.args.iter();
        while let Some(arg) = args.next() {
            let bytes = arg.as_encoded_bytes();
            match bytes {
                b"-c" | b"-C" | b"--git-dir" | b"--work-tree" | b"--namespace" => {
                    args.next();
                }
                _ if bytes.first() == Some(&b'-') => {}
                _ => return Some(arg),
            }
        }
        None
    }
}

impl fmt::Debug for Invocation {
    // Arguments and environment values can hold credentials; report shape
    // only, like `CommandExecutor`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invocation")
            .field("argument_count", &self.args.len())
            .field("has_cwd", &self.cwd.is_some())
            .field("environment_update_count", &self.env.len())
            .field("env_base", &self.env_base)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Runs a git [`Invocation`] and returns its output for any exit status.
///
/// Return [`Error::Execution`](crate::Error::Execution) for timeouts,
/// cancellation and capture-limit failures, and
/// [`Error::Io`](crate::Error::Io) for spawn problems, as
/// [`ProcessRunner`] does. Non-zero exits are returned as output; the
/// executor turns them into [`Error::CommandFailed`](crate::Error::CommandFailed)
/// where the command calls for it.
#[async_trait]
pub trait GitRunner: Send + Sync {
    /// Run one invocation.
    async fn run(&self, invocation: Invocation) -> Result<CommandOutput>;
}

/// The default runner: spawns the program as a child process with process
/// group (Unix) or Job Object (Windows) containment, timeouts, cancellation
/// and capture limits.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessRunner;

#[async_trait]
impl GitRunner for ProcessRunner {
    async fn run(&self, invocation: Invocation) -> Result<CommandOutput> {
        let executor = CommandExecutor::from_invocation(&invocation);
        executor
            .run_process(&invocation.program, &invocation.args)
            .await
    }
}

/// A cloneable handle to a runner, stored on executors and defaults.
///
/// Two handles are equal when they point at the same runner.
#[derive(Clone)]
pub struct SharedRunner(Arc<dyn GitRunner>);

impl SharedRunner {
    /// Wrap a runner.
    pub fn new(runner: impl GitRunner + 'static) -> Self {
        Self(Arc::new(runner))
    }

    /// The runner.
    #[must_use]
    pub fn get(&self) -> &dyn GitRunner {
        &*self.0
    }
}

impl<R: GitRunner + 'static> From<R> for SharedRunner {
    fn from(runner: R) -> Self {
        Self::new(runner)
    }
}

impl From<Arc<dyn GitRunner>> for SharedRunner {
    fn from(runner: Arc<dyn GitRunner>) -> Self {
        Self(runner)
    }
}

impl PartialEq for SharedRunner {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SharedRunner {}

impl fmt::Debug for SharedRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedRunner")
    }
}
