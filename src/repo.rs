//! High-level handle for operating on a git repository.
//!
//! A [`Repository`] is a cheap, cloneable reference to a working tree or bare repository path.
//! It is the entry point for most users: construct one via
//! [`Repository::open`], [`Repository::init`], or [`Repository::clone`], then
//! call the accessor methods ([`Repository::add`], [`Repository::commit`],
//! [`Repository::log`], ...) to build commands pre-scoped to this repo.
//!
//! ```no_run
//! use git_spawn::{GitCommand, Repository};
//!
//! # async fn example() -> git_spawn::Result<()> {
//! // Create a fresh repo and commit a file into it.
//! let repo = Repository::init("/tmp/demo").await?;
//! std::fs::write(repo.path().join("hello.txt"), "hi")?;
//! repo.add().path("hello.txt").execute().await?;
//! repo.commit().message("first").execute().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Cloning an existing repo
//!
//! ```no_run
//! # use git_spawn::Repository;
//! # async fn example() -> git_spawn::Result<()> {
//! let repo = Repository::clone(
//!     "https://github.com/octocat/Hello-World.git",
//!     "/tmp/hello-world",
//! ).await?;
//! assert!(repo.git_dir().exists());
//! # Ok(())
//! # }
//! ```

use crate::command::{
    GitCommand, add::AddCommand, am::AmCommand, apply::ApplyCommand, archive::ArchiveCommand,
    bisect::BisectCommand, blame::BlameCommand, branch::BranchCommand, bundle::BundleCommand,
    cat_file::CatFileCommand, check_attr::CheckAttrCommand, check_ignore::CheckIgnoreCommand,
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
    verify_tag::VerifyTagCommand, worktree::WorktreeCommand, write_tree::WriteTreeCommand,
};
use crate::defaults::CommandDefaults;
use crate::error::{Error, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Cheap structural check for whether `path` is itself a git directory,
/// as opposed to a working tree that contains one at `path/.git`. This is
/// what a bare repository (`git clone --bare`, or the `.git` directory of
/// a normal repository) looks like on disk.
fn looks_like_git_dir(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

/// Resolved locations a pinned [`Repository`] passes to every command.
///
/// Obtain one from [`Repository::pin`] or [`Repository::open_pinned`], record
/// it, and rebuild the handle later with [`Repository::from_pinned`] without
/// trusting the working tree's `.git` file again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct PinnedLocation {
    /// Absolute git directory. For a linked worktree this is its private
    /// `.git/worktrees/<name>` directory.
    pub git_dir: PathBuf,
    /// Absolute common directory shared by every working tree.
    pub common_dir: PathBuf,
    /// Absolute top of the working tree, or `None` for a bare repository.
    pub work_tree: Option<PathBuf>,
}

impl PinnedLocation {
    /// Build a location from paths recorded earlier.
    #[must_use]
    pub fn new(
        git_dir: impl Into<PathBuf>,
        common_dir: impl Into<PathBuf>,
        work_tree: Option<PathBuf>,
    ) -> Self {
        Self {
            git_dir: git_dir.into(),
            common_dir: common_dir.into(),
            work_tree,
        }
    }

    /// Ordered global arguments that pin a command to this location.
    fn global_args(&self) -> Vec<OsString> {
        let mut args = vec![
            OsString::from("--git-dir"),
            self.git_dir.clone().into_os_string(),
        ];
        if let Some(work_tree) = &self.work_tree {
            args.push(OsString::from("--work-tree"));
            args.push(work_tree.clone().into_os_string());
        }
        args
    }
}

/// A handle to a git working tree or bare repository.
///
/// Construction does not spawn `git`. [`Repository::open`] only verifies that
/// a `.git` directory (or file, for worktrees/submodules) exists at the
/// path, or that the path itself looks like a git directory (a bare
/// repository).
///
/// # Untrusted working trees
///
/// An unpinned handle runs every command with the working tree as its
/// current directory, and Git follows whatever the working tree's `.git`
/// file (or a nested `.git` below it) points at. When another process can
/// edit the working tree, that file can be rewritten to point at a
/// different repository whose config runs commands. [`Repository::open`] is
/// a structural check and does not defend against this.
///
/// A *pinned* handle ([`Repository::open_pinned`], [`Repository::pin`],
/// [`Repository::from_pinned`]) resolves the git directory once and passes
/// `--git-dir` and `--work-tree` explicitly to every command it builds, so
/// later changes to `.git` files are ignored.
///
/// A repository can carry [`CommandDefaults`]: Git-global arguments and
/// environment updates that every command built from it inherits. See
/// [`Repository::with_defaults`].
#[derive(Debug, Clone)]
pub struct Repository {
    path: PathBuf,
    defaults: CommandDefaults,
    pinned: Option<PinnedLocation>,
}

impl Repository {
    /// Open an existing repository at `path` without running `git`.
    ///
    /// Accepts a normal working tree (`path/.git` exists) as well as a bare
    /// repository, where `path` itself is the git directory.
    ///
    /// Returns [`Error::NotARepository`] if neither looks like a git
    /// directory.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if !path.join(".git").exists() && !looks_like_git_dir(&path) {
            return Err(Error::not_a_repository(path.display().to_string()));
        }
        Ok(Self::new_unchecked(path))
    }

    /// Construct a [`Repository`] for `path` without checking that it exists.
    ///
    /// Use this when you are about to run `init` or `clone` into the path.
    #[must_use]
    pub fn new_unchecked(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            defaults: CommandDefaults::default(),
            pinned: None,
        }
    }

    /// Open the repository at `path` and pin it to its resolved git
    /// directory. Equivalent to [`Repository::open`] followed by
    /// [`Repository::pin`].
    pub async fn open_pinned(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open(path)?.pin().await
    }

    /// Resolve this handle's git directory, common directory and working
    /// tree once, and return a handle pinned to them.
    ///
    /// Runs `git rev-parse` in this handle's path, with its defaults, and
    /// trusts the `.git` file as it is now. Every command built from the
    /// returned handle passes `--git-dir` (and `--work-tree`, unless the
    /// repository is bare) explicitly. The returned handle's
    /// [`path`](Self::path) is the resolved working tree top, or the git
    /// directory for a bare repository.
    ///
    /// Resolving an already pinned handle re-resolves through the pinned
    /// locations, which returns the same locations.
    ///
    /// Requires Git 2.31 or later for `--path-format=absolute`.
    pub async fn pin(&self) -> Result<Self> {
        let mut command = self.rev_parse();
        command
            .get_executor()
            .check_git_version(Some(crate::GitVersion::new(2, 31, 0)))
            .await?;
        let output = command
            .args([
                "--is-bare-repository",
                "--is-inside-work-tree",
                "--absolute-git-dir",
                "--path-format=absolute",
                "--git-common-dir",
            ])
            .execute_raw()
            .await?;
        let lines = output_lines(&output.stdout);
        let [is_bare, inside_work_tree, git_dir, common_dir] = lines.as_slice() else {
            return Err(Error::parse_error(format!(
                "expected 4 lines from rev-parse, got {}",
                lines.len()
            )));
        };
        let is_bare = is_bare.to_str() == Some("true");
        let inside_work_tree = inside_work_tree.to_str() == Some("true");
        let git_dir = PathBuf::from(git_dir);
        let common_dir = PathBuf::from(common_dir);

        let work_tree = if !is_bare && inside_work_tree {
            let output = self
                .rev_parse()
                .arg("--show-toplevel")
                .execute_raw()
                .await?;
            let lines = output_lines(&output.stdout);
            let [top] = lines.as_slice() else {
                return Err(Error::parse_error(
                    "expected 1 line from rev-parse --show-toplevel",
                ));
            };
            Some(PathBuf::from(top))
        } else {
            None
        };

        Ok(
            Self::from_pinned(PinnedLocation::new(git_dir, common_dir, work_tree))
                .with_defaults(self.defaults.clone()),
        )
    }

    /// Build a pinned handle from locations recorded earlier, without
    /// running `git` or reading any `.git` file.
    ///
    /// The handle's [`path`](Self::path) is the working tree, or the git
    /// directory for a bare repository.
    #[must_use]
    pub fn from_pinned(location: PinnedLocation) -> Self {
        let path = location
            .work_tree
            .clone()
            .unwrap_or_else(|| location.git_dir.clone());
        Self {
            pinned: Some(location),
            ..Self::new_unchecked(path)
        }
    }

    /// The pinned locations, or `None` for an unpinned handle.
    #[must_use]
    pub fn pinned(&self) -> Option<&PinnedLocation> {
        self.pinned.as_ref()
    }

    /// The resolved git directory of a pinned handle.
    #[must_use]
    pub fn resolved_git_dir(&self) -> Option<&Path> {
        self.pinned.as_ref().map(|p| p.git_dir.as_path())
    }

    /// The resolved common directory of a pinned handle.
    #[must_use]
    pub fn resolved_common_dir(&self) -> Option<&Path> {
        self.pinned.as_ref().map(|p| p.common_dir.as_path())
    }

    /// Replace the [`CommandDefaults`] that every command built from this
    /// handle inherits.
    ///
    /// Defaults are applied when a command is built, before any per-command
    /// [`global_arg`](GitCommand::global_arg), [`env`](GitCommand::env) or
    /// [`env_remove`](GitCommand::env_remove), so per-command values come
    /// later and take precedence. The high-level helpers
    /// ([`Repository::branches`], [`Repository::tags`], ...) use the same
    /// defaults.
    ///
    /// ```
    /// use git_spawn::{CommandDefaults, GitCommand, Repository};
    ///
    /// let repo = Repository::new_unchecked("/repo")
    ///     .with_defaults(CommandDefaults::new().config("core.fsmonitor", "false"));
    /// let status = repo.status();
    /// assert_eq!(status.get_executor().global_args, ["-c", "core.fsmonitor=false"]);
    /// ```
    #[must_use]
    pub fn with_defaults(mut self, defaults: CommandDefaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// The [`CommandDefaults`] applied to every command built from this
    /// handle.
    #[must_use]
    pub fn defaults(&self) -> &CommandDefaults {
        &self.defaults
    }

    /// Scope a command built elsewhere to this repository: set its working
    /// directory and apply this handle's [`CommandDefaults`].
    ///
    /// Every accessor on [`Repository`] uses this. Call it directly for a
    /// command constructed through its own constructor, such as
    /// [`SymbolicRefCommand::read`].
    ///
    /// For a pinned handle, `--git-dir` and `--work-tree` are inserted first,
    /// ahead of the defaults and any global arguments already on the command.
    pub fn scope_command<'c, C: GitCommand>(&self, command: &'c mut C) -> &'c mut C {
        command.current_dir(&self.path);
        command.with_defaults(&self.defaults);
        if let Some(pinned) = &self.pinned {
            command
                .get_executor_mut()
                .global_args
                .splice(0..0, pinned.global_args());
        }
        command
    }

    /// Working-tree or bare repository path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Path to the `.git` directory (or file) inside a working tree, or the
    /// repository path itself for a bare repository.
    ///
    /// This is a structural filesystem query. A linked worktree's `.git`
    /// file is returned without resolving it; use `rev-parse` to query Git's
    /// resolved repository directories. A pinned handle returns its resolved
    /// git directory.
    #[must_use]
    pub fn git_dir(&self) -> PathBuf {
        if let Some(pinned) = &self.pinned {
            return pinned.git_dir.clone();
        }
        let dotgit = self.path.join(".git");
        if !dotgit.exists() && looks_like_git_dir(&self.path) {
            self.path.clone()
        } else {
            dotgit
        }
    }

    /// Initialize a new repository at `path`.
    ///
    /// Equivalent to `git init <path>`. Returns the created [`Repository`].
    pub async fn init(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).map_err(Error::from)?;
            }
        }
        if !path.exists() {
            std::fs::create_dir_all(&path).map_err(Error::from)?;
        }
        InitCommand::in_directory(path).execute().await
    }

    /// Clone `url` into `path`.
    pub async fn clone(url: impl Into<String>, path: impl Into<PathBuf>) -> Result<Self> {
        let mut cmd = CloneCommand::new(url);
        cmd.directory(path);
        cmd.execute().await
    }

    /// Build an [`AddCommand`] scoped to this repository.
    #[must_use]
    pub fn add(&self) -> AddCommand {
        self.scoped(AddCommand::new())
    }

    /// Build a [`CommitCommand`] scoped to this repository.
    #[must_use]
    pub fn commit(&self) -> CommitCommand {
        self.scoped(CommitCommand::new())
    }

    /// Build a [`StatusCommand`] scoped to this repository.
    #[must_use]
    pub fn status(&self) -> StatusCommand {
        self.scoped(StatusCommand::new())
    }

    /// Build a [`LogCommand`] scoped to this repository.
    #[must_use]
    pub fn log(&self) -> LogCommand {
        self.scoped(LogCommand::new())
    }

    /// Build a [`DiffCommand`] scoped to this repository.
    #[must_use]
    pub fn diff(&self) -> DiffCommand {
        self.scoped(DiffCommand::new())
    }

    /// Build a [`ShowCommand`] scoped to this repository.
    #[must_use]
    pub fn show(&self) -> ShowCommand {
        self.scoped(ShowCommand::new())
    }

    /// Build a [`BranchCommand`] scoped to this repository.
    #[must_use]
    pub fn branch(&self) -> BranchCommand {
        self.scoped(BranchCommand::new())
    }

    /// Build a [`CheckoutCommand`] scoped to this repository.
    #[must_use]
    pub fn checkout(&self) -> CheckoutCommand {
        self.scoped(CheckoutCommand::new())
    }

    /// Build a [`SwitchCommand`] scoped to this repository.
    #[must_use]
    pub fn switch(&self) -> SwitchCommand {
        self.scoped(SwitchCommand::new())
    }

    /// Build a [`MergeCommand`] scoped to this repository.
    #[must_use]
    pub fn merge(&self) -> MergeCommand {
        self.scoped(MergeCommand::new())
    }

    /// Build a [`RebaseCommand`] scoped to this repository.
    #[must_use]
    pub fn rebase(&self) -> RebaseCommand {
        self.scoped(RebaseCommand::new())
    }

    /// Build a [`PullCommand`] scoped to this repository.
    #[must_use]
    pub fn pull(&self) -> PullCommand {
        self.scoped(PullCommand::new())
    }

    /// Build a [`PushCommand`] scoped to this repository.
    #[must_use]
    pub fn push(&self) -> PushCommand {
        self.scoped(PushCommand::new())
    }

    /// Build a [`FetchCommand`] scoped to this repository.
    #[must_use]
    pub fn fetch(&self) -> FetchCommand {
        self.scoped(FetchCommand::new())
    }

    /// Build a [`RemoteCommand`] scoped to this repository.
    #[must_use]
    pub fn remote(&self, action: RemoteCommand) -> RemoteCommand {
        self.scoped(action)
    }

    /// Build a [`TagCommand`] scoped to this repository.
    #[must_use]
    pub fn tag(&self) -> TagCommand {
        self.scoped(TagCommand::new())
    }

    /// Build a [`NotesCommand`] scoped to this repository.
    ///
    /// Construct `action` with [`NotesCommand::add`], [`NotesCommand::append`],
    /// [`NotesCommand::copy`], [`NotesCommand::show`], [`NotesCommand::list`],
    /// [`NotesCommand::remove`], or [`NotesCommand::prune`].
    #[must_use]
    pub fn notes(&self, action: NotesCommand) -> NotesCommand {
        self.scoped(action)
    }

    /// Build a [`StashCommand`] scoped to this repository.
    #[must_use]
    pub fn stash(&self, action: StashCommand) -> StashCommand {
        self.scoped(action)
    }

    /// Build a [`ResetCommand`] scoped to this repository.
    #[must_use]
    pub fn reset(&self) -> ResetCommand {
        self.scoped(ResetCommand::new())
    }

    /// Build a [`RestoreCommand`] scoped to this repository.
    #[must_use]
    pub fn restore(&self) -> RestoreCommand {
        self.scoped(RestoreCommand::new())
    }

    /// Build an [`RmCommand`] scoped to this repository.
    #[must_use]
    pub fn rm(&self) -> RmCommand {
        self.scoped(RmCommand::new())
    }

    /// Build an [`MvCommand`] scoped to this repository.
    pub fn mv(&self, src: impl Into<String>, dst: impl Into<String>) -> MvCommand {
        self.scoped(MvCommand::new(src, dst))
    }

    /// Build a [`CherryPickCommand`] scoped to this repository.
    #[must_use]
    pub fn cherry_pick(&self) -> CherryPickCommand {
        self.scoped(CherryPickCommand::new())
    }

    /// Build a [`GrepCommand`] scoped to this repository with the given pattern.
    pub fn grep(&self, pattern: impl Into<String>) -> GrepCommand {
        self.scoped(GrepCommand::new(pattern))
    }

    /// Build a [`ConfigCommand`] scoped to this repository.
    #[must_use]
    pub fn config(&self, action: ConfigCommand) -> ConfigCommand {
        self.scoped(action)
    }

    /// Build a [`ReflogCommand`] scoped to this repository.
    #[must_use]
    pub fn reflog(&self, action: ReflogCommand) -> ReflogCommand {
        self.scoped(action)
    }

    /// Build a [`WorktreeCommand`] scoped to this repository.
    #[must_use]
    pub fn worktree(&self, action: WorktreeCommand) -> WorktreeCommand {
        self.scoped(action)
    }

    /// Build a [`SubmoduleCommand`] scoped to this repository.
    #[must_use]
    pub fn submodule(&self, action: SubmoduleCommand) -> SubmoduleCommand {
        self.scoped(action)
    }

    /// Build a [`BisectCommand`] scoped to this repository.
    #[must_use]
    pub fn bisect(&self, action: BisectCommand) -> BisectCommand {
        self.scoped(action)
    }

    /// Build a [`RevParseCommand`] scoped to this repository.
    #[must_use]
    pub fn rev_parse(&self) -> RevParseCommand {
        self.scoped(RevParseCommand::new())
    }

    /// Build a [`DescribeCommand`] scoped to this repository.
    #[must_use]
    pub fn describe(&self) -> DescribeCommand {
        self.scoped(DescribeCommand::new())
    }

    /// Build an [`LsFilesCommand`] scoped to this repository.
    #[must_use]
    pub fn ls_files(&self) -> LsFilesCommand {
        self.scoped(LsFilesCommand::new())
    }

    /// Build an [`LsTreeCommand`] for `tree`, scoped to this repository.
    pub fn ls_tree(&self, tree: impl Into<String>) -> LsTreeCommand {
        self.scoped(LsTreeCommand::new(tree))
    }

    /// Build a [`ShowRefCommand`] scoped to this repository.
    #[must_use]
    pub fn show_ref(&self) -> ShowRefCommand {
        self.scoped(ShowRefCommand::new())
    }

    /// Build a [`SymbolicRefCommand`] scoped to this repository.
    ///
    /// Construct `action` with [`SymbolicRefCommand::read`],
    /// [`SymbolicRefCommand::set`], or [`SymbolicRefCommand::delete`].
    #[must_use]
    pub fn symbolic_ref(&self, action: SymbolicRefCommand) -> SymbolicRefCommand {
        self.scoped(action)
    }

    /// Build a [`CatFileCommand`] scoped to this repository.
    ///
    /// Construct `action` with [`CatFileCommand::pretty_print`],
    /// [`CatFileCommand::object_type`], [`CatFileCommand::size`], or
    /// [`CatFileCommand::exists`]. Use [`CatFileCommand::type_checked`] to
    /// require a particular object type while reading its contents.
    #[must_use]
    pub fn cat_file(&self, action: CatFileCommand) -> CatFileCommand {
        self.scoped(action)
    }

    /// Build a [`HashObjectCommand`] scoped to this repository.
    #[must_use]
    pub fn hash_object(&self) -> HashObjectCommand {
        self.scoped(HashObjectCommand::new())
    }

    /// Build a [`ForEachRefCommand`] scoped to this repository.
    #[must_use]
    pub fn for_each_ref(&self) -> ForEachRefCommand {
        self.scoped(ForEachRefCommand::new())
    }

    /// Build an [`UpdateRefCommand`] scoped to this repository.
    #[must_use]
    pub fn update_ref(&self) -> UpdateRefCommand {
        self.scoped(UpdateRefCommand::new())
    }

    /// Build an [`AmCommand`] scoped to this repository.
    #[must_use]
    pub fn am(&self) -> AmCommand {
        self.scoped(AmCommand::new())
    }

    /// Build an [`ApplyCommand`] scoped to this repository.
    #[must_use]
    pub fn apply(&self) -> ApplyCommand {
        self.scoped(ApplyCommand::new())
    }

    /// Build a [`CheckAttrCommand`] scoped to this repository.
    #[must_use]
    pub fn check_attr(&self) -> CheckAttrCommand {
        self.scoped(CheckAttrCommand::new())
    }

    /// Build a [`CheckIgnoreCommand`] scoped to this repository.
    #[must_use]
    pub fn check_ignore(&self) -> CheckIgnoreCommand {
        self.scoped(CheckIgnoreCommand::new())
    }

    /// Build an [`ArchiveCommand`] for `tree_ish`, scoped to this repository.
    pub fn archive(&self, tree_ish: impl Into<String>) -> ArchiveCommand {
        self.scoped(ArchiveCommand::new(tree_ish))
    }

    /// Build a [`BlameCommand`] scoped to this repository.
    #[must_use]
    pub fn blame(&self) -> BlameCommand {
        self.scoped(BlameCommand::new())
    }

    /// Scope a [`BundleCommand`] action to this repository.
    #[must_use]
    pub fn bundle(&self, action: BundleCommand) -> BundleCommand {
        self.scoped(action)
    }

    /// Build a [`CherryCommand`] scoped to this repository.
    #[must_use]
    pub fn cherry(&self) -> CherryCommand {
        self.scoped(CherryCommand::new())
    }

    /// Build a [`CleanCommand`] scoped to this repository.
    #[must_use]
    pub fn clean(&self) -> CleanCommand {
        self.scoped(CleanCommand::new())
    }

    /// Build a [`CountObjectsCommand`] scoped to this repository.
    #[must_use]
    pub fn count_objects(&self) -> CountObjectsCommand {
        self.scoped(CountObjectsCommand::new())
    }

    /// Build a [`FormatPatchCommand`] scoped to this repository.
    #[must_use]
    pub fn format_patch(&self) -> FormatPatchCommand {
        self.scoped(FormatPatchCommand::new())
    }

    /// Build an [`FsckCommand`] scoped to this repository.
    #[must_use]
    pub fn fsck(&self) -> FsckCommand {
        self.scoped(FsckCommand::new())
    }

    /// Build a [`GcCommand`] scoped to this repository.
    #[must_use]
    pub fn gc(&self) -> GcCommand {
        self.scoped(GcCommand::new())
    }

    /// Build an [`InterpretTrailersCommand`] scoped to this repository.
    #[must_use]
    pub fn interpret_trailers(&self) -> InterpretTrailersCommand {
        self.scoped(InterpretTrailersCommand::new())
    }

    /// Build an [`LsRemoteCommand`] scoped to this repository.
    ///
    /// The default command reads the current branch's configured remote. Use
    /// [`LsRemoteCommand::remote`] directly for a standalone URL or path.
    #[must_use]
    pub fn ls_remote(&self) -> LsRemoteCommand {
        self.scoped(LsRemoteCommand::new())
    }

    /// Scope a [`CheckRefFormatCommand`] to this repository.
    ///
    /// Full ref-name validation is standalone, but branch mode can expand
    /// reflog syntax such as `@{-1}` against the scoped repository.
    #[must_use]
    pub fn check_ref_format(&self, command: CheckRefFormatCommand) -> CheckRefFormatCommand {
        self.scoped(command)
    }

    /// Scope a [`MaintenanceCommand`] action to this repository.
    #[must_use]
    pub fn maintenance(&self, action: MaintenanceCommand) -> MaintenanceCommand {
        self.scoped(action)
    }

    /// Build a [`MergeBaseCommand`] scoped to this repository.
    #[must_use]
    pub fn merge_base(&self) -> MergeBaseCommand {
        self.scoped(MergeBaseCommand::new())
    }

    /// Build a [`NameRevCommand`] scoped to this repository.
    #[must_use]
    pub fn name_rev(&self) -> NameRevCommand {
        self.scoped(NameRevCommand::new())
    }

    /// Build a [`RangeDiffCommand`] scoped to this repository.
    #[must_use]
    pub fn range_diff(&self) -> RangeDiffCommand {
        self.scoped(RangeDiffCommand::new())
    }

    /// Scope a [`RerereCommand`] action to this repository.
    #[must_use]
    pub fn rerere(&self, action: RerereCommand) -> RerereCommand {
        self.scoped(action)
    }

    /// Build a [`RevertCommand`] scoped to this repository.
    #[must_use]
    pub fn revert(&self) -> RevertCommand {
        self.scoped(RevertCommand::new())
    }

    /// Build a [`ShortlogCommand`] scoped to this repository.
    #[must_use]
    pub fn shortlog(&self) -> ShortlogCommand {
        self.scoped(ShortlogCommand::new())
    }

    /// Scope a [`SparseCheckoutCommand`] action to this repository.
    #[must_use]
    pub fn sparse_checkout(&self, action: SparseCheckoutCommand) -> SparseCheckoutCommand {
        self.scoped(action)
    }

    /// Scope a [`VarCommand`] action to this repository.
    #[must_use]
    pub fn var(&self, action: VarCommand) -> VarCommand {
        self.scoped(action)
    }

    /// Build a [`VerifyCommitCommand`] scoped to this repository.
    #[must_use]
    pub fn verify_commit(&self) -> VerifyCommitCommand {
        self.scoped(VerifyCommitCommand::new())
    }

    /// Build a [`VerifyTagCommand`] scoped to this repository.
    #[must_use]
    pub fn verify_tag(&self) -> VerifyTagCommand {
        self.scoped(VerifyTagCommand::new())
    }

    /// Build a [`RevListCommand`] scoped to this repository.
    #[must_use]
    pub fn rev_list(&self) -> RevListCommand {
        self.scoped(RevListCommand::new())
    }
    /// Build a [`CommitTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn commit_tree(&self) -> CommitTreeCommand {
        self.scoped(CommitTreeCommand::new())
    }
    /// Build a [`WriteTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn write_tree(&self) -> WriteTreeCommand {
        self.scoped(WriteTreeCommand::new())
    }
    /// Build a [`ReadTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn read_tree(&self) -> ReadTreeCommand {
        self.scoped(ReadTreeCommand::new())
    }
    /// Build an [`UpdateIndexCommand`] scoped to this repository.
    #[must_use]
    pub fn update_index(&self) -> UpdateIndexCommand {
        self.scoped(UpdateIndexCommand::new())
    }
    /// Build an [`MkTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn mktree(&self) -> MkTreeCommand {
        self.scoped(MkTreeCommand::new())
    }
    /// Build a [`MergeTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn merge_tree(&self) -> MergeTreeCommand {
        self.scoped(MergeTreeCommand::new())
    }
    /// Build a [`MergeFileCommand`] scoped to this repository.
    #[must_use]
    pub fn merge_file(&self) -> MergeFileCommand {
        self.scoped(MergeFileCommand::new())
    }
    /// Build a [`DiffTreeCommand`] scoped to this repository.
    #[must_use]
    pub fn diff_tree(&self) -> DiffTreeCommand {
        self.scoped(DiffTreeCommand::new())
    }
    /// Build a [`DiffIndexCommand`] scoped to this repository.
    #[must_use]
    pub fn diff_index(&self) -> DiffIndexCommand {
        self.scoped(DiffIndexCommand::new())
    }
    /// Build a [`DiffFilesCommand`] scoped to this repository.
    #[must_use]
    pub fn diff_files(&self) -> DiffFilesCommand {
        self.scoped(DiffFilesCommand::new())
    }

    /// Resolve a name to an object id, or `None` when it does not resolve.
    ///
    /// Shorthand for [`RevParseCommand::resolve`]; exit 1 is absence, every
    /// other failure is an `Err`.
    pub async fn resolve(&self, name: impl Into<String>) -> Result<Option<String>> {
        self.rev_parse().resolve(name).await
    }

    /// Return whether the local branch `refs/heads/<name>` exists.
    ///
    /// Shorthand for [`ShowRefCommand::execute_exists`]; exit 1 is absence,
    /// every other failure is an `Err`.
    pub async fn branch_exists(&self, name: &str) -> Result<bool> {
        self.ref_exists(format!("refs/heads/{name}")).await
    }

    /// Return whether the tag `refs/tags/<name>` exists.
    ///
    /// Shorthand for [`ShowRefCommand::execute_exists`]; exit 1 is absence,
    /// every other failure is an `Err`.
    pub async fn tag_exists(&self, name: &str) -> Result<bool> {
        self.ref_exists(format!("refs/tags/{name}")).await
    }

    /// Return whether the full ref name (`refs/...`) exists.
    ///
    /// Shorthand for [`ShowRefCommand::execute_exists`]; exit 1 is absence,
    /// every other failure is an `Err`.
    pub async fn ref_exists(&self, full_name: impl Into<String>) -> Result<bool> {
        let mut command = self.show_ref();
        command.pattern(full_name);
        command.execute_exists().await
    }

    /// The fetch URL of a remote (with `insteadOf` rewrites applied), or
    /// `None` when no remote has that name.
    ///
    /// Shorthand for [`RemoteCommand::execute_url`]; exit 2 is absence, every
    /// other failure is an `Err`.
    pub async fn remote_url(&self, name: impl Into<String>) -> Result<Option<String>> {
        self.remote(RemoteCommand::get_url(name))
            .execute_url()
            .await
    }

    /// Return whether `ancestor` is an ancestor of (or equal to) `descendant`.
    ///
    /// Shorthand for [`MergeBaseCommand::execute_is_ancestor`]; exit 1 is
    /// "no", every other failure (such as an unknown revision, exit 128) is an
    /// `Err`.
    pub async fn is_ancestor(
        &self,
        ancestor: impl Into<String>,
        descendant: impl Into<String>,
    ) -> Result<bool> {
        let mut command = self.merge_base();
        command.is_ancestor().commit(ancestor).commit(descendant);
        command.execute_is_ancestor().await
    }

    fn scoped<C: GitCommand>(&self, mut command: C) -> C {
        self.scope_command(&mut command);
        command
    }
}

/// Split stdout into lines as OS strings, without a lossy UTF-8 conversion
/// on Unix.
fn output_lines(stdout: &[u8]) -> Vec<OsString> {
    stdout
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(bytes_to_os_string)
        .collect()
}

#[cfg(unix)]
fn bytes_to_os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).to_owned()
}

#[cfg(not(unix))]
fn bytes_to_os_string(bytes: &[u8]) -> OsString {
    // Git for Windows prints paths as UTF-8.
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_missing_repo_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let err = Repository::open(tmp.path()).unwrap_err();
        assert!(matches!(err, Error::NotARepository { .. }));
    }

    #[test]
    fn open_accepts_bare_repository() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir(tmp.path().join("objects")).unwrap();
        std::fs::create_dir(tmp.path().join("refs")).unwrap();

        let repo = Repository::open(tmp.path()).unwrap();
        assert_eq!(repo.path(), tmp.path());
    }

    #[test]
    fn open_rejects_directory_missing_git_structure() {
        let tmp = tempfile::tempdir().unwrap();
        // Only some of the bare-repo markers present: still not a repository.
        std::fs::write(tmp.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let err = Repository::open(tmp.path()).unwrap_err();
        assert!(matches!(err, Error::NotARepository { .. }));
    }

    #[test]
    fn new_unchecked_does_not_check() {
        let repo = Repository::new_unchecked("/definitely/not/here");
        assert_eq!(repo.path(), Path::new("/definitely/not/here"));
    }

    #[test]
    fn defaults_are_inherited_by_every_built_command_before_per_command_values() {
        use std::ffi::OsString;

        let repo = Repository::new_unchecked("/tmp/some-repo").with_defaults(
            CommandDefaults::new()
                .config("core.fsmonitor", "false")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env_remove("GIT_DIR"),
        );
        let os = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        let default_env = vec![
            (
                OsString::from("GIT_TERMINAL_PROMPT"),
                Some(OsString::from("0")),
            ),
            (OsString::from("GIT_DIR"), None),
        ];

        let status = repo.status();
        assert_eq!(
            status.get_executor().global_args,
            os(&["-c", "core.fsmonitor=false"])
        );
        assert_eq!(status.get_executor().env, default_env);
        assert_eq!(
            status.get_executor().cwd,
            Some(PathBuf::from("/tmp/some-repo"))
        );

        let worktree = repo.worktree(WorktreeCommand::list());
        assert_eq!(
            worktree.get_executor().global_args,
            os(&["-c", "core.fsmonitor=false"])
        );
        assert_eq!(worktree.get_executor().env, default_env);

        let mut commit = repo.commit();
        commit
            .global_args(["-c", "core.fsmonitor=true"])
            .env("GIT_TERMINAL_PROMPT", "1");
        assert_eq!(
            commit.get_executor().global_args,
            os(&["-c", "core.fsmonitor=false", "-c", "core.fsmonitor=true"])
        );
        let mut want_env = default_env.clone();
        want_env.push((
            OsString::from("GIT_TERMINAL_PROMPT"),
            Some(OsString::from("1")),
        ));
        assert_eq!(commit.get_executor().env, want_env);

        let mut sym = SymbolicRefCommand::read("HEAD");
        sym.env("LATE", "1");
        repo.scope_command(&mut sym);
        assert_eq!(
            sym.get_executor().global_args,
            os(&["-c", "core.fsmonitor=false"])
        );
        assert_eq!(sym.get_executor().env.last().unwrap().0, "LATE");
    }

    #[test]
    fn repository_without_defaults_adds_nothing() {
        let repo = Repository::new_unchecked("/tmp/some-repo");
        assert!(repo.defaults().is_empty());
        let status = repo.status();
        assert!(status.get_executor().global_args.is_empty());
        assert!(status.get_executor().env.is_empty());
    }

    #[test]
    fn object_and_ref_accessors_scope_current_dir() {
        let repo = Repository::new_unchecked("/tmp/some-repo");
        let want = Some(PathBuf::from("/tmp/some-repo"));

        let cat = repo.cat_file(CatFileCommand::pretty_print("HEAD"));
        assert_eq!(cat.get_executor().cwd, want);
        assert_eq!(cat.build_command_args(), vec!["cat-file", "-p", "HEAD"]);

        let hash = repo.hash_object();
        assert_eq!(hash.get_executor().cwd, want);

        let each = repo.for_each_ref();
        assert_eq!(each.get_executor().cwd, want);

        let update = repo.update_ref();
        assert_eq!(update.get_executor().cwd, want);
    }

    #[test]
    fn added_repository_accessors_scope_current_dir_and_build_expected_argv() {
        let repo = Repository::new_unchecked("/tmp/some-repo");
        let want = Some(PathBuf::from("/tmp/some-repo"));

        macro_rules! assert_scoped {
            ($command:expr, [$($arg:expr),* $(,)?]) => {{
                let command = $command;
                assert_eq!(command.get_executor().cwd, want);
                assert_eq!(command.build_command_args(), vec![$($arg),*]);
            }};
        }

        assert_scoped!(repo.am(), ["am"]);
        assert_scoped!(repo.apply(), ["apply"]);
        assert_scoped!(repo.check_attr(), ["check-attr"]);
        assert_scoped!(repo.check_ignore(), ["check-ignore"]);
        assert_scoped!(repo.archive("HEAD"), ["archive", "HEAD"]);
        assert_scoped!(repo.blame(), ["blame"]);
        assert_scoped!(
            repo.bundle(BundleCommand::create("repo.bundle")),
            ["bundle", "create", "repo.bundle"]
        );
        assert_scoped!(repo.cherry(), ["cherry"]);
        assert_scoped!(repo.clean(), ["clean"]);
        assert_scoped!(repo.count_objects(), ["count-objects"]);
        assert_scoped!(repo.format_patch(), ["format-patch"]);
        assert_scoped!(repo.fsck(), ["fsck"]);
        assert_scoped!(repo.gc(), ["gc"]);
        assert_scoped!(repo.interpret_trailers(), ["interpret-trailers"]);
        assert_scoped!(repo.ls_remote(), ["ls-remote"]);
        assert_scoped!(
            repo.check_ref_format(CheckRefFormatCommand::branch("@{-1}")),
            ["check-ref-format", "--branch", "@{-1}"]
        );
        assert_scoped!(
            repo.maintenance(MaintenanceCommand::run()),
            ["maintenance", "run"]
        );
        assert_scoped!(repo.merge_base(), ["merge-base"]);
        assert_scoped!(repo.name_rev(), ["name-rev"]);
        assert_scoped!(repo.range_diff(), ["range-diff"]);
        assert_scoped!(repo.rerere(RerereCommand::status()), ["rerere", "status"]);
        assert_scoped!(repo.revert(), ["revert"]);
        assert_scoped!(repo.shortlog(), ["shortlog"]);
        assert_scoped!(
            repo.sparse_checkout(SparseCheckoutCommand::list()),
            ["sparse-checkout", "list"]
        );
        assert_scoped!(
            repo.var(VarCommand::get("GIT_EDITOR")),
            ["var", "GIT_EDITOR"]
        );
        assert_scoped!(repo.verify_commit(), ["verify-commit"]);
        assert_scoped!(repo.verify_tag(), ["verify-tag"]);
    }
}
