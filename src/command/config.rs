//! `git config` — get and set repository or global options.

use crate::command::{CommandExecutor, CommandOutput, GitCommand, absent_on};
use crate::error::{Error, Result};
use async_trait::async_trait;

/// Configuration scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigScope {
    /// `--local` (default for a repo).
    Local,
    /// `--global` (~/.gitconfig).
    Global,
    /// `--system` (system-wide).
    System,
    /// `--worktree`.
    Worktree,
}

/// Canonical value type for reads (`--type=<type>`).
///
/// Git normalizes the stored value to this type's canonical spelling, so
/// `yes`, `on` and `1` all read back as `true` with [`ConfigValueType::Bool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigValueType {
    /// `--type=bool`.
    Bool,
    /// `--type=int`.
    Int,
    /// `--type=bool-or-int`.
    BoolOrInt,
    /// `--type=path`: expand `~/` and `%(prefix)/`.
    Path,
    /// `--type=expiry-date`.
    ExpiryDate,
}

impl ConfigValueType {
    fn as_arg(self) -> &'static str {
        match self {
            Self::Bool => "--type=bool",
            Self::Int => "--type=int",
            Self::BoolOrInt => "--type=bool-or-int",
            Self::Path => "--type=path",
            Self::ExpiryDate => "--type=expiry-date",
        }
    }
}

/// Actions supported by `git config`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ConfigAction {
    /// Get a value.
    Get {
        /// Key, e.g. `"user.email"`.
        key: String,
    },
    /// Get all values for a multi-valued key.
    GetAll {
        /// Key.
        key: String,
    },
    /// Set a value.
    Set {
        /// Key.
        key: String,
        /// Value.
        value: String,
    },
    /// Unset a value.
    Unset {
        /// Key.
        key: String,
    },
    /// Unset all values for a key.
    UnsetAll {
        /// Key.
        key: String,
    },
    /// Add an additional value for a multi-valued key.
    Add {
        /// Key.
        key: String,
        /// Value.
        value: String,
    },
    /// List all config keys.
    List,
}

/// Builder for `git config`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ConfigCommand {
    /// Shared executor.
    pub executor: CommandExecutor,
    /// Action.
    pub action: ConfigAction,
    /// Optional scope.
    pub scope: Option<ConfigScope>,
    /// Optional `--type=<type>` for reads.
    pub value_type: Option<ConfigValueType>,
}

impl ConfigCommand {
    /// `config <key>` — get a value.
    pub fn get(key: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::Get { key: key.into() },
            scope: None,
            value_type: None,
        }
    }

    /// `config --get-all <key>`.
    pub fn get_all(key: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::GetAll { key: key.into() },
            scope: None,
            value_type: None,
        }
    }

    /// `config <key> <value>` — set a value.
    pub fn set(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::Set {
                key: key.into(),
                value: value.into(),
            },
            scope: None,
            value_type: None,
        }
    }

    /// `config --unset <key>`.
    pub fn unset(key: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::Unset { key: key.into() },
            scope: None,
            value_type: None,
        }
    }

    /// `config --unset-all <key>`.
    pub fn unset_all(key: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::UnsetAll { key: key.into() },
            scope: None,
            value_type: None,
        }
    }

    /// `config --add <key> <value>`.
    pub fn add(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::Add {
                key: key.into(),
                value: value.into(),
            },
            scope: None,
            value_type: None,
        }
    }

    /// `config --list`.
    #[must_use]
    pub fn list() -> Self {
        Self {
            executor: CommandExecutor::default(),
            action: ConfigAction::List,
            scope: None,
            value_type: None,
        }
    }

    /// Limit to a particular scope.
    pub fn scope(&mut self, s: ConfigScope) -> &mut Self {
        self.scope = Some(s);
        self
    }

    /// Ask git to read the value as `t` and print its canonical form
    /// (`--type=<t>`).
    pub fn value_type(&mut self, t: ConfigValueType) -> &mut Self {
        self.value_type = Some(t);
        self
    }
}

#[async_trait]
impl GitCommand for ConfigCommand {
    type Output = CommandOutput;

    fn get_executor(&self) -> &CommandExecutor {
        &self.executor
    }

    fn get_executor_mut(&mut self) -> &mut CommandExecutor {
        &mut self.executor
    }

    fn build_command_args(&self) -> Vec<String> {
        let mut args = vec!["config".to_string()];
        match self.scope {
            Some(ConfigScope::Local) => args.push("--local".into()),
            Some(ConfigScope::Global) => args.push("--global".into()),
            Some(ConfigScope::System) => args.push("--system".into()),
            Some(ConfigScope::Worktree) => args.push("--worktree".into()),
            None => {}
        }
        if let Some(t) = self.value_type {
            args.push(t.as_arg().into());
        }
        match &self.action {
            ConfigAction::Get { key } => args.push(key.clone()),
            ConfigAction::GetAll { key } => {
                args.push("--get-all".into());
                args.push(key.clone());
            }
            ConfigAction::Set { key, value } => {
                args.push(key.clone());
                args.push(value.clone());
            }
            ConfigAction::Unset { key } => {
                args.push("--unset".into());
                args.push(key.clone());
            }
            ConfigAction::UnsetAll { key } => {
                args.push("--unset-all".into());
                args.push(key.clone());
            }
            ConfigAction::Add { key, value } => {
                args.push("--add".into());
                args.push(key.clone());
                args.push(value.clone());
            }
            ConfigAction::List => args.push("--list".into()),
        }
        args
    }

    async fn execute(&self) -> Result<CommandOutput> {
        // `git config --get` returns exit 1 when the key is missing; surface
        // that as CommandFailed per our standard model. Callers that want a
        // missing key treated as `None` should use `execute_value_opt`.
        self.execute_raw().await
    }
}

impl ConfigCommand {
    /// Convenience: run the command and return the trimmed value for `get`.
    ///
    /// Returns [`Error::InvalidConfig`] if the action isn't `get` or `get_all`.
    pub async fn execute_value(&self) -> Result<String> {
        match self.action {
            ConfigAction::Get { .. } | ConfigAction::GetAll { .. } => {
                let out = self.execute_raw().await?;
                Ok(out.stdout_trimmed())
            }
            _ => Err(Error::invalid_config(
                "execute_value only applies to get / get-all actions",
            )),
        }
    }

    /// Like [`execute_value`](Self::execute_value), but treats a missing key
    /// as `Ok(None)` rather than [`Error::CommandFailed`].
    ///
    /// Absence: exit 1 (the key is not set). Every other non-zero exit, such
    /// as 3 for an invalid config file or 128 outside a repository with
    /// `--local`, and every timeout, cancellation or capture-limit failure
    /// stays an `Err`.
    ///
    /// Returns [`Error::InvalidConfig`] if the action isn't `get` or `get_all`.
    pub async fn execute_value_opt(&self) -> Result<Option<String>> {
        match self.action {
            ConfigAction::Get { .. } | ConfigAction::GetAll { .. } => {
                Ok(absent_on(self.execute_raw().await, &[1])?.map(|out| out.stdout_trimmed()))
            }
            _ => Err(Error::invalid_config(
                "execute_value_opt only applies to get / get-all actions",
            )),
        }
    }

    /// Every value of a multi-valued key, in config order; empty when unset.
    ///
    /// Runs `--get-all` (a [`get`](Self::get) builder is read as `--get-all`
    /// too). Values are split on newlines, so a value containing a newline is
    /// returned as several entries.
    ///
    /// Absence: exit 1 (the key is not set) returns an empty `Vec`. Other
    /// failures stay errors as in [`execute_value_opt`](Self::execute_value_opt).
    ///
    /// Returns [`Error::InvalidConfig`] if the action isn't `get` or `get_all`.
    pub async fn execute_values(&self) -> Result<Vec<String>> {
        let key = match &self.action {
            ConfigAction::Get { key } | ConfigAction::GetAll { key } => key.clone(),
            _ => {
                return Err(Error::invalid_config(
                    "execute_values only applies to get / get-all actions",
                ));
            }
        };
        let mut command = self.clone();
        command.action = ConfigAction::GetAll { key };
        Ok(absent_on(command.execute_raw().await, &[1])?
            .map(|out| out.stdout_lines())
            .unwrap_or_default())
    }

    /// Read the key as a boolean (`--type=bool`), or `None` when unset.
    ///
    /// Git accepts `true`/`yes`/`on`/`1` and `false`/`no`/`off`/`0`, and a key
    /// present with no value (`[core] bare`) as `true`.
    ///
    /// Absence: exit 1 (the key is not set). A value git cannot read as a
    /// boolean makes git exit 128 and stays an `Err`, as do the failures
    /// listed on [`execute_value_opt`](Self::execute_value_opt).
    ///
    /// Returns [`Error::InvalidConfig`] if the action isn't `get` or `get_all`.
    pub async fn execute_bool(&self) -> Result<Option<bool>> {
        let mut command = self.clone();
        command.value_type = Some(ConfigValueType::Bool);
        match command.execute_value_opt().await? {
            None => Ok(None),
            Some(value) => match value.lines().next_back().unwrap_or_default() {
                "true" => Ok(Some(true)),
                "false" => Ok(Some(false)),
                _ => Err(Error::parse_error(
                    "git config --type=bool printed a value other than true/false",
                )),
            },
        }
    }
}
