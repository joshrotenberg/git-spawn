//! Blocking execution against real Git, without an async runtime.
//!
//! Every test is serialized: the equivalence test briefly runs a tokio
//! runtime, and std and tokio child reaping are kept from overlapping.
#![cfg(feature = "blocking")]

use git_spawn::command::config::ConfigCommand;
use git_spawn::{
    CancellationToken, CommandExecutor, Error, ExecutionFailureKind, GitCommand, InitCommand,
    OutputLimits, OutputStream, Repository,
};
use serial_test::serial;
use std::time::Duration;

/// Build a repository with two commits using only the blocking API.
fn blocking_repo() -> (tempfile::TempDir, Repository) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("repo");
    std::fs::create_dir_all(&path).unwrap();
    let mut init = InitCommand::in_directory(&path);
    init.initial_branch("main").quiet();
    let repo = init.execute_blocking().unwrap();
    for (key, value) in [
        ("user.email", "test@example.com"),
        ("user.name", "Test"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("maintenance.auto", "false"),
    ] {
        repo.config(ConfigCommand::set(key, value))
            .execute_blocking()
            .unwrap();
    }
    for (name, message) in [("a.txt", "first"), ("b.txt", "second")] {
        std::fs::write(repo.path().join(name), format!("{name}\n")).unwrap();
        repo.add().path(name).execute_blocking().unwrap();
        repo.commit().message(message).execute_blocking().unwrap();
    }
    (tmp, repo)
}

#[test]
#[serial]
fn blocking_and_async_paths_decode_identical_output() {
    let (_tmp, repo) = blocking_repo();

    let mut log = repo.log();
    log.format("%s|%an").max_count(5);
    let mut rev = repo.rev_parse();
    rev.arg("HEAD");
    let mut status = repo.status();
    status.arg("--porcelain=v2").arg("--branch");
    let mut ident = repo.var(git_spawn::VarCommand::get("GIT_AUTHOR_IDENT"));
    ident
        .env("GIT_AUTHOR_NAME", "Env Author")
        .env("GIT_AUTHOR_DATE", "@0 +0000");
    let mut failing = repo.rev_parse();
    failing.arg("--verify").arg("does-not-exist");

    let blocking = (
        log.execute_blocking().unwrap(),
        rev.execute_blocking().unwrap(),
        status.execute_raw_blocking().unwrap(),
        ident.execute_blocking().unwrap(),
        failing.execute_raw_unchecked_blocking().unwrap(),
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let asynchronous = runtime.block_on(async {
        (
            log.execute().await.unwrap(),
            rev.execute().await.unwrap(),
            status.execute_raw().await.unwrap(),
            ident.execute().await.unwrap(),
            failing.execute_raw_unchecked().await.unwrap(),
        )
    });
    drop(runtime);

    assert_eq!(blocking.0.stdout, asynchronous.0.stdout);
    assert_eq!(blocking.0.stdout_trimmed(), "second|Test\nfirst|Test");
    assert_eq!(blocking.1, asynchronous.1);
    assert_eq!(blocking.1.len(), 40);
    assert_eq!(blocking.2.stdout, asynchronous.2.stdout);
    assert_eq!(blocking.3, asynchronous.3);
    assert!(
        blocking
            .3
            .starts_with("Env Author <test@example.com> 0 +0000")
    );
    assert_eq!(blocking.4.exit_code, asynchronous.4.exit_code);
    assert_ne!(blocking.4.exit_code, 0);
    assert_eq!(blocking.4.stderr, asynchronous.4.stderr);
}

#[test]
#[serial]
fn checked_blocking_execution_reports_command_failure() {
    let (_tmp, repo) = blocking_repo();
    let err = repo
        .rev_parse()
        .arg("--verify")
        .arg("does-not-exist")
        .execute_blocking()
        .unwrap_err();
    assert!(matches!(err, Error::CommandFailed { .. }), "{err:?}");
}

#[test]
#[serial]
fn blocking_stdin_bytes_reach_git() {
    let (_tmp, repo) = blocking_repo();
    let sha = repo
        .hash_object()
        .stdin(b"hello\n".to_vec())
        .execute_blocking()
        .unwrap();
    // `git hash-object --stdin` of "hello\n".
    assert_eq!(sha, "ce013625030ba8dba906f756967f9e9ca394464a");
}

#[test]
#[serial]
fn blocking_capture_limit_is_a_structured_failure() {
    let (_tmp, repo) = blocking_repo();
    let err = repo
        .log()
        .output_limits(OutputLimits {
            stdout: Some(8),
            stderr: None,
        })
        .execute_blocking()
        .unwrap_err();
    let Error::Execution { failure } = err else {
        panic!("expected execution failure, got {err:?}");
    };
    assert_eq!(
        failure.kind,
        ExecutionFailureKind::CaptureLimit {
            stream: OutputStream::Stdout,
            limit: 8
        }
    );
    assert_eq!(failure.stdout.len(), 8);
    assert!(failure.capture.stdout_truncated);
    assert!(failure.cleanup.direct_child_reaped);
}

#[test]
#[serial]
fn blocking_cancellation_before_spawn_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("never-created");
    let token = CancellationToken::new();
    token.cancel();
    let err = CommandExecutor::new()
        .cancellation_token(token)
        .execute_command_os_blocking(vec!["init".into(), target.clone().into_os_string()])
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Execution { ref failure } if failure.kind == ExecutionFailureKind::Cancelled
    ));
    assert!(!target.exists());
}

#[test]
#[serial]
fn blocking_spawn_failure_is_io() {
    let err = CommandExecutor::new()
        .cwd("/definitely/not/a/directory/git-spawn")
        .timeout(Duration::from_secs(5))
        .execute_command_os_blocking(vec!["--version".into()])
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err:?}");
}

/// A private `git` on PATH that blocks after writing a little output, so
/// interruption is observable without relying on installed Git timing.
#[cfg(unix)]
mod fixture {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    const SCRIPT: &str = r#"#!/bin/sh
case "$1" in
  block)
    printf 'out\000'
    printf 'err\377' >&2
    ( sleep 300 ) &
    printf '%s' "$!" > "$GIT_SPAWN_TEST_DESCENDANT_PID"
    printf ready > "$GIT_SPAWN_TEST_READY"
    while :; do /bin/sleep 1; done
    ;;
esac
"#;

    pub(super) struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        pub(super) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let git = bin.join("git");
            std::fs::write(&git, SCRIPT).unwrap();
            std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { dir }
        }

        pub(super) fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        pub(super) fn executor(&self) -> CommandExecutor {
            let path = format!(
                "{}:{}",
                self.path("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            );
            CommandExecutor::new()
                .cwd(self.dir.path())
                .with_env("PATH", path)
                .assume_git_version(git_spawn::GitVersion::new(2, 99, 0))
                .with_env("GIT_SPAWN_TEST_READY", self.path("ready"))
                .with_env("GIT_SPAWN_TEST_DESCENDANT_PID", self.path("descendant.pid"))
        }
    }

    pub(super) fn wait_for(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "fixture never became ready");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn assert_descendant_stops(fixture: &Fixture) {
        let pid: i32 = std::fs::read_to_string(fixture.path("descendant.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let alive = |pid: i32| {
            #[cfg(target_os = "linux")]
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                if let Some((_, rest)) = stat.rsplit_once(") ") {
                    if rest.starts_with('Z') || rest.starts_with('X') {
                        return false;
                    }
                }
            }
            // SAFETY: a zero signal only queries existence.
            unsafe { libc::kill(pid, 0) == 0 }
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) {
            assert!(Instant::now() < deadline, "descendant {pid} survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
fn execution_failure(err: Error) -> Box<git_spawn::ExecutionFailure> {
    match err {
        Error::Execution { failure } => failure,
        other => panic!("expected execution failure, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
#[serial]
fn blocking_timeout_keeps_partial_output_and_stops_descendants() {
    let fixture = fixture::Fixture::new();
    let err = fixture
        .executor()
        .timeout(Duration::from_millis(500))
        .execute_command_os_unchecked_blocking(vec!["block".into()])
        .unwrap_err();
    let failure = execution_failure(err);
    assert!(matches!(
        failure.kind,
        ExecutionFailureKind::TimedOut { .. }
    ));
    assert_eq!(failure.stdout, b"out\0");
    assert_eq!(failure.stderr, b"err\xff");
    assert!(failure.cleanup.direct_child_reaped);
    assert!(failure.cleanup.direct_child_kill_requested);
    fixture::assert_descendant_stops(&fixture);
}

#[cfg(unix)]
#[test]
#[serial]
fn blocking_cancellation_from_another_thread_stops_the_command() {
    let fixture = fixture::Fixture::new();
    let token = CancellationToken::new();
    let executor = fixture.executor().cancellation_token(token.clone());
    let worker = std::thread::spawn(move || {
        executor.execute_command_os_unchecked_blocking(vec!["block".into()])
    });
    fixture::wait_for(&fixture.path("ready"));
    token.cancel();
    let failure = execution_failure(worker.join().unwrap().unwrap_err());
    assert_eq!(failure.kind, ExecutionFailureKind::Cancelled);
    assert_eq!(failure.stdout, b"out\0");
    assert!(failure.cleanup.direct_child_reaped);
    fixture::assert_descendant_stops(&fixture);
}
