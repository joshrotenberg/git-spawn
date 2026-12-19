//! Locating the `git` binary and checking its version.
//!
//! # Which binary runs
//!
//! Every command spawns an absolute path, chosen in this order:
//!
//! 1. a program set on the command, executor or [`CommandDefaults`] with
//!    `git_program(path)`;
//! 2. the [`GIT_SPAWN_GIT`] environment variable (from the command's
//!    environment updates, else the parent process);
//! 3. the first `git` found in the **absolute** entries of `PATH`.
//!
//! `PATH` is the value set on the command or its [`CommandDefaults`] if
//! there is one, else the parent process's. Empty and relative entries
//! (`.`, `bin`) are skipped, so running inside a checkout never executes a
//! `git` planted in it. Overrides must be absolute paths.
//!
//! # Version floor
//!
//! The crate supports git [`MINIMUM_GIT_VERSION`] and newer. Before the
//! first command with a given binary, `<git> --version` is run once and the
//! result cached for the life of the process. Commands that use newer flags
//! declare the version they need through
//! [`GitCommand::required_git_version`](crate::GitCommand::required_git_version);
//! an older git returns [`Error::UnsupportedVersion`] without running the
//! command. To skip the probe (for example in tests with a fake git), set
//! the version with `assume_git_version`.
//!
//! [`CommandDefaults`]: crate::CommandDefaults

use crate::error::{Error, Result};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

/// Environment variable naming the git binary to run (absolute path).
pub const GIT_SPAWN_GIT: &str = "GIT_SPAWN_GIT";

/// Oldest git release this crate supports.
pub const MINIMUM_GIT_VERSION: GitVersion = GitVersion::new(2, 25, 0);

#[cfg(windows)]
const GIT_FILE_NAME: &str = "git.exe";
#[cfg(not(windows))]
const GIT_FILE_NAME: &str = "git";

/// A git release number, compared numerically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitVersion {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version.
    pub patch: u32,
}

impl GitVersion {
    /// A version from its parts.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parse `git --version` output or a bare version.
    ///
    /// Accepts `git version 2.43.0`, `2.39.3 (Apple Git-145)`,
    /// `2.41.0.windows.1` and `2.45`. Components after the third, and any
    /// suffix, are ignored.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix("git version").unwrap_or(text).trim();
        let token = text.split_whitespace().next()?;
        let mut parts = token.split('.');
        let number = |part: Option<&str>| -> Option<u32> {
            let digits: String = part?.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        };
        let major = number(parts.next())?;
        let minor = number(parts.next())?;
        let patch = number(parts.next()).unwrap_or(0);
        Some(Self::new(major, minor, patch))
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for GitVersion {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s).ok_or_else(|| Error::parse_error("not a git version"))
    }
}

/// Find `git` in the absolute entries of `path`, skipping empty and
/// relative entries.
///
/// Returns [`Error::GitNotFound`] when no absolute entry holds one.
pub fn find_git_in(path: &OsStr) -> Result<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    let Some(first) = dirs.first().cloned() else {
        return Err(Error::GitNotFound);
    };
    let joined = std::env::join_paths(&dirs).map_err(|_| Error::GitNotFound)?;
    which::which_in(GIT_FILE_NAME, Some(joined), first).map_err(|_| Error::GitNotFound)
}

/// The value the child would see for `key`: the last matching update, or
/// the parent's value when there is none. `Some(None)` means removed.
fn updated_var(env: &[(OsString, Option<OsString>)], key: &str) -> Option<Option<OsString>> {
    env.iter()
        .rev()
        .find(|(name, _)| same_key(name, key))
        .map(|(_, value)| value.clone())
}

fn same_key(name: &OsStr, key: &str) -> bool {
    if cfg!(windows) {
        name.to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(key))
    } else {
        name == key
    }
}

fn absolute(path: PathBuf, source: &str) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Error::invalid_config(format!(
            "{source} must be an absolute path to git"
        )))
    }
}

/// Resolve the binary for a command; see the [module docs](self).
pub(crate) fn resolve(
    program: Option<&Path>,
    env: &[(OsString, Option<OsString>)],
) -> Result<PathBuf> {
    if let Some(program) = program {
        return absolute(program.to_path_buf(), "git_program");
    }
    let override_value = match updated_var(env, GIT_SPAWN_GIT) {
        Some(value) => value,
        None => std::env::var_os(GIT_SPAWN_GIT),
    };
    if let Some(value) = override_value.filter(|value| !value.is_empty()) {
        return absolute(PathBuf::from(value), GIT_SPAWN_GIT);
    }
    // A removed PATH falls back to the parent's for lookup, as
    // `std::process::Command` does.
    let path = updated_var(env, "PATH")
        .flatten()
        .or_else(|| std::env::var_os("PATH"))
        .ok_or(Error::GitNotFound)?;
    find_git_in(&path)
}

fn cache() -> &'static Mutex<HashMap<PathBuf, GitVersion>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, GitVersion>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn cached(program: &Path) -> Option<GitVersion> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(program)
        .copied()
}

fn store(program: &Path, output: std::io::Result<std::process::Output>) -> Result<GitVersion> {
    let output = output.map_err(|source| match source.kind() {
        std::io::ErrorKind::NotFound => Error::GitNotFound,
        _ => Error::Io {
            message: "failed to run git --version".into(),
            source,
        },
    })?;
    let version = GitVersion::parse(&String::from_utf8_lossy(&output.stdout))
        .filter(|_| output.status.success())
        .ok_or_else(|| Error::parse_error("git --version printed no version"))?;
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(program.to_path_buf(), version);
    Ok(version)
}

/// The version of `program`, probing it once per process.
pub(crate) async fn version_of(program: &Path) -> Result<GitVersion> {
    if let Some(version) = cached(program) {
        return Ok(version);
    }
    #[cfg(feature = "blocking")]
    if crate::blocking::is_active() {
        return version_of_blocking(program);
    }
    let output = tokio::process::Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    store(program, output)
}

#[cfg(feature = "blocking")]
fn version_of_blocking(program: &Path) -> Result<GitVersion> {
    let output = std::process::Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output();
    store(program, output)
}

/// Check `found` against the crate floor and `required`.
pub(crate) fn check(found: GitVersion, required: Option<GitVersion>) -> Result<()> {
    let minimum = required.map_or(MINIMUM_GIT_VERSION, |r| r.max(MINIMUM_GIT_VERSION));
    if found < minimum {
        return Err(Error::UnsupportedVersion {
            found: found.to_string(),
            minimum: minimum.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_version_strings() {
        let v = |s| GitVersion::parse(s);
        assert_eq!(v("git version 2.43.0\n"), Some(GitVersion::new(2, 43, 0)));
        assert_eq!(
            v("git version 2.39.3 (Apple Git-145)"),
            Some(GitVersion::new(2, 39, 3))
        );
        assert_eq!(
            v("git version 2.41.0.windows.1"),
            Some(GitVersion::new(2, 41, 0))
        );
        assert_eq!(v("2.45"), Some(GitVersion::new(2, 45, 0)));
        assert_eq!(v("2.46.0-rc1"), Some(GitVersion::new(2, 46, 0)));
        assert_eq!(v("not git"), None);
        assert_eq!(v(""), None);
    }

    #[test]
    fn floor_and_requirement() {
        assert!(check(MINIMUM_GIT_VERSION, None).is_ok());
        assert!(matches!(
            check(GitVersion::new(2, 20, 0), None),
            Err(Error::UnsupportedVersion { .. })
        ));
        assert!(check(GitVersion::new(2, 43, 0), Some(GitVersion::new(2, 38, 0))).is_ok());
        match check(GitVersion::new(2, 30, 0), Some(GitVersion::new(2, 38, 0))) {
            Err(Error::UnsupportedVersion { found, minimum }) => {
                assert_eq!(found, "2.30.0");
                assert_eq!(minimum, "2.38.0");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn relative_and_empty_path_entries_are_skipped() {
        let real = find_git_in(&std::env::var_os("PATH").unwrap()).unwrap();
        assert!(real.is_absolute());
        let mut entries = vec![PathBuf::new(), PathBuf::from("."), PathBuf::from("bin")];
        entries.push(real.parent().unwrap().to_path_buf());
        let path = std::env::join_paths(entries).unwrap();
        assert_eq!(find_git_in(&path).unwrap(), real);
        assert!(matches!(
            find_git_in(OsStr::new(".")),
            Err(Error::GitNotFound)
        ));
    }

    #[test]
    fn overrides_must_be_absolute() {
        assert!(matches!(
            resolve(Some(Path::new("git")), &[]),
            Err(Error::InvalidConfig { .. })
        ));
        let env = [(OsString::from(GIT_SPAWN_GIT), Some(OsString::from("git")))];
        assert!(matches!(
            resolve(None, &env),
            Err(Error::InvalidConfig { .. })
        ));
        let program = std::env::temp_dir().join("my-git");
        let env = [(
            OsString::from(GIT_SPAWN_GIT),
            Some(program.clone().into_os_string()),
        )];
        assert_eq!(resolve(None, &env).unwrap(), program);
    }
}
