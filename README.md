# git-spawn

[![Crates.io](https://img.shields.io/crates/v/git-spawn.svg)](https://crates.io/crates/git-spawn)
[![Docs.rs](https://docs.rs/git-spawn/badge.svg)](https://docs.rs/git-spawn)
[![CI](https://github.com/joshrotenberg/git-spawn/actions/workflows/ci.yml/badge.svg)](https://github.com/joshrotenberg/git-spawn/actions/workflows/ci.yml)
[![License](https://img.shields.io/crates/l/git-spawn.svg)](#license)

An async Rust wrapper around the `git` CLI. Each git subcommand is a
builder-style struct; `.execute().await` spawns `git` as a subprocess and
returns command-specific output (usually captured stdout/stderr, with typed
results where Git exposes a suitably stable shape).

```rust
use git_spawn::{GitCommand, Repository};

#[tokio::main]
async fn main() -> git_spawn::Result<()> {
    let repo = Repository::open("/path/to/repo")?;

    repo.add().all().execute().await?;
    repo.commit().message("snapshot").execute().await?;
    repo.push().remote("origin").refspec("main").execute().await?;

    Ok(())
}
```

## Install

```toml
[dependencies]
git-spawn = "0.4"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

MSRV: **1.85** (Rust 2024 edition).

`git` must be installed and available on `PATH` at runtime. The crate supports
Unix and Windows. On Unix, a timed-out command's process group is terminated;
on other platforms only the direct child can be terminated portably. Hook
enable/disable helpers manipulate Unix executable bits and become existence
checks/no-ops, as documented, on platforms without those bits.

## Command builders

The crate currently wraps the following Git commands. Each name maps to a
builder in `git_spawn::command` (for example, `range-diff` maps to
`RangeDiffCommand`). Repository-dependent commands also have a pre-scoped
`Repository` accessor; standalone and hybrid cases are explained below.

| | Commands |
|-|-|
| A–C | `add`, `am`, `apply`, `archive`, `bisect`, `blame`, `branch`, `bundle`, `cat-file`, `check-attr`, `check-ignore`, `check-ref-format`, `checkout`, `cherry`, `cherry-pick`, `clean`, `clone`, `commit`, `commit-tree`, `config`, `count-objects` |
| D–L | `describe`, `diff`, `diff-files`, `diff-index`, `diff-tree`, `fetch`, `for-each-ref`, `format-patch`, `fsck`, `gc`, `grep`, `hash-object`, `init`, `interpret-trailers`, `log`, `ls-files`, `ls-remote`, `ls-tree` |
| M–R | `maintenance`, `merge`, `merge-base`, `merge-file`, `merge-tree`, `mktree`, `mv`, `name-rev`, `notes`, `pull`, `push`, `range-diff`, `read-tree`, `rebase`, `reflog`, `remote`, `rerere`, `reset`, `restore`, `rev-list`, `rev-parse`, `revert`, `rm` |
| S–W | `shortlog`, `show`, `show-ref`, `sparse-checkout`, `stash`, `status`, `submodule`, `switch`, `symbolic-ref`, `tag`, `update-index`, `update-ref`, `var`, `verify-commit`, `verify-tag`, `version`, `worktree`, `write-tree` |

Every builder has escape hatches (`.global_arg`, `.global_args`, `.arg`,
`.args`, `.flag`, and `.option`) so newly added or uncommon Git flags remain
reachable before the typed API exposes them.

## Choosing a git library for Rust

Three realistic options; pick by what you're building, not which is "best."

| Project       | What it is                                            | Needs `git` installed | Async-native | Honors local `git` config, hooks, credential helpers |
|---------------|-------------------------------------------------------|:---------------------:|:------------:|:----------------------------------------------------:|
| `git-spawn` | Async subprocess wrapper around the `git` CLI         |          yes          |     yes      |                         yes                          |
| `git2`        | Rust bindings to [libgit2](https://libgit2.org) (C)   |          no           |      no      |                       partial                        |
| `gix`         | Pure-Rust ([gitoxide](https://github.com/GitoxideLabs/gitoxide)) |          no           |     some     |                       partial                        |

- **`git-spawn`** -- automating workflows a human would script in bash (commit,
  push, rebase, cherry-pick, tagging) where behavior must match the user's real
  `git`: their `~/.gitconfig`, hooks, and credential helpers, run concurrently
  under `tokio`. Any flag the typed API hasn't surfaced is reachable via the
  escape hatches. Cost: a `git` binary on `PATH`, process-spawn overhead per
  call, and output parsing (or the `parse` feature).
- **`git2`** -- in-process object access (trees, blobs, commits) without
  requiring users to have `git` installed. Cost: a C dependency, no first-class
  async, and you wire up hooks/credentials yourself.
- **`gix`** -- a pure-Rust stack (no C toolchain, easy cross-compilation) with
  high-throughput object access for tooling built on git's data model. Cost: a
  still-evolving API on some write/network paths; like `git2`, doesn't run your
  hooks or credential helpers.

Rule of thumb: calling `git` *on behalf of a user* -> `git-spawn`; reading or
writing objects *without* a `git` install -> `git2` (mature, C) or `gix` (pure
Rust); building a merge engine or git server -> `gix`.

## Usage

### Repository handle

Command builders must be created through their documented constructors or a
`Repository` accessor and configured with fluent methods. Their fields remain
public for inspection and direct adjustment, but the structs are
non-exhaustive, so constructing them with struct literals outside this crate is
not supported. Command option and action enums are likewise non-exhaustive;
include a wildcard arm when matching them.

```rust
use git_spawn::{GitCommand, Repository};

async fn demo() -> git_spawn::Result<()> {
    // Open an existing repo (cheap, no process spawn).
    let repo = Repository::open("/path/to/repo")?;

    // Or initialize a new one.
    let fresh = Repository::init("/tmp/new-repo").await?;

    // Or clone.
    let cloned = Repository::clone(
        "https://github.com/octocat/Hello-World.git",
        "/tmp/hello",
    ).await?;

    Ok(())
}
```

`Repository` is cheap and cloneable; the accessor methods (`.add()`,
`.commit()`, `.log()`, ...) return commands pre-scoped to the repo's
working directory.

`Repository::open` accepts bare repositories as well as working trees.
`git_dir()` returns the bare repository's path or the working tree's `.git`
directory/file. For resolved directories, including linked worktrees, use
`repo.rev_parse().absolute_git_common_dir()`.

`repo.diff().has_changes().await?` interprets `git diff --quiet` as a predicate:
exit 0 is unchanged, exit 1 is changed, and other statuses remain errors.
Use `.cached()` for staged changes, revisions for committed changes, and
`.path(...)` for a scope. Untracked files are not included.

`RemoteCommand::get_url("origin")` reports effective URLs after Git applies
`insteadOf` rewrites; `.push_url()` selects push URLs and `.all()` requests
every URL. Explicit push leases use
`repo.push().force_with_lease_for("refs/heads/main", Some(expected_oid))`;
an empty expected string requires the remote ref to be absent. This models
one typed lease; repeated raw leases remain available through `.arg(...)`.

The push builder's `follow_tags` field now uses `Option<bool>` and
`force_with_lease` uses `Option<PushForceWithLease>`. Use the builder methods
to choose the desired mode when migrating public-field access.

Accessors cover commands whose behavior depends on a repository or working
tree. Standalone commands use their direct constructors instead:
`VersionCommand` inspects the installed Git. Hybrid commands support both
forms: `repo.ls_remote()` reads configured remotes from that repository, while
`LsRemoteCommand::remote(...)` can query a standalone URL or path directly.
Similarly, full ref-name validation is standalone, while
`repo.check_ref_format(CheckRefFormatCommand::branch(...))` scopes branch-mode
reflog expansion such as `@{-1}`.

### Typed parsers

```rust
use git_spawn::{GitCommand, Repository};
use git_spawn::command::status::StatusFormat;
use git_spawn::parse::{parse_status, StatusKind};

async fn modified_paths() -> git_spawn::Result<()> {
    let repo = Repository::open("/path/to/repo")?;
    let out = repo.status()
        .format(StatusFormat::PorcelainV1)
        .null_terminate()
        .execute()
        .await?;

    for entry in parse_status(&out.stdout_str())? {
        if entry.worktree == StatusKind::Modified {
            println!("modified: {}", entry.path);
        }
    }
    Ok(())
}
```

The `parse` feature (on by default) provides the complete parser inventory
below. Pass the listed flags when a parser requires a machine-readable shape;
parsers marked “default” consume the command's ordinary output. Human-output
classifiers are necessarily sensitive to Git's locale and wording, and retain
raw text where useful.

| Parser | Required Git output |
|-|-|
| `parse_bisect` | default `git bisect` output (heuristic) |
| `parse_blame` | `git blame --porcelain` or `--line-porcelain` |
| `parse_cherry` | default `git cherry`; `-v` adds subjects |
| `parse_cherry_pick` | combined stdout/stderr from `git cherry-pick` (heuristic) |
| `parse_commit` | default `git commit` output |
| `parse_count_objects` / `parse_count_objects_terse` | `git count-objects -v` / default output; `--human-readable` is accepted |
| `parse_diff_name_status` | `git diff --name-status -z` |
| `parse_diff_numstat` / `parse_diff_stat` | `git diff --numstat -z` / `git diff --stat` |
| `parse_log` | `git log --format=<LOG_FORMAT>` |
| `parse_ls_remote` / `parse_ls_remote_symrefs` | default `git ls-remote` / `git ls-remote --symref` |
| `parse_ls_tree` / `parse_ls_tree_name_only` | default (optionally `-l`) / `git ls-tree --name-only` |
| `parse_merge` | default `git merge` stdout (heuristic) |
| `parse_notes_list` | `git notes list` |
| `parse_pull` / `parse_rebase` | default command output (heuristic) |
| `parse_reflog` | `git reflog show --format=<REFLOG_FORMAT>` |
| `parse_shortlog` | default `git shortlog` output |
| `parse_show` | `git show --format=<LOG_FORMAT>`; optionally `--stat` |
| `parse_status` / `parse_full_status` | `git status --porcelain=v1 -z` / the same plus `-b` |
| `parse_submodule_status` | `git submodule status` |
| `parse_version` | `git --version`; `--build-options` is accepted |

Enable `serde` to derive `Serialize` and `Deserialize` on parsed and workflow
value types.

### Checked and unchecked execution

`execute()` and `execute_raw()` are checked: any nonzero git exit becomes
`Error::CommandFailed`. Use `execute_raw_unchecked()` only when a git command
documents a nonzero status as ordinary control flow. It returns the captured
stdout, stderr, and exact exit status for every normally completed process;
spawn, I/O, and timeout failures remain errors.

In 0.4, `CommandOutput::stdout` and
`CommandOutput::stderr` are now raw `Vec<u8>` fields. Use `stdout_str()` or
`stderr_str()` for an explicit lossy text view. `CommandOutput::status` records
`ProcessStatus::Exited`, `Signaled`, or `Unknown`; `exit_code` remains available
for callers that only need a numeric code and is `-1` when none exists.
`Error::CommandFailed` likewise preserves both byte streams and the status.
Its `command` field remains available for explicit inspection, while formatting
an error omits commands and captured output.

```rust,no_run
use git_spawn::{GitCommand, Repository};

async fn has_changes() -> git_spawn::Result<bool> {
    let repo = Repository::open("/path/to/repo")?;
    repo.diff().has_changes().await
}
```

### Workflow helpers (opt-in)

Enable the `workflow` feature for one-call repo state, typed listings, and
common compositions:

```toml
[dependencies]
git-spawn = { version = "0.4", features = ["workflow"] }
```

```rust
use git_spawn::Repository;

async fn quick_status() -> git_spawn::Result<()> {
    let repo = Repository::open("/repo")?;

    let info = repo.info().await?;
    println!("{} (dirty: {}, ahead {} / behind {})",
        info.branch.as_deref().unwrap_or("(detached)"),
        info.dirty, info.ahead, info.behind);

    for b in repo.branches().list().await? {
        println!("  {}{}", if b.current { "* " } else { "  " }, b.name);
    }

    for c in repo.history().max_count(5).execute().await? {
        println!("  {} {}", c.short_sha, c.subject);
    }

    // Multi-step shortcuts.
    repo.workflow().feature_branch("feature/x", "main").await?;
    repo.workflow().commit_all("wip").await?;
    Ok(())
}
```

The complete helper surface is:

| Accessor | Operations |
|-|-|
| `info()` | repository, branch, upstream, default-branch, dirty, and ahead/behind summary |
| `branches()` | `list`, `list_matching`, `delete_merged`, `rename` |
| `changes()` | typed staged, unstaged, untracked, and tracking `summary` |
| `conflicts()` | `list`, `resolve` |
| `history()` | filtered commit walk: `max_count`, `skip`, `since`, `until`, `author`, `grep`, `revision`, `path`, `reverse`, `execute` |
| `hooks()` | `list`, `install`, `remove`, `enable`, `disable` |
| `patches()` | `format` (with `output_dir`, `numbered`, `signoff`), `apply`, `am` |
| `remotes()` | `list`, `add`, `remove`, `rename`, `set_url`, `get_url` |
| `search()` | `pattern`, `in_path`, `in_paths`, `case_insensitive`, `word_regexp`, `fixed_strings`, `extended_regexp`, `perl_regexp`, `cached`, `execute` |
| `signing()` | `signing_key`, `format`, `sign_commits`, `sign_tags`, `config`, and the corresponding `set_*` methods |
| `stashes()` | `list`, `push`, `pop`, `apply`, `drop`, `clear` |
| `tags()` | `list`, `list_matching`, `create`, `create_annotated`, `delete` |
| `workflow()` | `feature_branch`, `commit_all`, `sync`, `squash_merge` |

See each module's rustdoc for return types, exact behavior, and limitations.

### Escape hatches

Every command supports `.global_arg` and `.global_args` for Git-global options
that must precede the subcommand. The existing `.arg`, `.args`, `.flag`, and
`.option` methods append arguments after the typed subcommand arguments:

```rust
use git_spawn::{GitCommand, Repository};

async fn shortstat() -> git_spawn::Result<()> {
    let repo = Repository::open("/repo")?;
    // `--shortstat` isn't a typed method on DiffCommand, but this still works:
    let out = repo.diff().cached().arg("--shortstat").execute().await?;
    println!("{}", out.stdout_str());
    Ok(())
}
```

For example, invocation-local configuration and a repository path can be
provided without changing the process working directory or persistent config:

```rust,no_run
use git_spawn::{GitCommand, StatusCommand};

# async fn status() -> git_spawn::Result<()> {
let mut command = StatusCommand::new();
let out = command
    .global_args(["-c", "core.hooksPath=/dev/null"])
    .global_args(["--no-optional-locks", "-C", "/repo"])
    .execute()
    .await?;
# Ok(())
# }
```

### Pluggable runner and test fake

Every command hands an `Invocation` (program, argv, cwd, env, stdin, limits)
to a `GitRunner`. The default `ProcessRunner` spawns git; set another per
command (`.runner(r)`) or per repository (`CommandDefaults::runner`). The
`testing` feature adds `RecordingRunner`, which records invocations and
returns scripted output, exit codes or execution failures, so code built on
git-spawn can be unit-tested without git.

```rust
use git_spawn::testing::{RecordingRunner, Scripted};
use git_spawn::{CommandDefaults, Repository};

let runner = RecordingRunner::new();
runner.on_subcommand("rev-parse", Scripted::stdout("abc123\n"));
let repo = Repository::new_unchecked("/work/repo")
    .with_defaults(CommandDefaults::new().runner(runner.clone()));

assert_eq!(repo.resolve("HEAD").await?.as_deref(), Some("abc123"));
assert_eq!(runner.argv()[0], ["rev-parse", "--verify", "--quiet", "HEAD"]);
```

### Test fixtures

The `testing` feature also has `TestRepo`: a temporary repository on `main`
with a pinned identity, reproducible commit dates, no signing, no CRLF
conversion and no hooks, isolated from global and system config
(`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`, `HOME`). `TestRepo::with_origin()`
adds a bare `origin` that the repository tracks.

```rust
use git_spawn::testing::TestRepo;

let fixture = TestRepo::with_origin().await?;
let sha = fixture.commit("add file", &[("a.txt", "a\n")]).await?;
fixture.push().execute().await?;
assert_eq!(fixture.origin().unwrap().resolve("main").await?, Some(sha));
```

### Git binary and version floor

Commands spawn an absolute path: `git_program(path)` if set, else
`GIT_SPAWN_GIT`, else the first `git` in the absolute entries of `PATH`
(empty and relative entries such as `.` are skipped, so a `git` planted in a
checkout never runs). The crate supports git 2.25+; `git --version` is probed
once per binary and cached. Builders that use newer flags (for example
`init --initial-branch`, `merge-tree --write-tree`) return
`Error::UnsupportedVersion` on an older git instead of git's own error. Tests
with a fake git can skip the probe with `assume_git_version`.

```rust
use git_spawn::{CommandDefaults, GitVersion, Repository};

let repo = Repository::open(".")?.with_defaults(
    CommandDefaults::new()
        .git_program("/opt/git/bin/git")
        .assume_git_version(GitVersion::new(2, 45, 0)),
);
```

### Push reports and merge/rebase outcomes

`PushCommand::execute_report()` runs `git push --porcelain` and returns one
entry per ref (`FastForward`, `Forced`, `New`, `Deleted`, `UpToDate`,
`Rejected(NonFastForward | FetchFirst | Stale | AlreadyExists | RemoteRejected
{ reason } | ...)`). Rejected refs are entries, not an error; transport and
auth failures still are. `MergeCommand::execute_outcome()` and
`RebaseCommand::execute_outcome()` return `Completed`, `FastForward`,
`UpToDate` or `Conflict { paths, rerere_resolved }`; git refusing to start is
still an `Err`.

```rust
use git_spawn::outcome::{IntegrationOutcome, PushRefStatus, PushRejection};

let report = repo.push().execute_report().await?;
for r in report.rejected() {
    if r.status == PushRefStatus::Rejected(PushRejection::FetchFirst) {
        // fetch, rebase, push again
    }
}
if let IntegrationOutcome::Conflict { paths, .. } =
    repo.rebase().upstream("origin/main").execute_outcome().await?
{
    eprintln!("conflicts in {paths:?}");
}
```

### Failure kinds

`Error::kind()` classifies any error into a `GitFailureKind`, so callers don't
grep stderr themselves. Process failures (timeout, cancellation, capture
limit) keep their own kinds; git failures are matched from git's English
messages (mapping table in the `failure` module docs). Use `.c_locale()` or
`CommandDefaults::c_locale()` (`LC_ALL=C`) when you rely on it.

```rust
use git_spawn::GitFailureKind;

match repo.fetch().c_locale().execute().await {
    Err(e) if e.kind() == GitFailureKind::NotAuthenticated => {
        eprintln!("{}", e.hint().unwrap_or_default());
    }
    other => { other?; }
}
```

### Absence as a value

Queries where git reports "not there" with a documented exit code return a
value instead of `Error::CommandFailed`. Any other exit, timeout,
cancellation or capture-limit failure is still an `Err`.

| Method | Absent when |
|---|---|
| `RevParseCommand::resolve`, `Repository::resolve` | exit 1 |
| `ConfigCommand::execute_value_opt` / `execute_values` / `execute_bool` | exit 1 |
| `RemoteCommand::execute_url`, `Repository::remote_url` | exit 2 |
| `CatFileCommand::execute_exists` | exit 1 |
| `MergeBaseCommand::execute_is_ancestor`, `Repository::is_ancestor` | exit 1 |
| `SymbolicRefCommand::execute_target` | exit 1 |
| `ShowRefCommand::execute_exists`, `Repository::{branch,tag,ref}_exists` | exit 1 |

```rust
if let Some(sha) = repo.resolve("origin/main").await? {
    println!("origin/main is {sha}");
}
let url = repo.remote_url("upstream").await?; // None if there is no such remote
```

### Option-looking positional arguments

Typed builders refuse a ref, revision, branch, tag, remote, URL or path that
starts with `-` (`Error::InvalidConfig`, before git runs), so untrusted names
can't become git options. `log`, `diff`, `diff-tree`, `rev-list`, `show` and
`checkout` end revisions with `--`, so a branch named like a file is read as
the branch. Raw escape hatches (`.arg`, `.args`, `.global_arg`) are unchanged.

```rust
use git_spawn::{Error, GitCommand, Repository};

let repo = Repository::open(".")?;
let err = repo.branch().delete("-f").execute().await.unwrap_err();
assert!(matches!(err, Error::InvalidConfig { .. }));
```

### Pinned repositories

`Repository::open` is a structural check: commands run in the working tree and
Git follows whatever its `.git` file points at. When another process can edit
the working tree (an agent, a build), pin the handle instead.
`Repository::open_pinned(path)` (or `repo.pin()`) resolves the git directory,
common directory, and working tree once with `rev-parse`, and every command
built from the handle then passes `--git-dir` and `--work-tree` explicitly. The
resolved `PinnedLocation` can be stored and turned back into a handle with
`Repository::from_pinned` without trusting the `.git` file again.

### Repository-wide defaults

A `Repository` can carry `CommandDefaults`: Git-global arguments and
environment updates that every command built from it inherits, including the
workflow helpers. Per-command `global_arg`, `env`, and `env_remove` values are
applied after the defaults, so they still win. `CommandDefaults::no_hooks()` is
a preset that disables repository hooks and fsmonitor and turns off terminal
credential prompts:

```rust,no_run
use git_spawn::{CommandDefaults, GitCommand, Repository, WorktreeCommand};

# async fn add_worktree() -> git_spawn::Result<()> {
let repo = Repository::open("/repo")?.with_defaults(
    CommandDefaults::no_hooks().config("core.sshCommand", "ssh -o BatchMode=yes"),
);
// git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.sshCommand=... worktree add /tmp/wt
repo.worktree(WorktreeCommand::add("/tmp/wt")).execute().await?;
# Ok(())
# }
```

The same defaults apply to a standalone command with `.with_defaults(&defaults)`
or to a `CommandExecutor` with `.defaults(&defaults)`.

### Cancellation, capture limits, input, and environment

Stdin defaults to EOF in both timed and untimed execution. Select
`stdin_bytes(...)` for a byte payload or `stdin_inherit()` for interactive input.
Environment updates apply only to the child; `env_remove(...)` removes an
inherited variable without changing the parent's environment. Updates are
ordered, so the last set/remove wins using the operating system's key semantics.

```rust
use std::time::Duration;
use git_spawn::{CancellationToken, GitCommand, OutputLimits, Repository};

async fn careful_fetch(cancel: CancellationToken) -> git_spawn::Result<()> {
    let repo = Repository::open("/repo")?;
    let mut cmd = repo.fetch();
    cmd.remote("origin")
        .with_timeout(Duration::from_secs(30))
        .cancellation_token(cancel)
        .cleanup_timeout(Duration::from_secs(5))
        .output_limits(OutputLimits {
            stdout: Some(1024 * 1024),
            stderr: Some(1024 * 1024),
        })
        .env_remove("GIT_DIR")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd.execute().await?;
    Ok(())
}
```

To keep inherited Git variables from redirecting a command (for example when
running from inside a git hook, where `GIT_DIR` and `GIT_INDEX_FILE` are set),
call `.scrub_git_env()`. It removes Git's repository-locating and
config-injecting variables, including every `GIT_CONFIG_KEY_<n>` /
`GIT_CONFIG_VALUE_<n>` pair, and keeps `PATH`, `HOME`, and the rest. For a
fully controlled environment, `.env_clear()` starts from nothing and
`.env_passthrough("PATH")` copies named variables from the parent. Both are
also available on `CommandDefaults`, so a `Repository` can apply them to every
command. See the `git_spawn::env` module for the exact list.

Large outputs can bypass memory entirely. `execute_redirected(stdout, stderr)`
takes an `OutputSink` per stream: `File` hands the file to Git directly,
`Writer` copies each chunk into an async writer, `Null` discards, and
`Capture` keeps the default. Redirected streams ignore `OutputLimits`, and
timeouts, cancellation, and process-tree cleanup behave as usual:

```rust,no_run
use git_spawn::redirect::OutputSink;
use git_spawn::{GitCommand, Repository};

# async fn write_diff() -> git_spawn::Result<()> {
let repo = Repository::open("/repo")?;
let file = std::fs::File::create("/tmp/change.diff")?;
let result = repo
    .diff()
    .args(["--binary", "HEAD~1", "HEAD"])
    .execute_redirected(OutputSink::File(file), OutputSink::Capture)
    .await?;
assert_eq!(result.output.stdout.len(), 0);
# Ok(())
# }
```

Keep a clone of the cancellation token in the caller. Request cancellation with
`cancel()`, then await execution to receive `Error::Execution { failure }`.
That failure identifies cancellation, timeout, input/read failure, or a capture
limit and retains bounded partial bytes, observed child status, pipe EOF and
truncation flags, and cleanup results. Capture limits are inclusive, enforced
while reading, and unlimited unless explicitly configured. They bound retained
payload bytes, not the allocator's overhead or the Git child's memory.

Interruption requests termination of the owned Unix process group or Windows
Job Object and awaits the direct child within the cleanup budget. Dropping a
future requests termination but cannot await reaping. A successful termination
request is not proof every descendant stopped; escaped descendants and abrupt
parent death require caller/host handling. Successful completed invocations
allow detached descendants to continue. Cancellation never implies rollback of
a local or remote Git write.

Trace events and normal error/output/executor formatting report metadata and
omit argument strings, environment values, stdin, and captured bodies. Raw
fields remain available for deliberate inspection under the caller's policy.
Spawn errors are `Error::Io`; a missing working directory must not be mistaken
for a missing Git executable. `find_git()` remains an explicit discovery helper.

Migration also changes `CommandExecutor::stdin` to `StdinMode` and its `env`
field to ordered `(key, Option<value>)` updates. Prefer the builder methods.
Match `Error::Execution` for runtime timeout/cancellation; `Error::Timeout`
remains a legacy manually constructible variant. These changes require a
compatible version boundary before publishing.

### Blocking execution (opt-in)

With the `blocking` feature, every command also has `execute_blocking()`,
`execute_raw_blocking()`, and `execute_raw_unchecked_blocking()`. They use the
same builder, arguments, environment, decoded output, and errors as the async
methods, but run `git` with `std::process` on the calling thread, so no tokio
runtime is needed (a CLI hook process, or code inside `spawn_blocking`).
Timeouts, cancellation, output limits, and process-group / Job Object cleanup
behave as in the async path. Redirected output is async-only.

```rust
use git_spawn::{GitCommand, Repository};

fn main() -> git_spawn::Result<()> {
    let repo = Repository::open(".")?;
    let head = repo.rev_parse().arg("HEAD").execute_blocking()?;
    println!("{head}");
    Ok(())
}
```

## Feature flags

| Flag       | Default | Purpose                                                                |
|------------|:-------:|------------------------------------------------------------------------|
| `parse`    |   on    | All typed output parsers listed above                                  |
| `serde`    |   off   | `Serialize` / `Deserialize` derives on parsed and workflow value types |
| `workflow` |   off   | All higher-level helpers listed above; implies `parse`                  |
| `blocking` |   off   | `execute_blocking()` and friends: same builders, run with `std::process`, no async runtime needed |
| `testing`  |   off   | `testing::TestRepo` fixtures and `testing::RecordingRunner`, a fake `GitRunner` |

## Contributing

PRs welcome. Please run before submitting:

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo doc --all-features --no-deps
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.
