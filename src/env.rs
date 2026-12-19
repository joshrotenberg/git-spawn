//! Control over the environment a spawned `git` inherits.
//!
//! By default the child inherits the whole parent environment, then applies
//! the command's ordered [`env`](crate::GitCommand::env) and
//! [`env_remove`](crate::GitCommand::env_remove) updates. An
//! [`EnvironmentBase`] changes the starting point:
//!
//! - [`EnvironmentBase::Inherit`]: the full parent environment (default).
//! - [`EnvironmentBase::ScrubGit`]: the parent environment without the
//!   variables listed in [`SCRUBBED_GIT_VARIABLES`] and without any
//!   `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` pair. `PATH`, `HOME`,
//!   locale and every other variable are kept.
//! - [`EnvironmentBase::Clear`]: an empty environment. Combine with
//!   [`env_passthrough`](crate::GitCommand::env_passthrough) for an
//!   allow-list.
//!
//! Explicit updates always apply after the base, so a command can scrub the
//! inherited `GIT_DIR` and then set its own.
//!
//! ```no_run
//! use git_spawn::{GitCommand, Repository};
//!
//! # async fn example() -> git_spawn::Result<()> {
//! let repo = Repository::open("/repo")?;
//! // Started from a git hook, where GIT_DIR and GIT_INDEX_FILE point at the
//! // repository running the hook: ignore them.
//! repo.status().scrub_git_env().execute().await?;
//! # Ok(())
//! # }
//! ```

use std::ffi::OsStr;

/// Variables removed by [`EnvironmentBase::ScrubGit`], besides every
/// `GIT_CONFIG_KEY_<n>` and `GIT_CONFIG_VALUE_<n>`.
///
/// The list is the output of `git rev-parse --local-env-vars` (the variables
/// Git itself clears before running a command in a different repository),
/// plus the variables from the "Git configuration" and "The Git Repository"
/// sections of the `git(1)` ENVIRONMENT documentation that change which
/// repository is discovered or which configuration is read:
///
/// | Variable | Effect |
/// |---|---|
/// | `GIT_DIR`, `GIT_WORK_TREE`, `GIT_IMPLICIT_WORK_TREE`, `GIT_COMMON_DIR` | repository and work tree location |
/// | `GIT_INDEX_FILE`, `GIT_INDEX_VERSION` | index location and format |
/// | `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_QUARANTINE_PATH` | object storage |
/// | `GIT_CEILING_DIRECTORIES`, `GIT_DISCOVERY_ACROSS_FILESYSTEM` | repository discovery |
/// | `GIT_NAMESPACE`, `GIT_REPLACE_REF_BASE`, `GIT_NO_REPLACE_OBJECTS`, `GIT_GRAFT_FILE`, `GIT_SHALLOW_FILE` | ref and history views |
/// | `GIT_PREFIX` | set by Git for aliases and hooks |
/// | `GIT_CONFIG`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM` | which config files are read |
/// | `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT` (+ numbered pairs) | injected `-c` config |
///
/// See <https://git-scm.com/docs/git#_environment_variables>.
pub const SCRUBBED_GIT_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_INDEX_VERSION",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_QUARANTINE_PATH",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_NAMESPACE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Starting environment for a spawned `git`, before explicit updates.
///
/// Variants are ordered from least to most restrictive. When defaults and a
/// command both choose a base, the more restrictive one is used, so a
/// per-command choice can tighten but never loosen a default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum EnvironmentBase {
    /// Inherit the full parent environment.
    #[default]
    Inherit,
    /// Inherit the parent environment without Git's repository-locating and
    /// config-injecting variables. See [`SCRUBBED_GIT_VARIABLES`].
    ScrubGit,
    /// Start from an empty environment.
    Clear,
}

/// Whether `ScrubGit` removes `key` from the inherited environment.
///
/// Environment keys are case-insensitive on Windows, so the comparison is
/// too.
#[must_use]
pub fn is_scrubbed_git_variable(key: &OsStr) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };
    #[cfg(windows)]
    let key = key.to_ascii_uppercase();
    #[cfg(windows)]
    let key = key.as_str();

    if SCRUBBED_GIT_VARIABLES.contains(&key) {
        return true;
    }
    numbered_suffix(key, "GIT_CONFIG_KEY_") || numbered_suffix(key, "GIT_CONFIG_VALUE_")
}

fn numbered_suffix(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Apply `base` to a command that would otherwise inherit everything.
pub(crate) fn apply_base(base: EnvironmentBase, cmd: &mut tokio::process::Command) {
    match base {
        EnvironmentBase::Inherit => {}
        EnvironmentBase::ScrubGit => {
            for (key, _) in std::env::vars_os() {
                if is_scrubbed_git_variable(&key) {
                    cmd.env_remove(key);
                }
            }
        }
        EnvironmentBase::Clear => {
            cmd.env_clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_matches_listed_and_numbered_config_variables() {
        for key in SCRUBBED_GIT_VARIABLES {
            assert!(is_scrubbed_git_variable(OsStr::new(key)), "{key}");
        }
        for key in [
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_CONFIG_KEY_12",
        ] {
            assert!(is_scrubbed_git_variable(OsStr::new(key)), "{key}");
        }
    }

    #[test]
    fn scrub_keeps_unrelated_variables() {
        for key in [
            "PATH",
            "HOME",
            "LANG",
            "GIT_TERMINAL_PROMPT",
            "GIT_SSH_COMMAND",
            "GIT_AUTHOR_NAME",
            "GIT_CONFIG_KEY_",
            "GIT_CONFIG_KEY_x",
            "GIT_CONFIG_VALUEX",
        ] {
            assert!(!is_scrubbed_git_variable(OsStr::new(key)), "{key}");
        }
    }

    #[test]
    fn bases_order_from_least_to_most_restrictive() {
        assert!(EnvironmentBase::Inherit < EnvironmentBase::ScrubGit);
        assert!(EnvironmentBase::ScrubGit < EnvironmentBase::Clear);
    }
}
