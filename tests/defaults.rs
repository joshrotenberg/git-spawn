//! Repository and executor command defaults exercised against real Git.
use git_spawn::command::config::ConfigCommand;
use git_spawn::{CommandDefaults, CommandExecutor, GitCommand, Repository, WorktreeCommand};
use std::path::Path;
mod common;

async fn committed_repo() -> (tempfile::TempDir, Repository) {
    let (tmp, repo) = common::init_repo().await;
    std::fs::write(repo.path().join("file"), "content\n").unwrap();
    repo.add().path("file").execute().await.unwrap();
    repo.commit().message("initial").execute().await.unwrap();
    (tmp, repo)
}

/// Install a `post-checkout` hook that writes `marker` when it runs.
fn install_post_checkout_hook(repo: &Repository, marker: &Path) {
    let hooks = repo.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    let marker = marker.to_string_lossy().replace('\\', "/");
    std::fs::write(&hook, format!("#!/bin/sh\necho ran > '{marker}'\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test]
async fn worktree_add_runs_post_checkout_hook_without_defaults() {
    let (tmp, repo) = committed_repo().await;
    let marker = tmp.path().join("hook-ran");
    install_post_checkout_hook(&repo, &marker);

    repo.worktree(WorktreeCommand::add(tmp.path().join("wt")))
        .execute()
        .await
        .unwrap();

    assert!(
        marker.exists(),
        "control: the hook must run without defaults"
    );
}

#[tokio::test]
async fn no_hooks_defaults_suppress_post_checkout_hook_on_worktree_add() {
    let (tmp, repo) = committed_repo().await;
    let marker = tmp.path().join("hook-ran");
    install_post_checkout_hook(&repo, &marker);

    let repo = repo.with_defaults(CommandDefaults::no_hooks());
    repo.worktree(WorktreeCommand::add(tmp.path().join("wt")))
        .execute()
        .await
        .unwrap();

    assert!(tmp.path().join("wt").join("file").exists());
    assert!(!marker.exists(), "no_hooks defaults must suppress the hook");
}

#[tokio::test]
async fn per_command_config_overrides_repository_default() {
    let (_tmp, repo) = committed_repo().await;
    let repo = repo.with_defaults(CommandDefaults::new().config("spawn.test", "default"));

    let value = repo
        .config(ConfigCommand::get("spawn.test"))
        .execute()
        .await
        .unwrap();
    assert_eq!(value.stdout_trimmed(), "default");

    let value = repo
        .config(ConfigCommand::get("spawn.test"))
        .global_args(["-c", "spawn.test=override"])
        .execute()
        .await
        .unwrap();
    assert_eq!(value.stdout_trimmed(), "override");
}

#[cfg(feature = "workflow")]
#[tokio::test]
async fn high_level_helpers_inherit_repository_environment_defaults() {
    let (_tmp, repo) = common::init_repo().await;
    let repo = repo.with_defaults(
        CommandDefaults::new()
            .env("GIT_AUTHOR_NAME", "Defaulted Author")
            .env("GIT_AUTHOR_EMAIL", "defaulted@example.com"),
    );
    std::fs::write(repo.path().join("file"), "content\n").unwrap();
    repo.workflow().commit_all("initial").await.unwrap();

    let author = repo
        .log()
        .max_count(1)
        .format("%an <%ae>")
        .execute()
        .await
        .unwrap();
    assert_eq!(
        author.stdout_trimmed(),
        "Defaulted Author <defaulted@example.com>"
    );
}

#[tokio::test]
async fn standalone_executor_applies_defaults_before_its_own_values() {
    let output = CommandExecutor::new()
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .defaults(&CommandDefaults::new().config("spawn.test", "default"))
        .execute_command(vec!["config".into(), "--get".into(), "spawn.test".into()])
        .await
        .unwrap();
    assert_eq!(output.stdout_trimmed(), "default");
}
