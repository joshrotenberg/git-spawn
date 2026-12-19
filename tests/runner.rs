//! Commands and helpers driven entirely through the recording fake runner.
#![cfg(feature = "testing")]

use git_spawn::testing::{RecordingRunner, Scripted};
use git_spawn::*;
use std::ffi::OsStr;
use std::time::Duration;

/// A repository handle on a path that does not exist, with `PATH` emptied:
/// nothing here can reach a real git.
fn fake_repo(runner: &RecordingRunner) -> Repository {
    Repository::new_unchecked("/definitely/not/a/repo").with_defaults(
        CommandDefaults::new()
            .env("PATH", "")
            .config("core.hooksPath", "/dev/null")
            .runner(runner.clone()),
    )
}

#[tokio::test]
async fn command_output_is_decoded_from_the_fake() {
    let runner = RecordingRunner::new();
    runner.on_subcommand("rev-parse", Scripted::stdout("abc123\n"));
    let repo = fake_repo(&runner);

    assert_eq!(
        repo.resolve("main").await.unwrap().as_deref(),
        Some("abc123")
    );

    let calls = runner.invocations();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.program, std::path::PathBuf::from("git"));
    assert_eq!(
        call.args_lossy(),
        [
            "-c",
            "core.hooksPath=/dev/null",
            "rev-parse",
            "--verify",
            "--quiet",
            "main"
        ]
    );
    assert_eq!(call.subcommand(), Some(OsStr::new("rev-parse")));
    assert_eq!(call.cwd.as_deref(), Some(repo.path()));
    assert_eq!(call.env_update("PATH"), Some(Some(OsStr::new(""))));
}

#[tokio::test]
async fn scripted_exit_codes_and_stderr() {
    let runner = RecordingRunner::new();
    runner
        .on_subcommand("rev-parse", Scripted::exit(1))
        .on_subcommand(
            "fetch",
            Scripted::failure(128, "fatal: Authentication failed for 'https://x/'\n"),
        );
    let repo = fake_repo(&runner);

    // Exit 1 is absence for resolve.
    assert_eq!(repo.resolve("nope").await.unwrap(), None);

    let err = repo.fetch().execute().await.unwrap_err();
    assert!(matches!(err, Error::CommandFailed { exit_code: 128, .. }));
    assert_eq!(err.kind(), GitFailureKind::NotAuthenticated);
}

#[tokio::test]
async fn scripted_execution_failures() {
    let runner = RecordingRunner::new();
    runner
        .push(Scripted::timed_out(Duration::from_secs(30)).with_stderr("partial"))
        .push(Scripted::cancelled())
        .push(Scripted::signaled(9))
        .push(Scripted::error(|| Error::custom("spawn refused")));
    let repo = fake_repo(&runner);

    assert_eq!(
        repo.status().execute().await.unwrap_err().kind(),
        GitFailureKind::TimedOut
    );
    assert_eq!(
        repo.status().execute().await.unwrap_err().kind(),
        GitFailureKind::Cancelled
    );
    assert_eq!(
        repo.status().execute().await.unwrap_err().kind(),
        GitFailureKind::Terminated
    );
    assert!(matches!(
        repo.status().execute().await,
        Err(Error::Custom { .. })
    ));
    // Nothing left: an unscripted command fails loudly.
    assert!(matches!(
        repo.status().execute().await,
        Err(Error::Custom { .. })
    ));
    assert_eq!(runner.invocations().len(), 5);
}

#[tokio::test]
async fn command_settings_reach_the_invocation() {
    let runner = RecordingRunner::new();
    runner.otherwise(Scripted::success());
    let mut cmd = StatusCommand::new();
    cmd.runner(runner.clone())
        .current_dir("/w")
        .env("A", "1")
        .env_remove("B")
        .with_timeout(Duration::from_secs(7))
        .stdin_bytes(b"input".to_vec());
    cmd.execute().await.unwrap();

    let call = &runner.invocations()[0];
    assert_eq!(call.env_update("A"), Some(Some(OsStr::new("1"))));
    assert_eq!(call.env_update("B"), Some(None));
    assert_eq!(call.env_update("C"), None);
    assert_eq!(call.timeout, Some(Duration::from_secs(7)));
    assert!(matches!(&call.stdin, StdinMode::Bytes(b) if b == b"input"));
}

#[tokio::test]
async fn version_requirements_use_the_assumed_version() {
    let runner = RecordingRunner::new();
    runner.otherwise(Scripted::success());
    let mut init = InitCommand::in_directory("/nowhere");
    init.initial_branch("main")
        .runner(runner.clone())
        .assume_git_version(GitVersion::new(2, 27, 0));
    assert!(matches!(
        init.execute().await,
        Err(Error::UnsupportedVersion { .. })
    ));
    assert!(runner.invocations().is_empty());

    // Without an assumed version the fake is trusted and nothing is probed.
    let mut init = InitCommand::in_directory("/nowhere");
    init.initial_branch("main").runner(runner.clone());
    init.execute().await.unwrap();
    assert_eq!(runner.invocations().len(), 1);
}

#[tokio::test]
async fn redirected_output_is_copied_to_sinks() {
    let runner = RecordingRunner::new();
    runner.otherwise(Scripted::stdout("patch bytes").with_stderr("warn"));
    let mut cmd = ShowCommand::new();
    cmd.object("HEAD").runner(runner.clone());
    let mut sink: Vec<u8> = Vec::new();
    let result = cmd
        .execute_redirected(
            git_spawn::redirect::OutputSink::Writer(&mut sink),
            git_spawn::redirect::OutputSink::Capture,
        )
        .await
        .unwrap();
    assert_eq!(sink, b"patch bytes");
    assert!(result.output.stdout.is_empty());
    assert_eq!(result.output.stderr, b"warn");
    assert_eq!(result.stdout_written, Some(11));
}

#[cfg(feature = "workflow")]
#[tokio::test]
async fn workflow_helper_runs_on_the_fake() {
    let runner = RecordingRunner::new();
    runner
        .on_subcommand(
            "status",
            Scripted::stdout(
                "# branch.oid abc\n# branch.head feature\n# branch.upstream origin/feature\n# branch.ab +2 -1\n? new.txt\n",
            ),
        )
        .on_subcommand("symbolic-ref", Scripted::stdout("origin/main\n"));
    let repo = fake_repo(&runner);

    let info = repo.info().await.unwrap();
    assert_eq!(info.branch.as_deref(), Some("feature"));
    assert_eq!(info.upstream.as_deref(), Some("origin/feature"));
    assert_eq!(info.default_branch.as_deref(), Some("main"));
    assert_eq!((info.ahead, info.behind), (2, 1));
    assert!(info.dirty);

    let argv = runner.argv();
    assert_eq!(argv.len(), 2);
    assert!(argv[0].contains(&"--porcelain=v2".to_string()));
    assert_eq!(
        argv[1][2..],
        ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]
    );
}

#[cfg(feature = "blocking")]
#[test]
fn blocking_execution_uses_the_fake() {
    let runner = RecordingRunner::new();
    runner.otherwise(Scripted::stdout("true\n"));
    let repo = fake_repo(&runner);
    let mut rev = repo.rev_parse();
    rev.is_inside_work_tree();
    assert_eq!(rev.execute_blocking().unwrap(), "true");
    assert_eq!(runner.invocations().len(), 1);
}
