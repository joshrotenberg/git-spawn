//! `Error::kind()` classifies real git failures, and execution failures keep
//! their own kinds.

mod common;

use git_spawn::command::merge::MergeCommand;
use git_spawn::*;

async fn commit_file(repo: &Repository, name: &str, contents: &str, message: &str) {
    std::fs::write(repo.path().join(name), contents).unwrap();
    repo.add().path(name).execute().await.unwrap();
    repo.commit().message(message).execute().await.unwrap();
}

async fn kind_of<T: std::fmt::Debug>(result: Result<T>) -> GitFailureKind {
    result.expect_err("command should fail").kind()
}

#[tokio::test]
async fn not_a_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plain");
    std::fs::create_dir_all(&dir).unwrap();
    let mut status = StatusCommand::new();
    status
        .current_dir(&dir)
        .env("GIT_CEILING_DIRECTORIES", tmp.path())
        .c_locale();
    let err = status.execute().await.unwrap_err();
    assert_eq!(err.kind(), GitFailureKind::NotARepository);
    assert!(err.hint().is_some());
    // Raw fields are still there.
    assert!(matches!(err, Error::CommandFailed { exit_code: 128, .. }));
}

#[tokio::test]
async fn no_such_remote() {
    let (_tmp, repo) = common::init_repo().await;
    let mut cmd = repo.remote(RemoteCommand::remove("nope"));
    cmd.c_locale();
    assert_eq!(
        kind_of(cmd.execute().await).await,
        GitFailureKind::NoSuchRemote
    );
}

#[tokio::test]
async fn remote_unreachable_and_missing_ref() {
    let (tmp, repo) = common::init_repo().await;
    commit_file(&repo, "a.txt", "a\n", "c1").await;

    let missing = tmp.path().join("missing.git");
    let mut fetch = repo.fetch();
    fetch.remote(missing.to_string_lossy()).c_locale();
    assert_eq!(
        kind_of(fetch.execute().await).await,
        GitFailureKind::RemoteUnreachable
    );

    // A real remote that lacks the requested ref.
    let mut fetch = repo.fetch();
    fetch
        .remote(repo.path().to_string_lossy())
        .refspec("refs/heads/nope")
        .c_locale();
    assert_eq!(
        kind_of(fetch.execute().await).await,
        GitFailureKind::RemoteRefNotFound
    );
}

#[cfg(unix)]
#[tokio::test]
async fn not_authenticated_over_ssh() {
    let (tmp, repo) = common::init_repo().await;
    // Stand in for ssh: print OpenSSH's message for a refused key and exit
    // with its status.
    let script = tmp.path().join("fake-ssh");
    std::fs::write(
        &script,
        "#!/bin/sh\necho 'git@example.com: Permission denied (publickey).' >&2\nexit 255\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut ls = repo.ls_remote();
    ls.repository("ssh://git@example.com/r.git")
        .env("GIT_SSH_COMMAND", script.as_os_str())
        .c_locale();
    let err = ls.execute().await.unwrap_err();
    assert_eq!(err.kind(), GitFailureKind::NotAuthenticated);
}

#[tokio::test]
async fn not_found_conflict_local_changes_and_lock() {
    let (_tmp, repo) = common::init_repo().await;
    commit_file(&repo, "a.txt", "base\n", "base").await;

    let mut log = repo.log();
    log.revision("no-such-branch").c_locale();
    assert_eq!(kind_of(log.execute().await).await, GitFailureKind::NotFound);

    repo.branch().create("other").execute().await.unwrap();
    commit_file(&repo, "a.txt", "main\n", "main side").await;
    repo.checkout().target("other").execute().await.unwrap();
    commit_file(&repo, "a.txt", "other\n", "other side").await;

    // Uncommitted edit blocks the checkout.
    std::fs::write(repo.path().join("a.txt"), "dirty\n").unwrap();
    let mut checkout = repo.checkout();
    checkout.target("main").c_locale();
    assert_eq!(
        kind_of(checkout.execute().await).await,
        GitFailureKind::LocalChanges
    );
    repo.checkout()
        .target("other")
        .force()
        .execute()
        .await
        .unwrap();

    let mut merge = repo.merge();
    merge.commit_ref("main").c_locale();
    assert_eq!(
        kind_of(merge.execute().await).await,
        GitFailureKind::Conflict
    );
    let mut abort = MergeCommand::new();
    abort.abort();
    repo.scope_command(&mut abort);
    abort.execute().await.unwrap();

    std::fs::write(repo.git_dir().join("index.lock"), "").unwrap();
    std::fs::write(repo.path().join("b.txt"), "b\n").unwrap();
    let mut add = repo.add();
    add.path("b.txt").c_locale();
    assert_eq!(kind_of(add.execute().await).await, GitFailureKind::Locked);
}

#[tokio::test]
async fn push_rejected() {
    let (tmp, repo) = common::init_repo().await;
    commit_file(&repo, "a.txt", "a\n", "c1").await;
    let bare = tmp.path().join("remote.git");
    let mut init = InitCommand::in_directory(&bare);
    init.bare().quiet();
    init.execute().await.unwrap();
    let url = bare.to_string_lossy().to_string();
    let mut push = repo.push();
    push.remote(url.clone()).refspec("main");
    push.execute().await.unwrap();

    // Rewrite local history so the next push is not a fast-forward.
    commit_file(&repo, "a.txt", "c2\n", "c2").await;
    let mut push = repo.push();
    push.remote(url.clone()).refspec("main");
    push.execute().await.unwrap();
    let mut reset = repo.reset();
    reset.mode(command::reset::ResetMode::Hard).commit("HEAD~1");
    reset.execute().await.unwrap();
    commit_file(&repo, "a.txt", "rewritten\n", "rewritten").await;

    let mut push = repo.push();
    push.remote(url).refspec("main").c_locale();
    let result = push.execute().await;
    assert_eq!(kind_of(result).await, GitFailureKind::PushRejected);
}

#[tokio::test]
async fn execution_failures_keep_their_own_kinds() {
    let (_tmp, repo) = common::init_repo().await;

    let token = CancellationToken::new();
    token.cancel();
    let mut status = repo.status();
    status.cancellation_token(token);
    assert_eq!(
        kind_of(status.execute().await).await,
        GitFailureKind::Cancelled
    );

    // Partial stderr from a capped stream must not be classified.
    let mut log = repo.log();
    log.revision("no-such-branch")
        .c_locale()
        .output_limits(OutputLimits {
            stdout: None,
            stderr: Some(4),
        });
    assert_eq!(
        kind_of(log.execute().await).await,
        GitFailureKind::CaptureLimit
    );

    let mut branch = repo.branch();
    branch.delete("-f");
    assert_eq!(
        kind_of(branch.execute().await).await,
        GitFailureKind::InvalidArguments
    );
}
