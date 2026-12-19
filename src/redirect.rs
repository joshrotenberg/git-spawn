//! Sending command output somewhere other than memory.
//!
//! By default both output streams are captured into
//! [`CommandOutput`]. Some outputs are large and are
//! meant for a file: `diff --binary`, `format-patch --stdout`, `archive`,
//! `bundle create -`, or `cat-file` of a large blob. Pass an [`OutputSink`]
//! for each stream to
//! [`execute_redirected`](crate::GitCommand::execute_redirected):
//!
//! - [`OutputSink::File`] hands the file to `git` as its stdout or stderr.
//!   Git writes directly; nothing passes through this process.
//! - [`OutputSink::Writer`] pipes the stream and copies each chunk into an
//!   async writer as it arrives, so memory use does not grow with output
//!   size.
//! - [`OutputSink::Null`] discards the stream.
//! - [`OutputSink::Capture`] keeps the default behavior.
//!
//! If execution is interrupted (timeout, cancellation, a failed writer),
//! bytes still drained from a writer-backed pipe during cleanup are not
//! sent to the writer; they are kept in the
//! [`ExecutionFailure`](crate::ExecutionFailure)'s `stdout`/`stderr`, so the
//! writer's bytes followed by the failure's bytes are everything git wrote.
//!
//! A redirected stream is otherwise never retained, so its
//! [`OutputLimits`](crate::OutputLimits) entry does not apply. Timeouts,
//! cancellation, and process-group or Job Object cleanup work as for
//! captured execution.
//!
//! ```no_run
//! use git_spawn::redirect::OutputSink;
//! use git_spawn::{GitCommand, Repository};
//!
//! # async fn example() -> git_spawn::Result<()> {
//! let repo = Repository::open("/repo")?;
//! let file = std::fs::File::create("/tmp/changes.diff")?;
//! let result = repo
//!     .diff()
//!     .arg("--binary")
//!     .arg("HEAD~1")
//!     .arg("HEAD")
//!     .execute_redirected(OutputSink::File(file), OutputSink::Capture)
//!     .await?;
//! println!("wrote {:?} bytes", result.stdout_written);
//! # Ok(())
//! # }
//! ```

use crate::execution::StreamTarget;
use crate::output::CommandOutput;
use std::fs::File;
use std::io::Seek;
use std::process::Stdio;
use tokio::io::AsyncWrite;

/// Destination for one output stream.
pub enum OutputSink<'a> {
    /// Capture into [`CommandOutput`] (the default for ordinary execution).
    Capture,
    /// Discard the stream.
    Null,
    /// Give this file to `git` as the stream's destination. Git writes at the
    /// file's current position (or appends, if it was opened for append).
    File(File),
    /// Copy the stream into this writer as it arrives. The writer is flushed
    /// after the process completes successfully.
    Writer(&'a mut (dyn AsyncWrite + Send + Unpin)),
}

impl std::fmt::Debug for OutputSink<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            OutputSink::Capture => "Capture",
            OutputSink::Null => "Null",
            OutputSink::File(_) => "File",
            OutputSink::Writer(_) => "Writer",
        })
    }
}

impl From<File> for OutputSink<'_> {
    fn from(file: File) -> Self {
        OutputSink::File(file)
    }
}

/// Output of a redirected execution.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RedirectedOutput {
    /// Process status and any captured stream. A redirected stream's bytes
    /// are empty here.
    pub output: CommandOutput,
    /// Bytes delivered to a redirected stdout: counted for a writer, and
    /// measured as the change in file position for a seekable file. `None`
    /// for a captured or discarded stream, or a file whose position cannot
    /// be read. A file opened for append whose position has never moved
    /// starts at 0, so its count also includes the file's earlier content.
    pub stdout_written: Option<u64>,
    /// Bytes delivered to a redirected stderr, as for
    /// [`stdout_written`](Self::stdout_written).
    pub stderr_written: Option<u64>,
}

/// How bytes written to a stream are measured once the process completes.
pub(crate) enum WriteProbe {
    None,
    Counted,
    File { file: File, start: u64 },
}

impl WriteProbe {
    pub(crate) fn finish(self, counted: u64) -> Option<u64> {
        match self {
            WriteProbe::None => None,
            WriteProbe::Counted => Some(counted),
            WriteProbe::File { mut file, start } => file
                .stream_position()
                .ok()
                .map(|end| end.saturating_sub(start)),
        }
    }
}

impl<'a> OutputSink<'a> {
    /// Split the sink into a child stdio choice, a run-loop target, and a
    /// probe for bytes written.
    pub(crate) fn prepare(self) -> std::io::Result<(Stdio, StreamTarget<'a>, WriteProbe)> {
        Ok(match self {
            OutputSink::Capture => (Stdio::piped(), StreamTarget::Capture, WriteProbe::None),
            OutputSink::Null => (Stdio::null(), StreamTarget::Child, WriteProbe::None),
            OutputSink::File(file) => {
                // The clone shares the file position with the handle the
                // child receives, so the position after exit tells how far
                // git wrote.
                let mut probe_file = file.try_clone()?;
                let probe = match probe_file.stream_position() {
                    Ok(start) => WriteProbe::File {
                        file: probe_file,
                        start,
                    },
                    Err(_) => WriteProbe::None,
                };
                (Stdio::from(file), StreamTarget::Child, probe)
            }
            OutputSink::Writer(writer) => (
                Stdio::piped(),
                StreamTarget::Writer(writer),
                WriteProbe::Counted,
            ),
        })
    }
}

/// Copy captured output into the sinks: the redirect path for a custom
/// [`GitRunner`](crate::runner::GitRunner), which always captures.
pub(crate) async fn deliver(
    mut output: CommandOutput,
    stdout: OutputSink<'_>,
    stderr: OutputSink<'_>,
) -> crate::error::Result<RedirectedOutput> {
    let stdout_bytes = std::mem::take(&mut output.stdout);
    let stderr_bytes = std::mem::take(&mut output.stderr);
    let (kept, stdout_written) = deliver_one(stdout_bytes, stdout).await?;
    output.stdout = kept;
    let (kept, stderr_written) = deliver_one(stderr_bytes, stderr).await?;
    output.stderr = kept;
    Ok(RedirectedOutput {
        output,
        stdout_written,
        stderr_written,
    })
}

async fn deliver_one(
    bytes: Vec<u8>,
    sink: OutputSink<'_>,
) -> crate::error::Result<(Vec<u8>, Option<u64>)> {
    use std::io::Write as _;
    use tokio::io::AsyncWriteExt as _;
    let written = bytes.len() as u64;
    match sink {
        OutputSink::Capture => Ok((bytes, None)),
        OutputSink::Null => Ok((Vec::new(), None)),
        OutputSink::File(mut file) => {
            file.write_all(&bytes)
                .and_then(|()| file.flush())
                .map_err(crate::error::Error::from)?;
            Ok((Vec::new(), Some(written)))
        }
        OutputSink::Writer(writer) => {
            writer
                .write_all(&bytes)
                .await
                .map_err(crate::error::Error::from)?;
            writer.flush().await.map_err(crate::error::Error::from)?;
            Ok((Vec::new(), Some(written)))
        }
    }
}
