//! Typed outcomes for `push`, `merge` and `rebase`.
//!
//! - [`PushCommand::execute_report`](crate::PushCommand::execute_report)
//!   runs `git push --porcelain` and returns a [`PushReport`] with one
//!   [`PushedRef`] per ref. Refs the remote rejected are entries, not an
//!   error.
//! - [`MergeCommand::execute_outcome`](crate::MergeCommand::execute_outcome)
//!   and [`RebaseCommand::execute_outcome`](crate::RebaseCommand::execute_outcome)
//!   return an [`IntegrationOutcome`], with stopping on conflicts as
//!   [`IntegrationOutcome::Conflict`] rather than an error.
//!
//! In each case git refusing to start (unknown ref, local changes in the
//! way, transport or authentication failure) is still an `Err`.

use crate::command::CommandOutput;

/// The result of `git push --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PushReport {
    /// The destination git printed (`To <url>`).
    pub destination: Option<String>,
    /// One entry per ref git reported.
    pub refs: Vec<PushedRef>,
}

impl PushReport {
    /// `true` when no ref was rejected.
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.rejected().next().is_none()
    }

    /// The rejected refs.
    pub fn rejected(&self) -> impl Iterator<Item = &PushedRef> {
        self.refs
            .iter()
            .filter(|r| matches!(r.status, PushRefStatus::Rejected(_)))
    }

    /// The entry for a destination ref (`refs/heads/main`).
    #[must_use]
    pub fn get(&self, destination: &str) -> Option<&PushedRef> {
        self.refs.iter().find(|r| r.destination == destination)
    }
}

/// One ref in a [`PushReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PushedRef {
    /// Local source ref; `None` for a deletion.
    pub source: Option<String>,
    /// Remote destination ref.
    pub destination: String,
    /// What happened.
    pub status: PushRefStatus,
    /// Git's summary text (`abc123..def456`, `[new branch]`, ...).
    pub summary: String,
}

/// What happened to one pushed ref.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PushRefStatus {
    /// Fast-forward update (flag ` `).
    FastForward,
    /// Forced update (flag `+`).
    Forced,
    /// New ref created (flag `*`).
    New,
    /// Ref deleted (flag `-`).
    Deleted,
    /// Remote already had this value (flag `=`).
    UpToDate,
    /// Not updated (flag `!`).
    Rejected(PushRejection),
}

/// Why a ref was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PushRejection {
    /// The update is not a fast-forward of the remote ref.
    NonFastForward,
    /// The remote has commits the local repository has not fetched.
    FetchFirst,
    /// A `--force-with-lease` expectation no longer holds.
    Stale,
    /// The ref (usually a tag) already exists on the remote.
    AlreadyExists,
    /// The update needs `--force` (for example replacing a non-commit).
    NeedsForce,
    /// The remote side refused it (hook, protection rule, ...).
    RemoteRejected {
        /// The reason the remote gave.
        reason: String,
    },
    /// Some other reason, as git printed it.
    Other {
        /// Git's reason text.
        reason: String,
    },
}

/// Parse `git push --porcelain` stdout.
///
/// Each ref line is `<flag>\t<from>:<to>\t<summary>`; `To <url>` names the
/// destination and `Done` ends the report.
#[must_use]
pub fn parse_push_porcelain(stdout: &str) -> PushReport {
    let mut report = PushReport::default();
    for line in stdout.lines() {
        if let Some(url) = line.strip_prefix("To ") {
            report.destination = Some(url.to_string());
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let (Some(flag), Some(refs), Some(summary)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some((from, to)) = refs.split_once(':') else {
            continue;
        };
        let status = match flag {
            " " => PushRefStatus::FastForward,
            "+" => PushRefStatus::Forced,
            "*" => PushRefStatus::New,
            "-" => PushRefStatus::Deleted,
            "=" => PushRefStatus::UpToDate,
            "!" => PushRefStatus::Rejected(rejection(summary)),
            _ => continue,
        };
        report.refs.push(PushedRef {
            source: (!from.is_empty()).then(|| from.to_string()),
            destination: to.to_string(),
            status,
            summary: summary.to_string(),
        });
    }
    report
}

fn rejection(summary: &str) -> PushRejection {
    let reason = summary
        .split_once('(')
        .and_then(|(_, rest)| rest.rsplit_once(')'))
        .map_or("", |(reason, _)| reason)
        .to_string();
    if summary.starts_with("[remote rejected]") || summary.starts_with("[remote failure]") {
        return PushRejection::RemoteRejected { reason };
    }
    match reason.as_str() {
        "non-fast-forward" => PushRejection::NonFastForward,
        "fetch first" => PushRejection::FetchFirst,
        "stale info" => PushRejection::Stale,
        "already exists" => PushRejection::AlreadyExists,
        "needs force" => PushRejection::NeedsForce,
        _ => PushRejection::Other { reason },
    }
}

/// How a merge or rebase ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrationOutcome {
    /// The operation finished (a merge commit, a rebased branch, or a
    /// concluded `--continue`).
    Completed,
    /// The branch was fast-forwarded.
    FastForward,
    /// Nothing to do: already up to date.
    UpToDate,
    /// Git stopped with conflicts; the operation is still in progress.
    Conflict {
        /// Paths with unmerged index entries.
        paths: Vec<String>,
        /// Paths `git rerere` resolved from a recorded resolution (they may
        /// still appear in `paths` until staged).
        rerere_resolved: Vec<String>,
    },
}

impl IntegrationOutcome {
    /// `true` for [`Conflict`](Self::Conflict).
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }
}

/// Paths named by rerere's `Resolved '<path>' using previous resolution.`
/// and `Staged '<path>' using previous resolution.` lines.
pub(crate) fn rerere_paths(output: &CommandOutput) -> Vec<String> {
    let text = format!("{}\n{}", output.stdout_str(), output.stderr_str());
    text.lines()
        .filter_map(|line| {
            let rest = line
                .strip_prefix("Resolved '")
                .or_else(|| line.strip_prefix("Staged '"))?;
            let (path, tail) = rest.rsplit_once('\'')?;
            tail.contains("using previous resolution")
                .then(|| path.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_mixed_report() {
        let stdout = "To ../o.git\n\
*\trefs/heads/feat:refs/heads/feat\t[new branch]\n\
!\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)\n\
\x20\trefs/heads/a:refs/heads/a\t1111111..2222222\n\
+\trefs/heads/b:refs/heads/b\t1111111...2222222 (forced update)\n\
-\t:refs/heads/old\t[deleted]\n\
=\trefs/heads/c:refs/heads/c\t[up to date]\n\
!\trefs/heads/d:refs/heads/d\t[rejected] (stale info)\n\
!\trefs/heads/e:refs/heads/e\t[remote rejected] (pre-receive hook declined)\n\
!\trefs/tags/v1:refs/tags/v1\t[rejected] (already exists)\n\
!\trefs/heads/f:refs/heads/f\t[rejected] (fetch first)\n\
Done\n";
        let report = parse_push_porcelain(stdout);
        assert_eq!(report.destination.as_deref(), Some("../o.git"));
        let status = |d: &str| report.get(d).unwrap().status.clone();
        assert_eq!(status("refs/heads/feat"), PushRefStatus::New);
        assert_eq!(
            status("refs/heads/main"),
            PushRefStatus::Rejected(PushRejection::NonFastForward)
        );
        assert_eq!(status("refs/heads/a"), PushRefStatus::FastForward);
        assert_eq!(status("refs/heads/b"), PushRefStatus::Forced);
        assert_eq!(status("refs/heads/old"), PushRefStatus::Deleted);
        assert_eq!(report.get("refs/heads/old").unwrap().source, None);
        assert_eq!(status("refs/heads/c"), PushRefStatus::UpToDate);
        assert_eq!(
            status("refs/heads/d"),
            PushRefStatus::Rejected(PushRejection::Stale)
        );
        assert_eq!(
            status("refs/heads/e"),
            PushRefStatus::Rejected(PushRejection::RemoteRejected {
                reason: "pre-receive hook declined".into()
            })
        );
        assert_eq!(
            status("refs/tags/v1"),
            PushRefStatus::Rejected(PushRejection::AlreadyExists)
        );
        assert_eq!(
            status("refs/heads/f"),
            PushRefStatus::Rejected(PushRejection::FetchFirst)
        );
        assert_eq!(report.rejected().count(), 5);
        assert!(!report.is_success());
    }

    #[test]
    fn rerere_lines() {
        let output = CommandOutput {
            stdout: b"Auto-merging a.txt\nCONFLICT (content): Merge conflict in a.txt\nResolved 'a.txt' using previous resolution.\n".to_vec(),
            stderr: b"Staged 'dir/b c.txt' using previous resolution.\n".to_vec(),
            status: crate::output::ProcessStatus::Exited { code: 1 },
            exit_code: 1,
            success: false,
        };
        assert_eq!(rerere_paths(&output), ["a.txt", "dir/b c.txt"]);
    }
}

/// Which command [`integrate`] runs, for reading its success output.
#[derive(Clone, Copy)]
pub(crate) enum Integration {
    Merge,
    Rebase,
}

/// Paths with unmerged index entries, through the command's executor
/// settings (cwd, env, defaults, runner) without its raw arguments.
async fn unmerged_paths(executor: &crate::command::CommandExecutor) -> crate::Result<Vec<String>> {
    let mut executor = executor.clone();
    executor.raw_args.clear();
    let output = executor
        .execute_command_os(
            ["diff", "--name-only", "--diff-filter=U", "-z"]
                .map(std::ffi::OsString::from)
                .to_vec(),
        )
        .await?;
    Ok(output
        .stdout
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

/// Run a merge or rebase and classify how it ended. `continuing` is true
/// for `--continue` / `--skip`, which start from a conflicted state.
pub(crate) async fn integrate<C>(
    command: &C,
    kind: Integration,
    continuing: bool,
    concluding: bool,
) -> crate::Result<IntegrationOutcome>
where
    C: crate::GitCommand + Clone + Sync,
{
    let mut command = command.clone();
    command.c_locale();
    let executor = command.get_executor().clone();
    // Conflicts left over from before mean git will refuse to start; that
    // refusal must not read as a new conflict.
    let conflicted_before = !continuing && !unmerged_paths(&executor).await?.is_empty();

    let output = command.execute_raw_unchecked().await?;
    if output.success {
        if concluding {
            return Ok(IntegrationOutcome::Completed);
        }
        let text = format!("{}\n{}", output.stdout_str(), output.stderr_str());
        let (up_to_date, fast_forward) = match kind {
            Integration::Merge => ("Already up to date", "Fast-forward"),
            Integration::Rebase => ("is up to date", "Fast-forwarded"),
        };
        return Ok(if text.contains(up_to_date) {
            IntegrationOutcome::UpToDate
        } else if text.contains(fast_forward) {
            IntegrationOutcome::FastForward
        } else {
            IntegrationOutcome::Completed
        });
    }

    if matches!(output.status, crate::ProcessStatus::Exited { .. }) && !conflicted_before {
        let paths = unmerged_paths(&executor).await?;
        if !paths.is_empty() {
            return Ok(IntegrationOutcome::Conflict {
                paths,
                rerere_resolved: rerere_paths(&output),
            });
        }
    }
    let rendered = std::iter::once("git".to_string())
        .chain(command.build_command_args())
        .collect::<Vec<_>>()
        .join(" ");
    Err(crate::Error::from_command_output(rendered, output))
}
