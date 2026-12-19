//! Environment base controls (`scrub_git_env`, `env_clear`) against real Git.
//!
//! These tests change the test process's own environment, so every test in
//! this binary is `#[serial]` and restores the variables it set.
use git_spawn::command::config::ConfigCommand;
use git_spawn::{CommandDefaults, CommandExecutor, GitCommand, Repository};
use serial_test::serial;
use std::ffi::OsString;
use std::path::Path;
mod common;

/// Sets parent-process variables and restores them on drop.
struct ParentEnv {
    saved: Vec<(String, Option<OsString>)>,
}

impl ParentEnv {
    fn set(vars: &[(&str, &OsString)]) -> Self {
        let saved = vars
            .iter()
            .map(|(key, value)| {
                let previous = std::env::var_os(key);
                // SAFETY: every test in this binary is serialized, and no
                // other thread reads the environment while it changes.
                unsafe { std::env::set_var(key, value) };
                (key.to_string(), previous)
            })
            .collect();
        Self { saved }
    }
}

impl Drop for ParentEnv {
    fn drop(&mut self) {
        for (key, previous) in self.saved.drain(..).rev() {
            // SAFETY: see `ParentEnv::set`.
            unsafe {
                match previous {
                    Some(value) => std::env::set_var(&key, value),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }
}

async fn repo_with_file(name: &str) -> (tempfile::TempDir, Repository) {
    let (tmp, repo) = common::init_repo().await;
    std::fs::write(repo.path().join(name), "content\n").unwrap();
    repo.add().path(name).execute().await.unwrap();
    repo.commit().message("initial").execute().await.unwrap();
    (tmp, repo)
}

fn canonical(path: impl AsRef<Path>) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap()
}

/// Point the parent's `GIT_DIR`, `GIT_INDEX_FILE` and a
/// `GIT_CONFIG_COUNT` pair somewhere wrong.
fn hostile_parent(decoy: &Repository, scratch: &Path) -> ParentEnv {
    let decoy_git_dir = decoy.path().join(".git").into_os_string();
    let index = scratch.join("bogus-index").into_os_string();
    ParentEnv::set(&[
        ("GIT_DIR", &decoy_git_dir),
        ("GIT_INDEX_FILE", &index),
        ("GIT_CONFIG_COUNT", &"1".into()),
        ("GIT_CONFIG_KEY_0", &"spawn.injected".into()),
        ("GIT_CONFIG_VALUE_0", &"yes".into()),
    ])
}

#[tokio::test]
#[serial]
async fn inherited_git_variables_redirect_unscrubbed_commands() {
    let (tmp, target) = repo_with_file("target-file").await;
    let (_decoy_tmp, decoy) = repo_with_file("decoy-file").await;
    let _env = hostile_parent(&decoy, tmp.path());

    let git_dir = target
        .rev_parse()
        .absolute_git_dir()
        .execute()
        .await
        .unwrap();
    assert_eq!(
        canonical(git_dir),
        canonical(decoy.path().join(".git")),
        "control: the inherited GIT_DIR must take effect without scrubbing"
    );
    let injected = target
        .config(ConfigCommand::get("spawn.injected"))
        .execute()
        .await
        .unwrap();
    assert_eq!(injected.stdout_trimmed(), "yes");
}

#[tokio::test]
#[serial]
async fn scrubbed_command_ignores_inherited_git_dir_index_and_config() {
    let (tmp, target) = repo_with_file("target-file").await;
    let (_decoy_tmp, decoy) = repo_with_file("decoy-file").await;
    let _env = hostile_parent(&decoy, tmp.path());

    let git_dir = target
        .rev_parse()
        .absolute_git_dir()
        .scrub_git_env()
        .execute()
        .await
        .unwrap();
    assert_eq!(canonical(git_dir), canonical(target.path().join(".git")));

    let files = target.ls_files().scrub_git_env().execute().await.unwrap();
    assert_eq!(files.stdout_trimmed(), "target-file");

    let injected = target
        .config(ConfigCommand::get("spawn.injected"))
        .scrub_git_env()
        .execute_raw_unchecked()
        .await
        .unwrap();
    assert_eq!(injected.exit_code, 1, "injected config must not be visible");
}

#[tokio::test]
#[serial]
async fn repository_scrub_default_applies_to_every_command() {
    let (tmp, target) = repo_with_file("target-file").await;
    let (_decoy_tmp, decoy) = repo_with_file("decoy-file").await;
    let target = target.with_defaults(CommandDefaults::new().scrub_git_env());
    let _env = hostile_parent(&decoy, tmp.path());

    let files = target.ls_files().execute().await.unwrap();
    assert_eq!(files.stdout_trimmed(), "target-file");
    let status = target.status().arg("--porcelain").execute().await.unwrap();
    assert!(status.stdout_trimmed().is_empty());
}

#[tokio::test]
#[serial]
async fn explicit_update_after_scrub_wins() {
    let (tmp, target) = repo_with_file("target-file").await;
    let (_decoy_tmp, decoy) = repo_with_file("decoy-file").await;
    let _env = hostile_parent(&decoy, tmp.path());

    let git_dir = target
        .rev_parse()
        .absolute_git_dir()
        .scrub_git_env()
        .env("GIT_DIR", target.path().join(".git"))
        .execute()
        .await
        .unwrap();
    assert_eq!(canonical(git_dir), canonical(target.path().join(".git")));
}

/// Variables a POSIX shell, Git or the OS adds to the environment of a `!`
/// alias. macOS adds `__CF_USER_TEXT_ENCODING` to every process.
#[cfg(unix)]
fn added_by_shell_or_git(key: &str) -> bool {
    key.starts_with("GIT_")
        || key.starts_with("__CF_")
        || matches!(key, "PWD" | "OLDPWD" | "SHLVL" | "_")
}

#[tokio::test]
#[serial]
async fn env_clear_then_explicit_env_produces_only_those_variables() {
    let _env = ParentEnv::set(&[("SPAWN_PARENT_ONLY", &"leaked".into())]);
    let path = std::env::var_os("PATH").unwrap();

    let output = CommandExecutor::new()
        .env_clear()
        .with_env("PATH", path)
        .with_env("SPAWN_ONLY", "1")
        .execute_command(vec![
            "-c".into(),
            "alias.dumpenv=!env".into(),
            "dumpenv".into(),
        ])
        .await
        .unwrap();
    let stdout = output.stdout_str();
    let keys: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();

    assert!(keys.contains(&"SPAWN_ONLY"));
    assert!(!keys.contains(&"SPAWN_PARENT_ONLY"));

    // Git for Windows' shell adds its own variables; the exact set is
    // checked where the shell is a plain POSIX sh.
    #[cfg(unix)]
    {
        let mut ours: Vec<&str> = keys
            .into_iter()
            .filter(|key| !added_by_shell_or_git(key))
            .collect();
        ours.sort_unstable();
        assert_eq!(ours, ["PATH", "SPAWN_ONLY"]);
    }
}

#[tokio::test]
#[serial]
async fn env_passthrough_builds_an_allow_list() {
    let _env = ParentEnv::set(&[
        ("SPAWN_ALLOWED", &"kept".into()),
        ("SPAWN_DENIED", &"dropped".into()),
    ]);
    let mut command = ConfigCommand::get("spawn.unused");
    command
        .env_clear()
        .env_passthrough("PATH")
        .env_passthrough("SPAWN_ALLOWED")
        .env_passthrough("SPAWN_NOT_SET_ANYWHERE");
    let env = &command.get_executor().env;
    let keys: Vec<_> = env.iter().map(|(key, _)| key.to_string_lossy()).collect();
    assert_eq!(keys, ["PATH", "SPAWN_ALLOWED"]);
    assert_eq!(env[1].1.as_deref(), Some(std::ffi::OsStr::new("kept")));
}
