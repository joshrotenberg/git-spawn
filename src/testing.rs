//! Test support (feature `testing`).
//!
//! [`RecordingRunner`] is a fake [`GitRunner`] for unit tests of code that
//! uses this crate: it records every [`Invocation`] and returns scripted
//! results, so no `git` binary or repository is needed.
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

use crate::command::CommandOutput;
use crate::error::{Error, Result};
use crate::execution::{
    CaptureReport, CleanupReport, ExecutionFailure, ExecutionFailureKind, OutputStream,
};
use crate::output::ProcessStatus;
use crate::runner::{GitRunner, Invocation};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::fmt;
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
