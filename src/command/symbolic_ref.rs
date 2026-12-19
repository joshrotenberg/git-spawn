//! `git symbolic-ref` — read or modify a symbolic ref (most commonly `HEAD`).

use crate::command::{CommandExecutor, GitCommand, absent_on};
use crate::error::{Error, Result};
use async_trait::async_trait;

/// Actions supported by `git symbolic-ref`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SymbolicRefAction {
    /// Read the target of `ref` (e.g. `HEAD` -> `refs/heads/main`).
    Read {
        /// Ref name to read.
        name: String,
        /// `--quiet` suppresses errors when the ref is not symbolic.
        quiet: bool,
        /// `--short` shows the short form (`main`).
        short: bool,
    },
    /// Set `name` to point at `target`.
    Set {
        /// Ref name.
        name: String,
        /// Target ref.
        target: String,
        /// `-m <reason>` reflog message.
        reason: Option<String>,
    },
    /// Delete the symbolic ref.
    Delete {
        /// Ref name.
        name: String,
        /// `-q` suppress errors.
        quiet: bool,
    },
}

/// Builder for `git symbolic-ref`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SymbolicRefCommand {
    /// Shared executor.
    pub executor: CommandExecutor,
    /// Action.
    pub action: SymbolicRefAction,
}

impl SymbolicRefCommand {
    /// Read the target of `name` (e.g. `read("HEAD")`).
    pub fn read(name: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: SymbolicRefAction::Read {
                name: name.into(),
                quiet: false,
                short: false,
            },
        }
    }

    /// `--short` for a read (only applies when the action is [`read`](Self::read)).
    pub fn short(&mut self) -> &mut Self {
        if let SymbolicRefAction::Read { short, .. } = &mut self.action {
            *short = true;
        }
        self
    }

    /// Set `name` to point at `target`.
    pub fn set(name: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: SymbolicRefAction::Set {
                name: name.into(),
                target: target.into(),
                reason: None,
            },
        }
    }

    /// Set the reflog reason (`-m`, only for [`set`](Self::set)).
    pub fn reason(&mut self, r: impl Into<String>) -> &mut Self {
        if let SymbolicRefAction::Set { reason, .. } = &mut self.action {
            *reason = Some(r.into());
        }
        self
    }

    /// Delete the symbolic ref.
    pub fn delete(name: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: SymbolicRefAction::Delete {
                name: name.into(),
                quiet: false,
            },
        }
    }

    /// Run a [`read`](Self::read) and return the target, or `None` when the
    /// ref is not symbolic (a detached `HEAD`, a plain branch) or does not
    /// exist.
    ///
    /// Forces `--quiet`. Absence: exit 1. Every other non-zero exit, such as
    /// 128 outside a repository, and every timeout, cancellation or
    /// capture-limit failure stays an `Err`.
    ///
    /// Returns [`Error::InvalidConfig`] for any other action.
    pub async fn execute_target(&self) -> Result<Option<String>> {
        let mut command = self.clone();
        match &mut command.action {
            SymbolicRefAction::Read { quiet, .. } => *quiet = true,
            _ => {
                return Err(Error::invalid_config(
                    "execute_target only applies to symbolic-ref reads",
                ));
            }
        }
        absent_on(command.execute().await, &[1])
    }

    /// Suppress errors for [`read`](Self::read) and [`delete`](Self::delete).
    pub fn quiet(&mut self) -> &mut Self {
        match &mut self.action {
            SymbolicRefAction::Read { quiet, .. } | SymbolicRefAction::Delete { quiet, .. } => {
                *quiet = true
            }
            SymbolicRefAction::Set { .. } => {}
        }
        self
    }
}

#[async_trait]
impl GitCommand for SymbolicRefCommand {
    /// Trimmed stdout — the resolved target for `read`, empty for `set` / `delete`.
    type Output = String;

    fn get_executor(&self) -> &CommandExecutor {
        &self.executor
    }

    fn get_executor_mut(&mut self) -> &mut CommandExecutor {
        &mut self.executor
    }

    fn validate_arguments(&self) -> crate::error::Result<()> {
        use crate::command::check_positional;
        match &self.action {
            SymbolicRefAction::Read { name, .. } | SymbolicRefAction::Delete { name, .. } => {
                check_positional("ref", name)
            }
            SymbolicRefAction::Set { name, target, .. } => {
                check_positional("ref", name)?;
                check_positional("target", target)
            }
        }
    }

    fn build_command_args(&self) -> Vec<String> {
        let mut args = vec!["symbolic-ref".to_string()];
        match &self.action {
            SymbolicRefAction::Read { name, quiet, short } => {
                if *quiet {
                    args.push("--quiet".into());
                }
                if *short {
                    args.push("--short".into());
                }
                args.push(name.clone());
            }
            SymbolicRefAction::Set {
                name,
                target,
                reason,
            } => {
                if let Some(r) = reason {
                    args.push("-m".into());
                    args.push(r.clone());
                }
                args.push(name.clone());
                args.push(target.clone());
            }
            SymbolicRefAction::Delete { name, quiet } => {
                args.push("--delete".into());
                if *quiet {
                    args.push("-q".into());
                }
                args.push(name.clone());
            }
        }
        args
    }

    async fn execute(&self) -> Result<String> {
        if let SymbolicRefAction::Read { name, .. } | SymbolicRefAction::Set { name, .. } =
            &self.action
        {
            if name.is_empty() {
                return Err(Error::invalid_config("symbolic-ref requires a ref name"));
            }
        }
        let out = self.execute_raw().await?;
        Ok(out.stdout_trimmed())
    }
}
