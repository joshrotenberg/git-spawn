//! Blocking execution without an async runtime (feature `blocking`).
//!
//! The same command builders run synchronously through
//! [`GitCommand::execute_blocking`](crate::GitCommand::execute_blocking),
//! [`execute_raw_blocking`](crate::GitCommand::execute_raw_blocking) and
//! [`execute_raw_unchecked_blocking`](crate::GitCommand::execute_raw_unchecked_blocking),
//! with identical argv, environment, decoded output and error types.
//!
//! The blocking path spawns `git` with [`std::process`] and drains its pipes
//! on short-lived threads. It does not start or need a tokio runtime, so it
//! can be called from a plain `main`, a hook process, or a
//! `spawn_blocking` thread. Calling it on an async worker thread blocks that
//! thread for the duration of the command, as any blocking call does.
//!
//! # Equivalence with the async path
//!
//! | Behavior | Blocking |
//! |---|---|
//! | Arguments, environment, cwd, stdin policy | Same builder, same values |
//! | Timeout | Same deadline; the git process group (Unix) or Job Object (Windows) is terminated |
//! | Cancellation | Same [`CancellationToken`]; checked every few milliseconds instead of being woken |
//! | Output limits, partial output, cleanup report | Same [`Error::Execution`] contents |
//! | Redirected output | Not available; async only |
//!
//! # Why tokio is still a dependency
//!
//! Every command's typed decoding lives in its async `execute`. The blocking
//! path reuses it by driving that future on the calling thread while the
//! executor runs the process synchronously, so the future never waits on
//! anything and no reactor is involved. The async trait and its types still
//! mention tokio, so tokio stays a compile-time dependency even when only
//! the blocking API is used.
//!
//! ```no_run
//! use git_spawn::{GitCommand, Repository};
//!
//! fn main() -> git_spawn::Result<()> {
//!     let repo = Repository::open("/repo")?;
//!     let head = repo.rev_parse().arg("HEAD").execute_blocking()?;
//!     println!("{head}");
//!     Ok(())
//! }
//! ```

use crate::error::{Error, Result};
use crate::execution::{
    CancellationToken, CaptureReport, CleanupReport, ExecutionFailure, ExecutionFailureKind,
    OutputLimits, OutputStream, TerminationOutcome, append_partial, map_spawn_error,
};
use crate::output::{CommandOutput, ProcessStatus};
use std::cell::Cell;
use std::future::Future;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

/// How often the wait loop checks cancellation and the child's status.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// Whether the current thread is driving a command through [`block_on`].
pub(crate) fn is_active() -> bool {
    ACTIVE.with(Cell::get)
}

/// Drive `future` to completion on this thread with blocking execution
/// enabled.
///
/// In blocking mode the executor completes each process synchronously, so a
/// command's `execute` future is ready on its first poll. A future that is
/// still pending would be waiting on something this mode cannot provide.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|active| active.set(self.0));
        }
    }
    let _reset = Reset(ACTIVE.with(|active| active.replace(true)));

    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!(
            "git-spawn blocking execution reached an await that is not supported in blocking mode"
        ),
    }
}

enum Event {
    Eof(OutputStream),
    LimitExceeded(OutputStream, usize),
    ReadFailed(OutputStream, String),
    InputDone,
    InputFailed(String),
}

/// One output pipe drained on its own thread into a shared buffer.
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<Mutex<bool>>,
}

impl Capture {
    fn spawn<R: Read + Send + 'static>(
        mut pipe: R,
        stream: OutputStream,
        limit: Option<usize>,
        events: Sender<Event>,
    ) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let truncated = Arc::new(Mutex::new(false));
        let (shared_bytes, shared_truncated) = (bytes.clone(), truncated.clone());
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut reported = false;
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => {
                        let _ = events.send(Event::Eof(stream));
                        return;
                    }
                    Ok(n) => {
                        let overflow = {
                            let mut dst = shared_bytes.lock().unwrap();
                            append_partial(&mut dst, &buf[..n], limit)
                        };
                        if overflow {
                            *shared_truncated.lock().unwrap() = true;
                            if !reported {
                                reported = true;
                                let limit = limit.expect("overflow implies a limit");
                                let _ = events.send(Event::LimitExceeded(stream, limit));
                            }
                            // Keep draining so the child is never blocked on
                            // a full pipe while cleanup runs.
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        let _ = events.send(Event::ReadFailed(stream, error.to_string()));
                        return;
                    }
                }
            }
        });
        Self { bytes, truncated }
    }

    fn take(&self) -> (Vec<u8>, bool) {
        let bytes = std::mem::take(&mut *self.bytes.lock().unwrap());
        (bytes, *self.truncated.lock().unwrap())
    }
}

struct Owned {
    child: Child,
    reaped: bool,
    #[cfg(windows)]
    job: Option<crate::execution::WindowsJob>,
}

impl Owned {
    fn terminate_tree(&self) -> TerminationOutcome {
        #[cfg(windows)]
        {
            match &self.job {
                Some(job) => job.terminate(),
                None => TerminationOutcome::Unavailable,
            }
        }
        #[cfg(unix)]
        {
            if self.reaped {
                return TerminationOutcome::AlreadyExited;
            }
            crate::execution::kill_process_group(self.child.id())
        }
        #[cfg(not(any(unix, windows)))]
        {
            TerminationOutcome::Unavailable
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // Only reached armed on a panic or an early error return.
        if !self.reaped {
            self.terminate_tree();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Run a configured command synchronously, mirroring
/// [`crate::execution::run`].
pub(crate) fn run(
    mut command: Command,
    input: Option<&[u8]>,
    timeout: Option<Duration>,
    cancellation: Option<&CancellationToken>,
    limits: OutputLimits,
    cleanup_timeout: Duration,
) -> Result<CommandOutput> {
    let started = Instant::now();
    let deadline = timeout
        .map(|duration| {
            started.checked_add(duration).ok_or_else(|| {
                Error::invalid_config("command timeout is too large for an instant deadline")
            })
        })
        .transpose()?;
    if started.checked_add(cleanup_timeout).is_none() {
        return Err(Error::invalid_config(
            "cleanup timeout is too large for an instant deadline",
        ));
    }
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(execution_error(
            ExecutionFailureKind::Cancelled,
            None,
            Vec::new(),
            Vec::new(),
            CleanupReport::default(),
            CaptureReport::default(),
        ));
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
        command.creation_flags(CREATE_SUSPENDED);
    }
    let child = command.spawn().map_err(map_spawn_error)?;
    let mut owned = Owned {
        child,
        reaped: false,
        #[cfg(windows)]
        job: None,
    };
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let contained = crate::execution::WindowsJob::assign(owned.child.as_raw_handle())
            .map(|job| owned.job = Some(job))
            .and_then(|()| crate::execution::resume_process(owned.child.id()));
        if let Err(error) = contained {
            let kind = ExecutionFailureKind::Containment {
                message: error.to_string(),
            };
            // No pipe has been read yet; the closed channel tells cleanup
            // not to wait for them.
            let (events_tx, events) = mpsc::channel();
            drop(events_tx);
            return Err(fail(
                &mut owned,
                kind,
                &Capture::empty(),
                &Capture::empty(),
                &events,
                CaptureReport::default(),
                cleanup_timeout,
            ));
        }
    }

    let (events_tx, events) = mpsc::channel();
    let stdout = Capture::spawn(
        owned.child.stdout.take().expect("stdout must be piped"),
        OutputStream::Stdout,
        limits.stdout,
        events_tx.clone(),
    );
    let stderr = Capture::spawn(
        owned.child.stderr.take().expect("stderr must be piped"),
        OutputStream::Stderr,
        limits.stderr,
        events_tx.clone(),
    );
    let mut input_done = true;
    if let Some(mut pipe) = owned.child.stdin.take() {
        input_done = false;
        let bytes = input.unwrap_or_default().to_vec();
        let events = events_tx.clone();
        thread::spawn(move || {
            let result = pipe.write_all(&bytes).and_then(|()| pipe.flush());
            drop(pipe);
            let _ = events.send(match result {
                Ok(()) => Event::InputDone,
                Err(error) => Event::InputFailed(error.to_string()),
            });
        });
    }
    drop(events_tx);

    let mut capture = CaptureReport::default();
    let failure = loop {
        if capture.stdout_pipe_eof && capture.stderr_pipe_eof && input_done {
            // Keep the child unreaped until all I/O is complete, as the async
            // path does, so its pid cannot be reused before cleanup.
            match owned.child.try_wait() {
                Ok(Some(status)) => {
                    owned.reaped = true;
                    break Ok(status);
                }
                Ok(None) => {}
                Err(error) => {
                    break Err(ExecutionFailureKind::Wait {
                        message: error.to_string(),
                    });
                }
            }
        }
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            break Err(ExecutionFailureKind::Cancelled);
        }
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break Err(ExecutionFailureKind::TimedOut {
                timeout: timeout.expect("deadline has timeout"),
            });
        }
        let wait = deadline.map_or(POLL_INTERVAL, |end| {
            end.saturating_duration_since(Instant::now())
                .min(POLL_INTERVAL)
        });
        match events.recv_timeout(wait) {
            Ok(Event::Eof(OutputStream::Stdout)) => capture.stdout_pipe_eof = true,
            Ok(Event::Eof(OutputStream::Stderr)) => capture.stderr_pipe_eof = true,
            Ok(Event::InputDone) => input_done = true,
            Ok(Event::LimitExceeded(stream, limit)) => {
                break Err(ExecutionFailureKind::CaptureLimit { stream, limit });
            }
            Ok(Event::ReadFailed(stream, message)) => {
                break Err(ExecutionFailureKind::Read { stream, message });
            }
            Ok(Event::InputFailed(message)) => {
                break Err(ExecutionFailureKind::Input { message });
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
    };

    let status = match failure {
        Ok(status) => status,
        Err(kind) => {
            return Err(fail(
                &mut owned,
                kind,
                &stdout,
                &stderr,
                &events,
                capture,
                cleanup_timeout,
            ));
        }
    };

    // Completion implies no limit was exceeded, so nothing was truncated.
    let (out, _) = stdout.take();
    let (err, _) = stderr.take();

    #[cfg(windows)]
    if let Some(job) = &owned.job {
        if let Err(error) = job.disarm() {
            return Err(execution_error(
                ExecutionFailureKind::Containment {
                    message: error.to_string(),
                },
                Some(status),
                out,
                err,
                CleanupReport {
                    direct_child_reaped: true,
                    process_tree: owned.terminate_tree(),
                    ..CleanupReport::default()
                },
                capture,
            ));
        }
    }

    Ok(CommandOutput::from_process_output(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    }))
}

#[cfg(windows)]
impl Capture {
    fn empty() -> Self {
        Self {
            bytes: Arc::default(),
            truncated: Arc::default(),
        }
    }
}

/// Terminate the process tree, then wait up to `cleanup_timeout` for the
/// child and both pipes, and build the structured failure.
fn fail(
    owned: &mut Owned,
    kind: ExecutionFailureKind,
    stdout: &Capture,
    stderr: &Capture,
    events: &Receiver<Event>,
    mut capture: CaptureReport,
    cleanup_timeout: Duration,
) -> Error {
    let mut cleanup = CleanupReport {
        process_tree: owned.terminate_tree(),
        ..CleanupReport::default()
    };
    let mut status = None;
    if !owned.reaped {
        cleanup.direct_child_kill_requested = owned.child.kill().is_ok();
    }
    let now = Instant::now();
    // The duration was validated before spawn.
    let cleanup_deadline = now.checked_add(cleanup_timeout).unwrap_or(now);
    let mut wait_finished = owned.reaped;
    let mut pipes_finished = false;
    loop {
        if !wait_finished {
            match owned.child.try_wait() {
                Ok(Some(value)) => {
                    owned.reaped = true;
                    wait_finished = true;
                    status = Some(value);
                }
                Ok(None) => {}
                Err(error) => {
                    wait_finished = true;
                    cleanup.direct_child_wait_error = Some(error.to_string());
                }
            }
        }
        pipes_finished |= capture.stdout_pipe_eof && capture.stderr_pipe_eof;
        if wait_finished && pipes_finished {
            break;
        }
        let now = Instant::now();
        if now >= cleanup_deadline {
            break;
        }
        match events.recv_timeout((cleanup_deadline - now).min(POLL_INTERVAL)) {
            Ok(Event::Eof(OutputStream::Stdout)) => capture.stdout_pipe_eof = true,
            Ok(Event::Eof(OutputStream::Stderr)) => capture.stderr_pipe_eof = true,
            // A pipe that fails to read during cleanup is finished.
            Ok(Event::ReadFailed(OutputStream::Stdout, _)) => capture.stdout_pipe_eof = true,
            Ok(Event::ReadFailed(OutputStream::Stderr, _)) => capture.stderr_pipe_eof = true,
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            // Every reader has exited or none was started: only the child
            // is left to wait for.
            Err(RecvTimeoutError::Disconnected) => {
                pipes_finished = true;
                if !wait_finished {
                    thread::sleep(POLL_INTERVAL.min(cleanup_deadline - now));
                }
            }
        }
    }
    cleanup.direct_child_reaped = owned.reaped;
    cleanup.wait_timed_out = !wait_finished;

    let (out, out_truncated) = stdout.take();
    let (err, err_truncated) = stderr.take();
    capture.stdout_truncated |= out_truncated;
    capture.stderr_truncated |= err_truncated;
    execution_error(kind, status, out, err, cleanup, capture)
}

fn execution_error(
    kind: ExecutionFailureKind,
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    cleanup: CleanupReport,
    capture: CaptureReport,
) -> Error {
    Error::Execution {
        failure: Box::new(ExecutionFailure {
            kind,
            status: status.map(ProcessStatus::from_exit_status),
            stdout,
            stderr,
            cleanup,
            capture,
        }),
    }
}
