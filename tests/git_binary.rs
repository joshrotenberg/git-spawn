//! Which git binary runs, and the version floor.

mod common;

use git_spawn::command::find_git;
use git_spawn::git_binary::MINIMUM_GIT_VERSION;
use git_spawn::*;

fn real_git() -> std::path::PathBuf {
    find_git().expect("git on PATH")
}

#[test]
fn find_git_returns_an_absolute_path() {
    assert!(real_git().is_absolute());
}

#[tokio::test]
async fn version_floor_and_gated_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let nowhere = tmp.path().join("missing");

    // Below the crate floor: refused before spawning (the cwd does not exist,
    // so a spawn would fail differently).
    let mut status = StatusCommand::new();
    status
        .current_dir(&nowhere)
        .assume_git_version(GitVersion::new(2, 20, 0));
    match status.execute().await {
        Err(Error::UnsupportedVersion { found, minimum }) => {
            assert_eq!(found, "2.20.0");
            assert_eq!(minimum, MINIMUM_GIT_VERSION.to_string());
        }
        other => panic!("expected UnsupportedVersion, got {other:?}"),
    }

    // `init --initial-branch` needs 2.28.
    let mut init = InitCommand::in_directory(&nowhere);
    init.initial_branch("main")
        .assume_git_version(GitVersion::new(2, 27, 0));
    match init.execute().await {
        Err(Error::UnsupportedVersion { minimum, .. }) => assert_eq!(minimum, "2.28.0"),
        other => panic!("expected UnsupportedVersion, got {other:?}"),
    }
    assert!(!nowhere.exists());

    // `rev-parse --path-format=absolute` needs 2.31.
    let (_r, repo) = common::init_repo().await;
    let mut rev = repo.rev_parse();
    rev.absolute_git_common_dir()
        .assume_git_version(GitVersion::new(2, 30, 0));
    assert!(matches!(
        rev.execute().await,
        Err(Error::UnsupportedVersion { .. })
    ));
    assert_eq!(
        rev.get_executor().assumed_git_version,
        Some(GitVersion::new(2, 30, 0))
    );

    // The same command runs once the version is new enough.
    rev.assume_git_version(GitVersion::new(2, 31, 0));
    assert!(rev.execute().await.is_ok());

    // `Repository::pin` needs 2.31 too.
    let old = repo
        .clone()
        .with_defaults(CommandDefaults::new().assume_git_version(GitVersion::new(2, 30, 0)));
    assert!(matches!(
        old.pin().await,
        Err(Error::UnsupportedVersion { .. })
    ));
}

#[tokio::test]
async fn real_version_is_probed() {
    let version = CommandExecutor::new().git_version().await.unwrap();
    assert!(version >= MINIMUM_GIT_VERSION, "{version}");
}

#[cfg(unix)]
mod unix {
    use super::*;
    use git_spawn::git_binary::GIT_SPAWN_GIT;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A wrapper around the real git that logs each `--version` call.
    fn counting_wrapper(dir: &Path) -> (PathBuf, PathBuf) {
        let log = dir.join("version-calls");
        let wrapper = dir.join("git-wrapper");
        script(
            &wrapper,
            &format!(
                "if [ \"$1\" = --version ]; then echo x >> '{}'; fi\nexec '{}' \"$@\"\n",
                log.display(),
                real_git().display()
            ),
        );
        (wrapper, log)
    }

    fn calls(log: &Path) -> usize {
        std::fs::read_to_string(log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn relative_path_entries_never_run_a_planted_git() {
        let (_tmp, repo) = common::init_repo().await;
        let marker = repo.path().join("planted-git-ran");
        script(
            &repo.path().join("git"),
            &format!("touch '{}'\necho planted\n", marker.display()),
        );
        let real_dir = real_git().parent().unwrap().to_path_buf();
        let path = std::env::join_paths([PathBuf::from("."), PathBuf::new(), real_dir]).unwrap();

        let repo = repo.with_defaults(CommandDefaults::new().env("PATH", path));
        let mut rev = repo.rev_parse();
        rev.is_inside_work_tree();
        assert_eq!(rev.execute().await.unwrap(), "true");
        assert!(!marker.exists(), "the planted git in the cwd was executed");
    }

    #[tokio::test]
    async fn version_is_probed_once_per_binary() {
        let (tmp, repo) = common::init_repo().await;
        let (wrapper, log) = counting_wrapper(tmp.path());
        let repo = repo.with_defaults(CommandDefaults::new().git_program(&wrapper));
        for _ in 0..3 {
            repo.status().execute().await.unwrap();
        }
        assert_eq!(calls(&log), 1);
        assert_eq!(
            repo.rev_parse()
                .get_executor()
                .resolved_git_program()
                .unwrap(),
            wrapper
        );
    }

    #[tokio::test]
    async fn assumed_version_skips_the_probe() {
        let (tmp, repo) = common::init_repo().await;
        let (wrapper, log) = counting_wrapper(tmp.path());
        let mut status = repo.status();
        status
            .git_program(&wrapper)
            .assume_git_version(GitVersion::new(2, 40, 0));
        status.execute().await.unwrap();
        assert_eq!(calls(&log), 0);
    }

    #[tokio::test]
    async fn git_spawn_git_override() {
        let (tmp, repo) = common::init_repo().await;
        let (wrapper, log) = counting_wrapper(tmp.path());
        let mut status = repo.status();
        status.env(GIT_SPAWN_GIT, &wrapper);
        status.execute().await.unwrap();
        assert_eq!(calls(&log), 1);

        let mut relative = repo.status();
        relative.env(GIT_SPAWN_GIT, "git");
        assert!(matches!(
            relative.execute().await,
            Err(Error::InvalidConfig { .. })
        ));
    }
}
