//! Invocation policy shared by many commands.
//!
//! A [`CommandDefaults`] value holds Git-global arguments and child
//! environment updates that should apply to every command built from a
//! [`Repository`](crate::Repository) or applied to a standalone
//! [`CommandExecutor`]. It is the place to put invocation-local policy that
//! would otherwise have to be repeated at every call site, where one missed
//! call site silently runs without it.
//!
//! Defaults always come first. Per-command
//! [`global_arg`](crate::GitCommand::global_arg),
//! [`env`](crate::GitCommand::env) and
//! [`env_remove`](crate::GitCommand::env_remove) values are applied after the
//! defaults, so a per-command setting wins wherever Git or the environment
//! gives the later value precedence (`-c name=value` and environment updates
//! both use last-wins semantics).
//!
//! ```no_run
//! use git_spawn::{CommandDefaults, GitCommand, Repository};
//!
//! # async fn example() -> git_spawn::Result<()> {
//! let repo = Repository::open("/repo")?.with_defaults(CommandDefaults::no_hooks());
//!
//! // Runs as `git -c core.hooksPath=/dev/null -c core.fsmonitor=false worktree add ...`
//! // with `GIT_TERMINAL_PROMPT=0`, so no repository hook or fsmonitor runs.
//! repo.worktree(git_spawn::WorktreeCommand::add("/tmp/wt"))
//!     .execute()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use crate::command::CommandExecutor;
use crate::env::EnvironmentBase;
use crate::git_binary::GitVersion;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Path used for `core.hooksPath` by [`CommandDefaults::no_hooks`].
///
/// On Unix this is a character device, never a directory, so no hook file
/// can exist below it. On Windows no directory of that name is created
/// either. Either way Git finds no hook to run.
pub const NULL_HOOKS_PATH: &str = "/dev/null";

/// Git-global arguments and environment updates applied before any
/// per-command values.
///
/// See the [module documentation](self) for ordering rules.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CommandDefaults {
    global_args: Vec<OsString>,
    env: Vec<(OsString, Option<OsString>)>,
    env_base: EnvironmentBase,
    git_program: Option<PathBuf>,
    assumed_git_version: Option<GitVersion>,
    runner: Option<crate::runner::SharedRunner>,
}

impl std::fmt::Debug for CommandDefaults {
    // Environment values and config values can hold credentials, so Debug
    // reports counts only, like `CommandExecutor`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandDefaults")
            .field("global_argument_count", &self.global_args.len())
            .field("environment_update_count", &self.env.len())
            .field("env_base", &self.env_base)
            .field("has_git_program", &self.git_program.is_some())
            .field("assumed_git_version", &self.assumed_git_version)
            .field("has_runner", &self.runner.is_some())
            .finish()
    }
}

impl CommandDefaults {
    /// Empty defaults: no global arguments and no environment updates.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Preset that keeps repository-controlled commands from running.
    ///
    /// Adds:
    ///
    /// - `-c core.hooksPath=/dev/null` (see [`NULL_HOOKS_PATH`]), so no hook
    ///   in the repository's hooks directory runs;
    /// - `-c core.fsmonitor=false`, so no configured fsmonitor command runs;
    /// - `GIT_TERMINAL_PROMPT=0`, so Git fails instead of prompting for
    ///   credentials.
    ///
    /// Stdin already defaults to EOF for every command. This preset does not
    /// neutralize every config key that can run a command (for example
    /// filters, `core.sshCommand`, `diff.external`, or credential helpers);
    /// add `config` entries for the ones that matter to your use.
    #[must_use]
    pub fn no_hooks() -> Self {
        Self::new()
            .config("core.hooksPath", NULL_HOOKS_PATH)
            .config("core.fsmonitor", "false")
            .env("GIT_TERMINAL_PROMPT", "0")
    }

    /// Run every command with `LC_ALL=C`, so git's messages are
    /// untranslated English and [`Error::kind`](crate::Error::kind) can
    /// classify them. Also affects other locale-dependent output.
    #[must_use]
    pub fn c_locale(self) -> Self {
        self.env("LC_ALL", "C")
    }

    /// Run this git binary (absolute path) unless a command sets its own.
    /// See [`crate::git_binary`].
    #[must_use]
    pub fn git_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.git_program = Some(program.into());
        self
    }

    /// Treat git as `version` instead of probing it, unless a command sets
    /// its own. Meant for tests with a fake git.
    #[must_use]
    pub fn assume_git_version(mut self, version: GitVersion) -> Self {
        self.assumed_git_version = Some(version);
        self
    }

    /// Run every command through `runner` unless it sets its own.
    /// See [`crate::runner`].
    #[must_use]
    pub fn runner(mut self, runner: impl Into<crate::runner::SharedRunner>) -> Self {
        self.runner = Some(runner.into());
        self
    }

    /// Add one raw Git-global argument, placed before the subcommand.
    #[must_use]
    pub fn global_arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.global_args.push(arg.as_ref().to_owned());
        self
    }

    /// Add several ordered raw Git-global arguments.
    #[must_use]
    pub fn global_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.global_args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    /// Add invocation-local configuration: `-c <name>=<value>`.
    ///
    /// The value applies only to the spawned process and is never written to
    /// a config file.
    #[must_use]
    pub fn config(self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let mut pair = name.as_ref().to_owned();
        pair.push("=");
        pair.push(value.as_ref());
        self.global_arg("-c").global_arg(pair)
    }

    /// Set an environment variable in the child.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), Some(value.into())));
        self
    }

    /// Remove an inherited environment variable in the child.
    #[must_use]
    pub fn env_remove(mut self, key: impl Into<OsString>) -> Self {
        self.env.push((key.into(), None));
        self
    }

    /// Start every command from an empty environment.
    ///
    /// Combine with [`env_passthrough`](Self::env_passthrough) and
    /// [`env`](Self::env) for an allow-list. See [`crate::env`].
    #[must_use]
    pub fn env_clear(mut self) -> Self {
        self.env_base = self.env_base.max(EnvironmentBase::Clear);
        self
    }

    /// Drop Git's repository-locating and config-injecting variables from
    /// every command's inherited environment.
    ///
    /// See [`SCRUBBED_GIT_VARIABLES`](crate::env::SCRUBBED_GIT_VARIABLES).
    #[must_use]
    pub fn scrub_git_env(mut self) -> Self {
        self.env_base = self.env_base.max(EnvironmentBase::ScrubGit);
        self
    }

    /// Copy one variable from the parent's environment, read now, as an
    /// explicit update. A variable the parent does not have is left unset.
    #[must_use]
    pub fn env_passthrough(mut self, key: impl Into<OsString>) -> Self {
        let key = key.into();
        if let Some(value) = std::env::var_os(&key) {
            self.env.push((key, Some(value)));
        }
        self
    }

    /// Append every argument and environment update of `other` after this
    /// value's own. The more restrictive [`EnvironmentBase`] is kept.
    #[must_use]
    pub fn merge(mut self, other: &CommandDefaults) -> Self {
        self.global_args.extend(other.global_args.iter().cloned());
        self.env.extend(other.env.iter().cloned());
        self.env_base = self.env_base.max(other.env_base);
        if other.git_program.is_some() {
            self.git_program.clone_from(&other.git_program);
        }
        if other.assumed_git_version.is_some() {
            self.assumed_git_version = other.assumed_git_version;
        }
        if other.runner.is_some() {
            self.runner.clone_from(&other.runner);
        }
        self
    }

    /// The ordered Git-global arguments.
    #[must_use]
    pub fn get_global_args(&self) -> &[OsString] {
        &self.global_args
    }

    /// The ordered environment updates; `None` removes a variable.
    #[must_use]
    pub fn get_env(&self) -> &[(OsString, Option<OsString>)] {
        &self.env
    }

    /// The starting environment these defaults request.
    #[must_use]
    pub fn get_env_base(&self) -> EnvironmentBase {
        self.env_base
    }

    /// Whether these defaults change nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.global_args.is_empty()
            && self.env.is_empty()
            && self.env_base == EnvironmentBase::Inherit
            && self.git_program.is_none()
            && self.assumed_git_version.is_none()
            && self.runner.is_none()
    }

    /// The runner these defaults select, if any.
    #[must_use]
    pub fn get_runner(&self) -> Option<&crate::runner::SharedRunner> {
        self.runner.as_ref()
    }

    /// The git binary these defaults select, if any.
    #[must_use]
    pub fn get_git_program(&self) -> Option<&std::path::Path> {
        self.git_program.as_deref()
    }

    /// The git version these defaults assume, if any.
    #[must_use]
    pub fn get_assumed_git_version(&self) -> Option<GitVersion> {
        self.assumed_git_version
    }

    /// Insert these defaults ahead of the executor's existing global
    /// arguments and environment updates.
    ///
    /// Because the defaults are inserted at the front, values already on the
    /// executor (and values added later) still come after them, whatever the
    /// call order. The executor keeps the more restrictive of the two
    /// environment bases, and its own git program, assumed version and
    /// runner win over the defaults'.
    pub fn apply_to(&self, executor: &mut CommandExecutor) {
        executor.restrict_env_base(self.env_base);
        executor
            .global_args
            .splice(0..0, self.global_args.iter().cloned());
        executor.env.splice(0..0, self.env.iter().cloned());
        if executor.git_program.is_none() {
            executor.git_program.clone_from(&self.git_program);
        }
        if executor.assumed_git_version.is_none() {
            executor.assumed_git_version = self.assumed_git_version;
        }
        if executor.runner.is_none() {
            executor.runner.clone_from(&self.runner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn config_builds_dash_c_pair() {
        let defaults = CommandDefaults::new().config("core.fsmonitor", "false");
        assert_eq!(
            defaults.get_global_args(),
            os(&["-c", "core.fsmonitor=false"])
        );
    }

    #[test]
    fn no_hooks_preset_is_pinned() {
        let defaults = CommandDefaults::no_hooks();
        assert_eq!(
            defaults.get_global_args(),
            os(&[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false"
            ])
        );
        assert_eq!(
            defaults.get_env(),
            [(
                OsString::from("GIT_TERMINAL_PROMPT"),
                Some(OsString::from("0"))
            )]
        );
    }

    #[test]
    fn apply_to_prepends_before_existing_values() {
        let mut executor = CommandExecutor::new();
        executor.add_global_args(["-c", "user.name=late"]);
        executor.env.push(("A".into(), Some("late".into())));

        CommandDefaults::new()
            .config("user.name", "default")
            .env("A", "default")
            .env_remove("B")
            .apply_to(&mut executor);

        assert_eq!(
            executor.global_args,
            os(&["-c", "user.name=default", "-c", "user.name=late"])
        );
        assert_eq!(
            executor.env,
            vec![
                (OsString::from("A"), Some(OsString::from("default"))),
                (OsString::from("B"), None),
                (OsString::from("A"), Some(OsString::from("late"))),
            ]
        );
    }

    #[test]
    fn merge_appends_in_order() {
        let merged = CommandDefaults::new()
            .global_arg("--no-optional-locks")
            .merge(&CommandDefaults::no_hooks());
        assert_eq!(
            merged.get_global_args()[0],
            OsString::from("--no-optional-locks")
        );
        assert_eq!(merged.get_global_args().len(), 5);
        assert_eq!(merged.get_env().len(), 1);
    }

    #[test]
    fn env_base_only_tightens() {
        let mut executor = CommandExecutor::new().env_clear();
        CommandDefaults::new()
            .scrub_git_env()
            .apply_to(&mut executor);
        assert_eq!(executor.env_base, EnvironmentBase::Clear);

        let mut executor = CommandExecutor::new();
        CommandDefaults::new()
            .scrub_git_env()
            .apply_to(&mut executor);
        assert_eq!(executor.env_base, EnvironmentBase::ScrubGit);
        assert!(!CommandDefaults::new().scrub_git_env().is_empty());
    }

    #[test]
    fn debug_omits_values() {
        let rendered = format!("{:?}", CommandDefaults::new().env("TOKEN", "secret"));
        assert!(!rendered.contains("secret"));
        assert!(!rendered.contains("TOKEN"));
    }
}
