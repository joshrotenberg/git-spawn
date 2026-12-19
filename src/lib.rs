//! # git-spawn
//!
//! A Rust wrapper around the `git` CLI. Each git subcommand is a struct with a
//! builder-style API; calling [`.execute().await`](GitCommand::execute) spawns
//! `git` as a subprocess and returns command-specific output.
//!
//! Unlike libraries that link against libgit2, this crate shells out to the
//! `git` binary installed on the host. That choice has trade-offs:
//!
//! | Pro                                          | Con                                    |
//! |----------------------------------------------|----------------------------------------|
//! | Behavior matches the user's local git        | Requires `git` on `PATH` at runtime    |
//! | Supports every flag — escape hatches for all | Higher per-call overhead than libgit2  |
//! | Honors `core.*` config, hooks, credentials   | Output parsing is up to you (or us!)   |
//!
//! If you want a scripting-like experience with the same flags you'd type in a
//! shell, this crate is for you. For in-process object database manipulation,
//! reach for [`git2`](https://docs.rs/git2) instead.
//!
//! ## Quick start
//!
//! ```no_run
//! use git_spawn::{GitCommand, Repository};
//!
//! # async fn example() -> git_spawn::Result<()> {
//! let repo = Repository::open("/path/to/repo")?;
//!
//! // Stage everything and commit.
//! repo.add().all().execute().await?;
//! repo.commit().message("snapshot").execute().await?;
//!
//! // Push to origin/main.
//! repo.push().remote("origin").refspec("main").execute().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Core concepts
//!
//! ### The `GitCommand` trait
//!
//! Every command struct implements [`GitCommand`]. That trait provides:
//!
//! - [`execute()`](GitCommand::execute) — run the command and decode output
//! - [`execute_raw_unchecked()`](GitCommand::execute_raw_unchecked) — preserve
//!   output and status when a documented non-zero exit is ordinary control flow
//! - [`arg()`](GitCommand::arg) / [`args()`](GitCommand::args) — append raw CLI
//!   arguments (the universal escape hatch)
//! - [`current_dir()`](GitCommand::current_dir) — choose the working directory
//! - [`env()`](GitCommand::env) — set environment variables
//! - [`with_timeout()`](GitCommand::with_timeout) — cap execution time
//!
//! ### `Repository`
//!
//! [`Repository`] is a cheap, cloneable handle to a working tree. Its accessor
//! methods return commands pre-scoped to that path, so you rarely need to set
//! `.current_dir()` explicitly:
//!
//! ```no_run
//! # async fn ex() -> git_spawn::Result<()> {
//! # use git_spawn::{GitCommand, Repository};
//! let repo = Repository::open("/path/to/repo")?;
//! let status = repo.status().format(
//!     git_spawn::command::status::StatusFormat::PorcelainV2
//! ).execute().await?;
//! println!("{}", status.stdout_str());
//! # Ok(())
//! # }
//! ```
//!
//! ### Typed parsers (the `parse` module)
//!
//! By default commands return [`CommandOutput`] — raw stdout/stderr plus the
//! exit status. For common outputs the [`parse`] module provides structured
//! types behind the `parse` feature (on by default):
//!
//! ```no_run
//! # #[cfg(feature = "parse")]
//! # async fn ex() -> git_spawn::Result<()> {
//! # use git_spawn::{GitCommand, Repository};
//! use git_spawn::command::status::StatusFormat;
//! use git_spawn::parse::{parse_status, StatusKind};
//!
//! let repo = Repository::open("/path/to/repo")?;
//! let out = repo.status()
//!     .format(StatusFormat::PorcelainV1)
//!     .null_terminate()
//!     .execute()
//!     .await?;
//! for entry in parse_status(&out.stdout_str())? {
//!     if entry.index == StatusKind::Modified {
//!         println!("modified in index: {}", entry.path);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Feature flags
//!
//! | Flag       | Default | Purpose                                            |
//! |------------|:-------:|----------------------------------------------------|
//! | `parse`    |   on    | Typed parsers in [`parse`]                         |
//! | `serde`    |   off   | `Serialize`/`Deserialize` on parser and workflow value types |
//! | `workflow` |   off   | Higher-level helpers ([`info`], [`branches`], [`changes`], [`conflicts`], [`history`], [`hooks`], [`patches`], [`remotes`], [`search`], [`signing`], [`stashes`], [`tags`], [`workflow`]); implies `parse` |
//! | `blocking` |   off   | Synchronous `execute_blocking` APIs without an async runtime; see `blocking` |
//! | `testing`  |   off   | Test support: `TestRepo` fixtures and a recording fake [`GitRunner`] (see `testing`) |
//!
//! ## Error handling
//!
//! All methods return [`Result<T>`](Result). The [`Error`] enum distinguishes
//! common failure modes — `git` missing from `PATH`, a non-zero exit, a
//! timeout, an invalid builder configuration, a path that isn't a git repo,
//! and so on. The [`Error::CommandFailed`] variant carries the captured
//! `stdout`, `stderr`, and exit code so you can present a good error message
//! or retry.
//!
//! [`Error::kind`] classifies any error into a [`GitFailureKind`]
//! (`NotARepository`, `NotAuthenticated`, `RemoteUnreachable`, `Conflict`,
//! `TimedOut`, ...), with [`Error::hint`] for a short suggestion. Git
//! failures are classified from git's English messages; see [`failure`] for
//! the mapping and [`GitCommand::c_locale`] for running under `LC_ALL=C`.
//!
//! ## Positional arguments that look like options
//!
//! Typed builder methods that take a ref, revision, branch, tag, remote, URL
//! or path as a positional argument refuse a value starting with `-` with
//! [`Error::InvalidConfig`] before git runs, so untrusted names (PR titles,
//! config values, user input) cannot turn into git options. The check is
//! available as [`command::check_positional`] for your own builders.
//!
//! Where git separates revisions from paths (`log`, `diff`, `diff-tree`,
//! `rev-list`, `show`, `checkout`), the builders end the revisions with `--`
//! even when no paths are given, so a branch with the same name as a file is
//! read as the branch. The separator is left out when raw arguments were
//! added, so raw options are not turned into pathspecs.
//!
//! The raw escape hatches ([`GitCommand::arg`], [`GitCommand::args`],
//! [`GitCommand::global_arg`] and friends) pass values through unchanged.
//!
//! ## Design principles
//!
//! - **One struct per subcommand** under [`command`]
//! - **Async-first** on [`tokio`]
//! - **Raw output by default**; typed parsing is opt-in via the `parse` module
//! - **Escape hatches everywhere** so the crate is useful for flags we haven't
//!   wrapped yet
//! - No global mutable configuration; small platform-specific unsafe blocks
//!   implement process-group signaling and Windows process containment

#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]

#[cfg(feature = "blocking")]
#[cfg_attr(docsrs, doc(cfg(feature = "blocking")))]
pub mod blocking;
pub mod command;
pub mod defaults;
pub mod env;
pub mod error;
pub mod execution;
pub mod failure;
pub mod git_binary;
pub mod outcome;
pub mod output;
pub mod redirect;
pub mod runner;
#[cfg(feature = "testing")]
#[cfg_attr(docsrs, doc(cfg(feature = "testing")))]
pub mod testing;
pub use command::StdinMode;
pub use execution::{
    CancellationToken, CaptureReport, CleanupReport, ExecutionFailure, ExecutionFailureKind,
    OutputLimits, OutputStream,
};
pub use output::ProcessStatus;
#[cfg(feature = "parse")]
#[cfg_attr(docsrs, doc(cfg(feature = "parse")))]
pub mod parse;
pub mod repo;

#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod branches;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod changes;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod conflicts;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod history;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod hooks;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod info;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod patches;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod remotes;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod search;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod signing;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod stashes;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod tags;
#[cfg(feature = "workflow")]
#[cfg_attr(docsrs, doc(cfg(feature = "workflow")))]
pub mod workflow;

pub use command::merge_tree::MergeTreeResult;
pub use command::{
    CommandExecutor, CommandOutput, GitCommand, add::AddCommand, am::AmCommand,
    apply::ApplyCommand, archive::ArchiveCommand, bisect::BisectCommand, blame::BlameCommand,
    branch::BranchCommand, bundle::BundleCommand, cat_file::CatFileCommand,
    check_attr::CheckAttrCommand, check_ignore::CheckIgnoreCommand,
    check_ref_format::CheckRefFormatCommand, checkout::CheckoutCommand, cherry::CherryCommand,
    cherry_pick::CherryPickCommand, clean::CleanCommand, clone::CloneCommand,
    commit::CommitCommand, commit_tree::CommitTreeCommand, config::ConfigCommand,
    count_objects::CountObjectsCommand, describe::DescribeCommand, diff::DiffCommand,
    diff_files::DiffFilesCommand, diff_index::DiffIndexCommand, diff_tree::DiffTreeCommand,
    fetch::FetchCommand, for_each_ref::ForEachRefCommand, format_patch::FormatPatchCommand,
    fsck::FsckCommand, gc::GcCommand, grep::GrepCommand, hash_object::HashObjectCommand,
    init::InitCommand, interpret_trailers::InterpretTrailersCommand, log::LogCommand,
    ls_files::LsFilesCommand, ls_remote::LsRemoteCommand, ls_tree::LsTreeCommand,
    maintenance::MaintenanceCommand, merge::MergeCommand, merge_base::MergeBaseCommand,
    merge_file::MergeFileCommand, merge_tree::MergeTreeCommand, mktree::MkTreeCommand,
    mv::MvCommand, name_rev::NameRevCommand, notes::NotesCommand, pull::PullCommand,
    push::PushCommand, range_diff::RangeDiffCommand, read_tree::ReadTreeCommand,
    rebase::RebaseCommand, reflog::ReflogCommand, remote::RemoteCommand, rerere::RerereCommand,
    reset::ResetCommand, restore::RestoreCommand, rev_list::RevListCommand,
    rev_parse::RevParseCommand, revert::RevertCommand, rm::RmCommand, shortlog::ShortlogCommand,
    show::ShowCommand, show_ref::ShowRefCommand, sparse_checkout::SparseCheckoutCommand,
    stash::StashCommand, status::StatusCommand, submodule::SubmoduleCommand, switch::SwitchCommand,
    symbolic_ref::SymbolicRefCommand, tag::TagCommand, update_index::UpdateIndexCommand,
    update_ref::UpdateRefCommand, var::VarCommand, verify_commit::VerifyCommitCommand,
    verify_tag::VerifyTagCommand, version::VersionCommand, worktree::WorktreeCommand,
    write_tree::WriteTreeCommand,
};
pub use defaults::CommandDefaults;
pub use env::EnvironmentBase;
pub use error::{Error, Result};
pub use failure::GitFailureKind;
pub use git_binary::GitVersion;
pub use repo::{PinnedLocation, Repository};
pub use runner::{GitRunner, Invocation, ProcessRunner, SharedRunner};
