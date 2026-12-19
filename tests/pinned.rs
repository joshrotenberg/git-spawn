//! Pinned repository handles against real Git.
use git_spawn::{GitCommand, PinnedLocation, Repository, WorktreeCommand};
use std::path::{Path, PathBuf};
mod common;

fn canonical(path: impl AsRef<Path>) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

async fn repo_with_file(name: &str) -> (tempfile::TempDir, Repository) {
    let (tmp, repo) = common::init_repo().await;
    std::fs::write(repo.path().join(name), "content\n").unwrap();
    repo.add().path(name).execute().await.unwrap();
    repo.commit().message("initial").execute().await.unwrap();
    (tmp, repo)
}

async fn absolute_git_dir(repo: &Repository) -> PathBuf {
    canonical(repo.rev_parse().absolute_git_dir().execute().await.unwrap())
}

/// Create a linked worktree of `main` on a new branch `wt-branch`.
async fn linked_worktree(main: &Repository, at: &Path) -> Repository {
    let mut add = WorktreeCommand::add(at);
    add.new_branch("wt-branch");
    main.worktree(add).execute().await.unwrap();
    let worktree = Repository::open(at).unwrap();
    common::configure_identity(&worktree).await;
    worktree
}

#[tokio::test]
async fn pinned_linked_worktree_ignores_rewritten_dot_git_file() {
    let (tmp, main) = repo_with_file("main-file").await;
    let (_decoy_tmp, decoy) = repo_with_file("decoy-file").await;
    let wt_path = tmp.path().join("wt");
    let worktree = linked_worktree(&main, &wt_path).await;

    let pinned = worktree.pin().await.unwrap();
    let original_git_dir = absolute_git_dir(&worktree).await;
    let location = pinned.pinned().unwrap().clone();
    assert_eq!(canonical(&location.git_dir), original_git_dir);
    assert_eq!(
        canonical(&location.common_dir),
        canonical(main.path().join(".git"))
    );
    assert_eq!(
        canonical(location.work_tree.as_ref().unwrap()),
        canonical(&wt_path)
    );

    // Point the worktree's `.git` file at another repository.
    let decoy_git_dir = decoy.path().join(".git");
    std::fs::write(
        wt_path.join(".git"),
        format!("gitdir: {}\n", decoy_git_dir.display()),
    )
    .unwrap();

    // Control: an unpinned handle now follows the rewritten file.
    let unpinned = Repository::open(&wt_path).unwrap();
    assert_eq!(absolute_git_dir(&unpinned).await, canonical(&decoy_git_dir));

    // The pinned handle still acts on the original worktree.
    assert_eq!(absolute_git_dir(&pinned).await, original_git_dir);
    std::fs::write(wt_path.join("new-file"), "new\n").unwrap();
    pinned.add().path("new-file").execute().await.unwrap();
    pinned
        .commit()
        .message("from pinned worktree")
        .execute()
        .await
        .unwrap();

    let subject = main
        .log()
        .max_count(1)
        .format("%s")
        .arg("wt-branch")
        .execute()
        .await
        .unwrap();
    assert_eq!(subject.stdout_trimmed(), "from pinned worktree");

    let decoy_log = decoy.log().format("%s").execute().await.unwrap();
    assert_eq!(decoy_log.stdout_trimmed(), "initial");

    // A handle rebuilt from the recorded location behaves the same.
    let rebuilt = Repository::from_pinned(location);
    assert_eq!(absolute_git_dir(&rebuilt).await, original_git_dir);
}

#[tokio::test]
async fn pinned_main_working_tree() {
    let (_tmp, main) = repo_with_file("main-file").await;
    let pinned = Repository::open_pinned(main.path()).await.unwrap();

    let dot_git = canonical(main.path().join(".git"));
    assert_eq!(canonical(pinned.resolved_git_dir().unwrap()), dot_git);
    assert_eq!(canonical(pinned.resolved_common_dir().unwrap()), dot_git);
    assert_eq!(canonical(pinned.path()), canonical(main.path()));
    assert_eq!(canonical(pinned.git_dir()), dot_git);

    let files = pinned.ls_files().execute().await.unwrap();
    assert_eq!(files.stdout_trimmed(), "main-file");
}

#[tokio::test]
async fn pinned_bare_repository_has_no_work_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bare.git");
    git_spawn::InitCommand::in_directory(&path)
        .bare()
        .execute()
        .await
        .unwrap();

    let pinned = Repository::open_pinned(&path).await.unwrap();
    let location = pinned.pinned().unwrap();
    assert_eq!(location.work_tree, None);
    assert_eq!(canonical(&location.git_dir), canonical(&path));
    assert_eq!(canonical(&location.common_dir), canonical(&path));
    assert_eq!(canonical(pinned.path()), canonical(&path));

    let status = pinned
        .rev_parse()
        .is_bare_repository()
        .execute()
        .await
        .unwrap();
    assert_eq!(status, "true");
    assert!(
        !pinned
            .status()
            .get_executor()
            .global_args
            .iter()
            .any(|arg| arg == "--work-tree")
    );
}

#[test]
fn pinned_commands_pass_git_dir_and_work_tree_before_other_global_args() {
    let repo = Repository::from_pinned(PinnedLocation::new(
        "/repo/.git/worktrees/wt",
        "/repo/.git",
        Some(PathBuf::from("/wt")),
    ))
    .with_defaults(git_spawn::CommandDefaults::new().config("core.fsmonitor", "false"));

    let status = repo.status();
    assert_eq!(
        status.get_executor().global_args,
        [
            "--git-dir",
            "/repo/.git/worktrees/wt",
            "--work-tree",
            "/wt",
            "-c",
            "core.fsmonitor=false",
        ]
    );
    assert_eq!(status.get_executor().cwd, Some(PathBuf::from("/wt")));
    assert_eq!(repo.git_dir(), PathBuf::from("/repo/.git/worktrees/wt"));
}
