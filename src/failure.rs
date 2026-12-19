//! Classifying failures into kinds callers can act on.
//!
//! [`Error::kind`](crate::Error::kind) returns a [`GitFailureKind`] for every
//! error. Failures that come from the process itself (timeout,
//! cancellation, capture limit, spawn and I/O problems) get their own kinds
//! from the error variant, never from partial stderr. When git exits with a
//! non-zero status, the kind comes from git's messages, matched
//! case-insensitively against substrings that have been stable across git
//! versions.
//!
//! # Message mapping
//!
//! Checked in this order; the first match wins. Unless noted, patterns are
//! matched against stderr only.
//!
//! | Kind | Messages (substrings) |
//! |---|---|
//! | [`Tls`](GitFailureKind::Tls) | `SSL certificate problem`, `certificate verification failed`, `certificate verify failed`, `SSL routines`, `schannel:`, `gnutls_handshake`, `Host key verification failed` |
//! | [`NotAuthenticated`](GitFailureKind::NotAuthenticated) | `Authentication failed`, `could not read Username`, `could not read Password`, `terminal prompts disabled`, `Permission denied (publickey`, `Invalid username or password`, `HTTP Basic: Access denied`, `returned error: 401`, `returned error: 403` |
//! | [`NotARepository`](GitFailureKind::NotARepository) | `not a git repository` |
//! | [`NoSuchRemote`](GitFailureKind::NoSuchRemote) | `No such remote` |
//! | [`RemoteRefNotFound`](GitFailureKind::RemoteRefNotFound) | `couldn't find remote ref`, `remote ref does not exist`, `src refspec` |
//! | [`RemoteUnreachable`](GitFailureKind::RemoteUnreachable) | `Could not resolve host`, `Connection refused`, `Connection timed out`, `Network is unreachable`, `No route to host`, `does not appear to be a git repository`, `Could not read from remote repository`, `Repository not found`, `returned error: 404`, `Failed to connect`, `unable to access`, `remote end hung up unexpectedly`, `repository '…' does not exist` |
//! | [`PushRejected`](GitFailureKind::PushRejected) | `[rejected]`, `[remote rejected]`, `Updates were rejected`, `failed to push some refs` |
//! | [`Conflict`](GitFailureKind::Conflict) | `CONFLICT (`, `Automatic merge failed`, `could not apply`, `needs merge`, `resolve your current index first`, `unmerged files` (stderr or stdout: `git merge` reports conflicts on stdout) |
//! | [`LocalChanges`](GitFailureKind::LocalChanges) | `would be overwritten by`, `commit your changes or stash them`, `You have unstaged changes` |
//! | [`Locked`](GitFailureKind::Locked) | `.lock': File exists`, `cannot lock ref`, `Another git process seems to be running` |
//! | [`NotFound`](GitFailureKind::NotFound) | `unknown revision`, `bad revision`, `Not a valid object name`, `invalid object name`, `did not match any file`, `invalid reference`, `not a valid ref`, `Needed a single revision`, `ambiguous argument`, `bad object`, `' does not exist in '` |
//! | [`Other`](GitFailureKind::Other) | anything else |
//!
//! Git cannot tell an unknown remote name from a path when you fetch or push
//! by name: it reads `git fetch nope` as a path and reports `'nope' does not
//! appear to be a git repository`, which maps to `RemoteUnreachable`.
//! `NoSuchRemote` comes from `git remote` subcommands.
//!
//! # Locale
//!
//! The patterns are git's English messages. Under a translated locale most
//! failures classify as [`Other`](GitFailureKind::Other). Run commands with
//! [`GitCommand::c_locale`](crate::GitCommand::c_locale) or
//! [`CommandDefaults::c_locale`](crate::CommandDefaults::c_locale) (both set
//! `LC_ALL=C`) when you rely on classification.

use crate::error::Error;
use crate::execution::ExecutionFailureKind;
use crate::output::ProcessStatus;
use std::fmt;

/// What kind of failure an [`Error`] represents.
///
/// See the [module docs](self) for how git's messages map to kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GitFailureKind {
    /// The working directory (or the path given) is not inside a repository.
    NotARepository,
    /// Credentials were missing or rejected.
    NotAuthenticated,
    /// The remote could not be reached, or the URL does not name a
    /// repository.
    RemoteUnreachable,
    /// A `git remote` subcommand named a remote that is not configured.
    NoSuchRemote,
    /// A ref requested from, or pushed to, the remote does not exist there.
    RemoteRefNotFound,
    /// A local revision, object, ref or pathspec does not exist.
    NotFound,
    /// A TLS certificate or SSH host key could not be verified.
    Tls,
    /// A merge, rebase, cherry-pick, revert or apply stopped on conflicts,
    /// or the index has unresolved conflicts.
    Conflict,
    /// The remote refused a push (non-fast-forward, hook, protection).
    PushRejected,
    /// Local changes would be overwritten.
    LocalChanges,
    /// A lock file is held by another git process (or left behind by one).
    Locked,
    /// Git exited non-zero with a message this crate does not classify.
    Other,
    /// The child was killed by a signal or ended without an exit code.
    Terminated,
    /// The execution timed out.
    TimedOut,
    /// The execution was cancelled through a cancellation token.
    Cancelled,
    /// An output stream exceeded its capture limit.
    CaptureLimit,
    /// The git binary was not found.
    GitNotFound,
    /// The installed git is older than required.
    UnsupportedVersion,
    /// A builder was given invalid arguments; git did not run.
    InvalidArguments,
    /// Git's output could not be parsed.
    Parse,
    /// Spawning git, or reading from or writing to it, failed.
    Io,
}

impl GitFailureKind {
    /// Classify a non-zero git exit from its captured streams.
    ///
    /// Most patterns are matched against `stderr` only; conflict reports
    /// are also looked for in `stdout`, where `git merge` prints them.
    #[must_use]
    pub fn from_output(stdout: &[u8], stderr: &[u8]) -> Self {
        let stderr = String::from_utf8_lossy(stderr).to_lowercase();
        let has = |patterns: &[&str]| patterns.iter().any(|p| stderr.contains(p));

        if has(TLS) {
            Self::Tls
        } else if has(AUTH) {
            Self::NotAuthenticated
        } else if has(NOT_A_REPOSITORY) {
            Self::NotARepository
        } else if has(NO_SUCH_REMOTE) {
            Self::NoSuchRemote
        } else if has(REMOTE_REF) {
            Self::RemoteRefNotFound
        } else if has(UNREACHABLE) || missing_repository(&stderr) {
            Self::RemoteUnreachable
        } else if has(REJECTED) {
            Self::PushRejected
        } else if has(CONFLICT) || {
            let stdout = String::from_utf8_lossy(stdout).to_lowercase();
            CONFLICT.iter().any(|p| stdout.contains(p))
        } {
            Self::Conflict
        } else if has(LOCAL_CHANGES) {
            Self::LocalChanges
        } else if has(LOCKED) {
            Self::Locked
        } else if has(NOT_FOUND) {
            Self::NotFound
        } else {
            Self::Other
        }
    }

    /// A short, stable label such as `"not_authenticated"`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotARepository => "not_a_repository",
            Self::NotAuthenticated => "not_authenticated",
            Self::RemoteUnreachable => "remote_unreachable",
            Self::NoSuchRemote => "no_such_remote",
            Self::RemoteRefNotFound => "remote_ref_not_found",
            Self::NotFound => "not_found",
            Self::Tls => "tls",
            Self::Conflict => "conflict",
            Self::PushRejected => "push_rejected",
            Self::LocalChanges => "local_changes",
            Self::Locked => "locked",
            Self::Other => "other",
            Self::Terminated => "terminated",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::CaptureLimit => "capture_limit",
            Self::GitNotFound => "git_not_found",
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidArguments => "invalid_arguments",
            Self::Parse => "parse",
            Self::Io => "io",
        }
    }

    /// A one-line suggestion for common kinds, suitable for showing to a
    /// person.
    #[must_use]
    pub fn hint(self) -> Option<&'static str> {
        Some(match self {
            Self::NotARepository => {
                "run inside a repository, or point the command at one with current_dir"
            }
            Self::NotAuthenticated => {
                "check the credential helper or SSH key; set GIT_TERMINAL_PROMPT=0 to fail instead of prompting"
            }
            Self::RemoteUnreachable => "check the remote URL and network connectivity",
            Self::NoSuchRemote => "list configured remotes with `git remote`",
            Self::RemoteRefNotFound => "check the branch or tag name on the remote",
            Self::Tls => {
                "check the server certificate (http.sslCAInfo) or the SSH known_hosts entry"
            }
            Self::Conflict => "resolve the conflicts, then continue or abort the operation",
            Self::PushRejected => "fetch and integrate the remote changes, then push again",
            Self::LocalChanges => "commit or stash local changes first",
            Self::Locked => {
                "another git process may be running; if not, remove the stale .lock file"
            }
            Self::GitNotFound => "install git or set PATH so it can be found",
            _ => return None,
        })
    }
}

impl fmt::Display for GitFailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Error {
    /// Classify this error. See [`GitFailureKind`] and the
    /// [`failure`](crate::failure) module docs for the mapping.
    ///
    /// Classification is additive: the raw fields of
    /// [`Error::CommandFailed`] are unchanged.
    #[must_use]
    pub fn kind(&self) -> GitFailureKind {
        match self {
            Self::CommandFailed {
                status,
                stdout,
                stderr,
                ..
            } => match status {
                ProcessStatus::Exited { .. } => GitFailureKind::from_output(stdout, stderr),
                _ => GitFailureKind::Terminated,
            },
            Self::Execution { failure } => match failure.kind {
                ExecutionFailureKind::Cancelled => GitFailureKind::Cancelled,
                ExecutionFailureKind::TimedOut { .. } => GitFailureKind::TimedOut,
                ExecutionFailureKind::CaptureLimit { .. } => GitFailureKind::CaptureLimit,
                _ => GitFailureKind::Io,
            },
            Self::Timeout { .. } => GitFailureKind::TimedOut,
            Self::GitNotFound => GitFailureKind::GitNotFound,
            Self::UnsupportedVersion { .. } => GitFailureKind::UnsupportedVersion,
            Self::InvalidConfig { .. } => GitFailureKind::InvalidArguments,
            Self::ParseError { .. } => GitFailureKind::Parse,
            Self::NotARepository { .. } => GitFailureKind::NotARepository,
            Self::Io { .. } => GitFailureKind::Io,
            Self::Custom { .. } => GitFailureKind::Other,
        }
    }

    /// Shorthand for `self.kind().hint()`.
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        self.kind().hint()
    }
}

const TLS: &[&str] = &[
    "ssl certificate problem",
    "certificate verification failed",
    "certificate verify failed",
    "ssl routines",
    "schannel:",
    "gnutls_handshake",
    "host key verification failed",
];

const AUTH: &[&str] = &[
    "authentication failed",
    "could not read username",
    "could not read password",
    "terminal prompts disabled",
    "permission denied (publickey",
    "invalid username or password",
    "http basic: access denied",
    "returned error: 401",
    "returned error: 403",
];

const NOT_A_REPOSITORY: &[&str] = &["not a git repository"];

const NO_SUCH_REMOTE: &[&str] = &["no such remote"];

const REMOTE_REF: &[&str] = &[
    "couldn't find remote ref",
    "remote ref does not exist",
    "src refspec",
];

const UNREACHABLE: &[&str] = &[
    "could not resolve host",
    "connection refused",
    "connection timed out",
    "network is unreachable",
    "no route to host",
    "does not appear to be a git repository",
    "could not read from remote repository",
    "repository not found",
    "returned error: 404",
    "failed to connect",
    "unable to access",
    "remote end hung up unexpectedly",
];

const REJECTED: &[&str] = &[
    "[rejected]",
    "[remote rejected]",
    "updates were rejected",
    "failed to push some refs",
];

const CONFLICT: &[&str] = &[
    "conflict (",
    "automatic merge failed",
    "could not apply",
    "needs merge",
    "resolve your current index first",
    "unmerged files",
];

const LOCAL_CHANGES: &[&str] = &[
    "would be overwritten by",
    "commit your changes or stash them",
    "you have unstaged changes",
];

const LOCKED: &[&str] = &[
    ".lock': file exists",
    "cannot lock ref",
    "another git process seems to be running",
];

const NOT_FOUND: &[&str] = &[
    "unknown revision",
    "bad revision",
    "not a valid object name",
    "invalid object name",
    "did not match any file",
    "invalid reference",
    "not a valid ref",
    "needed a single revision",
    "ambiguous argument",
    "bad object",
    "' does not exist in '",
];

/// `fatal: repository '<url>' does not exist` (clone/fetch of a local path).
fn missing_repository(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains("repository '") && line.contains("' does not exist"))
}

#[cfg(test)]
mod tests {
    use super::GitFailureKind::{self, *};

    fn kind(stderr: &str) -> GitFailureKind {
        GitFailureKind::from_output(b"", stderr.as_bytes())
    }

    #[test]
    fn classifies_git_messages() {
        let cases = [
            (
                "fatal: not a git repository (or any of the parent directories): .git",
                NotARepository,
            ),
            (
                "fatal: Authentication failed for 'https://example.com/r.git/'",
                NotAuthenticated,
            ),
            (
                "fatal: could not read Username for 'https://example.com': terminal prompts disabled",
                NotAuthenticated,
            ),
            (
                "git@example.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                NotAuthenticated,
            ),
            (
                "fatal: unable to access 'https://example.com/': SSL certificate problem: self-signed certificate",
                Tls,
            ),
            (
                "Host key verification failed.\nfatal: Could not read from remote repository.",
                Tls,
            ),
            (
                "fatal: unable to access 'https://nope.invalid/': Could not resolve host: nope.invalid",
                RemoteUnreachable,
            ),
            (
                "fatal: '/missing' does not appear to be a git repository\nfatal: Could not read from remote repository.",
                RemoteUnreachable,
            ),
            (
                "fatal: repository '/missing' does not exist",
                RemoteUnreachable,
            ),
            (
                "remote: Repository not found.\nfatal: repository 'https://example.com/r.git/' not found",
                RemoteUnreachable,
            ),
            ("error: No such remote 'nope'", NoSuchRemote),
            ("fatal: couldn't find remote ref nope", RemoteRefNotFound),
            (
                "error: src refspec nope does not match any\nerror: failed to push some refs to 'origin'",
                RemoteRefNotFound,
            ),
            (
                " ! [rejected]        main -> main (non-fast-forward)\nerror: failed to push some refs to 'origin'",
                PushRejected,
            ),
            ("error: could not apply 1234567... change", Conflict),
            (
                "error: Your local changes to the following files would be overwritten by checkout:",
                LocalChanges,
            ),
            (
                "fatal: Unable to create '/r/.git/index.lock': File exists.",
                Locked,
            ),
            (
                "fatal: ambiguous argument 'nope': unknown revision or path not in the working tree.",
                NotFound,
            ),
            ("fatal: Not a valid object name nope", NotFound),
            (
                "error: pathspec 'nope' did not match any file(s) known to git",
                NotFound,
            ),
            ("fatal: path 'x' does not exist in 'HEAD'", NotFound),
            ("fatal: something new", Other),
            ("", Other),
        ];
        for (stderr, expected) in cases {
            assert_eq!(kind(stderr), expected, "{stderr}");
        }
    }

    #[test]
    fn merge_conflicts_are_read_from_stdout() {
        let stdout = b"Auto-merging a.txt\nCONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed; fix conflicts and then commit the result.\n";
        assert_eq!(GitFailureKind::from_output(stdout, b""), Conflict);
        // Other kinds are never taken from stdout.
        assert_eq!(
            GitFailureKind::from_output(b"fatal: not a git repository", b""),
            Other
        );
    }

    #[test]
    fn classification_ignores_case() {
        assert_eq!(kind("FATAL: AUTHENTICATION FAILED"), NotAuthenticated);
    }
}
