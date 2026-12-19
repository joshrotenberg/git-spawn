//! Typed push reports and merge/rebase outcomes against real git.

mod common;

use git_spawn::command::merge::MergeCommand;
use git_spawn::command::rebase::RebaseCommand;
use git_spawn::outcome::{IntegrationOutcome, PushRefStatus, PushRejection};
use git_spawn::*;

async fn commit_file(repo: &Repository, name: &str, contents: &str, message: &str) -> String {
    std::fs::write(repo.path().join(name), contents).unwrap();
    repo.add().path(name).execute().await.unwrap();
    repo.commit().message(message).execute().await.unwrap();
    repo.resolve("HEAD").await.unwrap().unwrap()
}

/// A repository with a bare remote at `remote.git` holding `main`.
async fn with_remote() -> (tempfile::TempDir, Repository, String) {
    let (tmp, repo) = common::init_repo().await;
    commit_file(&repo, "a.txt", "a\n", "c1").await;
    let bare = tmp.path().join("remote.git");
    let mut init = InitCommand::in_directory(&bare);
    init.bare().quiet();
    init.execute().await.unwrap();
    let url = bare.to_string_lossy().into_owned();
    let mut push = repo.push();
    push.remote(url.clone()).refspec("main");
    push.execute().await.unwrap();
    (tmp, repo, url)
}

#[tokio::test]
async fn push_report_mixes_rejected_and_updated_refs() {
    let (_tmp, repo, url) = with_remote().await;
    let pushed = repo.resolve("HEAD").await.unwrap().unwrap();

    // Rewrite main so it no longer fast-forwards, and add a new branch.
    let mut amend = repo.commit();
    amend.message("c1 rewritten").arg("--amend");
    amend.execute().await.unwrap();
    repo.branch().create("feature").execute().await.unwrap();

    let mut push = repo.push();
    push.remote(url.clone()).refspec("main").refspec("feature");
    let report = push.execute_report().await.unwrap();
    assert_eq!(report.refs.len(), 2);
    assert_eq!(
        report.get("refs/heads/main").unwrap().status,
        PushRefStatus::Rejected(PushRejection::NonFastForward)
    );
    assert_eq!(
        report.get("refs/heads/feature").unwrap().status,
        PushRefStatus::New
    );
    assert!(!report.is_success());

    // A lease on a value the remote no longer has is stale.
    let mut push = repo.push();
    push.remote(url.clone())
        .refspec("main")
        .force_with_lease_for(
            "main",
            Some("0000000000000000000000000000000000000001".to_string()),
        );
    let report = push.execute_report().await.unwrap();
    assert_eq!(
        report.get("refs/heads/main").unwrap().status,
        PushRefStatus::Rejected(PushRejection::Stale)
    );

    // The right lease forces the update.
    let mut push = repo.push();
    push.remote(url.clone())
        .refspec("main")
        .force_with_lease_for("main", Some(pushed.clone()));
    let report = push.execute_report().await.unwrap();
    assert_eq!(
        report.get("refs/heads/main").unwrap().status,
        PushRefStatus::Forced
    );
    assert!(report.is_success());

    // Nothing new: up to date.
    let mut push = repo.push();
    push.remote(url).refspec("main").quiet();
    let report = push.execute_report().await.unwrap();
    assert_eq!(
        report.get("refs/heads/main").unwrap().status,
        PushRefStatus::UpToDate
    );
}

#[tokio::test]
async fn push_transport_failure_is_still_an_error() {
    let (tmp, repo, _url) = with_remote().await;
    let mut push = repo.push();
    push.remote(tmp.path().join("missing.git").to_string_lossy())
        .refspec("main");
    let err = push.execute_report().await.unwrap_err();
    assert_eq!(err.kind(), GitFailureKind::RemoteUnreachable);
}

/// `main` and `other` both change `a.txt` from a common base.
async fn diverged() -> (tempfile::TempDir, Repository) {
    let (tmp, repo) = common::init_repo().await;
    commit_file(&repo, "a.txt", "base\n", "base").await;
    repo.branch().create("other").execute().await.unwrap();
    commit_file(&repo, "a.txt", "main\n", "main side").await;
    repo.checkout().target("other").execute().await.unwrap();
    commit_file(&repo, "a.txt", "other\n", "other side").await;
    (tmp, repo)
}

#[tokio::test]
async fn merge_outcomes() {
    let (_tmp, repo) = diverged().await;

    let mut merge = repo.merge();
    merge.commit_ref("main");
    let outcome = merge.execute_outcome().await.unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Conflict {
            paths: vec!["a.txt".into()],
            rerere_resolved: vec![]
        }
    );

    // A second merge while conflicted is git refusing, not a new conflict.
    let mut again = repo.merge();
    again.commit_ref("main");
    assert!(again.execute_outcome().await.is_err());

    let mut abort = MergeCommand::new();
    abort.abort();
    repo.scope_command(&mut abort);
    assert_eq!(
        abort.execute_outcome().await.unwrap(),
        IntegrationOutcome::Completed
    );

    // Unknown ref: refusal stays an error.
    let mut unknown = repo.merge();
    unknown.commit_ref("no-such-branch");
    assert!(unknown.execute_outcome().await.is_err());

    // Up to date and fast-forward.
    let mut same = repo.merge();
    same.commit_ref("other");
    assert_eq!(
        same.execute_outcome().await.unwrap(),
        IntegrationOutcome::UpToDate
    );
    repo.branch().create("ahead").execute().await.unwrap();
    repo.checkout().target("ahead").execute().await.unwrap();
    commit_file(&repo, "b.txt", "b\n", "ahead").await;
    repo.checkout().target("other").execute().await.unwrap();
    let mut ff = repo.merge();
    ff.commit_ref("ahead");
    assert_eq!(
        ff.execute_outcome().await.unwrap(),
        IntegrationOutcome::FastForward
    );
}

#[tokio::test]
async fn rebase_outcomes() {
    let (_tmp, repo) = diverged().await;

    let mut rebase = repo.rebase();
    rebase.upstream("main");
    let outcome = rebase.execute_outcome().await.unwrap();
    match outcome {
        IntegrationOutcome::Conflict { paths, .. } => assert_eq!(paths, ["a.txt"]),
        other => panic!("expected Conflict, got {other:?}"),
    }

    // Resolve and continue.
    std::fs::write(repo.path().join("a.txt"), "resolved\n").unwrap();
    repo.add().path("a.txt").execute().await.unwrap();
    let mut cont = RebaseCommand::new();
    cont.cont().env("GIT_EDITOR", "true");
    repo.scope_command(&mut cont);
    assert_eq!(
        cont.execute_outcome().await.unwrap(),
        IntegrationOutcome::Completed
    );
    assert!(repo.is_ancestor("main", "HEAD").await.unwrap());

    let mut again = repo.rebase();
    again.upstream("main");
    assert_eq!(
        again.execute_outcome().await.unwrap(),
        IntegrationOutcome::UpToDate
    );

    let mut unknown = repo.rebase();
    unknown.upstream("no-such-branch");
    assert!(unknown.execute_outcome().await.is_err());
}
