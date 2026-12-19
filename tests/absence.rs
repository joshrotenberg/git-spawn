//! Query methods that turn git's documented "absent" exit codes into values,
//! while every other failure stays an `Err`.

mod common;

use git_spawn::command::config::{ConfigScope, ConfigValueType};
use git_spawn::*;

/// A repository with one commit on `main`, a branch `topic`, a tag `v1` and
/// a remote `origin`.
async fn fixture() -> (tempfile::TempDir, Repository) {
    let (tmp, repo) = common::init_repo().await;
    std::fs::write(repo.path().join("a.txt"), "a\n").unwrap();
    repo.add().path("a.txt").execute().await.unwrap();
    repo.commit().message("c1").execute().await.unwrap();
    repo.branch().create("topic").execute().await.unwrap();
    repo.tag().name("v1").execute().await.unwrap();
    repo.remote(RemoteCommand::add("origin", "https://example.com/r.git"))
        .execute()
        .await
        .unwrap();
    (tmp, repo)
}

/// A directory that is not inside any repository. `GIT_CEILING_DIRECTORIES`
/// stops discovery from walking up into an enclosing checkout.
fn outside() -> (tempfile::TempDir, Repository) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plain");
    std::fs::create_dir_all(&dir).unwrap();
    let repo = Repository::new_unchecked(&dir)
        .with_defaults(CommandDefaults::new().env("GIT_CEILING_DIRECTORIES", tmp.path()));
    (tmp, repo)
}

fn assert_command_failed<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(Error::CommandFailed { exit_code, .. }) => assert_ne!(exit_code, 0),
        other => panic!("expected CommandFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn rev_parse_resolve() {
    let (_tmp, repo) = fixture().await;
    let head = repo.rev_parse().resolve("HEAD").await.unwrap();
    assert_eq!(head.as_deref().map(str::len), Some(40));
    assert_eq!(repo.resolve("topic").await.unwrap(), head);
    assert_eq!(repo.resolve("no-such-branch").await.unwrap(), None);
    assert_eq!(
        repo.resolve("v1^{tree}").await.unwrap().map(|s| s.len()),
        Some(40)
    );
    assert_eq!(repo.resolve("HEAD:missing.txt").await.unwrap(), None);

    let (_o, outside) = outside();
    assert_command_failed(outside.resolve("HEAD").await);
}

#[tokio::test]
async fn config_get_variants() {
    let (_tmp, repo) = fixture().await;
    for (k, v) in [
        ("demo.flag", "yes"),
        ("demo.name", "value"),
        ("demo.bad", "maybe"),
    ] {
        repo.config(ConfigCommand::set(k, v))
            .execute()
            .await
            .unwrap();
    }
    repo.config(ConfigCommand::add("demo.multi", "one"))
        .execute()
        .await
        .unwrap();
    repo.config(ConfigCommand::add("demo.multi", "two"))
        .execute()
        .await
        .unwrap();

    let get = |k: &str| repo.config(ConfigCommand::get(k));
    assert_eq!(
        get("demo.name")
            .execute_value_opt()
            .await
            .unwrap()
            .as_deref(),
        Some("value")
    );
    assert_eq!(get("demo.missing").execute_value_opt().await.unwrap(), None);

    assert_eq!(
        get("demo.multi").execute_values().await.unwrap(),
        ["one", "two"]
    );
    assert!(
        get("demo.missing")
            .execute_values()
            .await
            .unwrap()
            .is_empty()
    );

    assert_eq!(get("demo.flag").execute_bool().await.unwrap(), Some(true));
    assert_eq!(get("demo.missing").execute_bool().await.unwrap(), None);
    // A value git cannot read as a boolean is an error, not absence.
    assert_command_failed(get("demo.bad").execute_bool().await);

    let mut typed = get("demo.flag");
    typed.value_type(ConfigValueType::Bool);
    assert_eq!(typed.execute_value().await.unwrap(), "true");

    let (_o, outside) = outside();
    let mut local = outside.config(ConfigCommand::get("demo.name"));
    local.scope(ConfigScope::Local);
    assert_command_failed(local.execute_value_opt().await);
    assert_command_failed(local.execute_values().await);
    assert_command_failed(local.execute_bool().await);
}

#[tokio::test]
async fn remote_get_url() {
    let (_tmp, repo) = fixture().await;
    assert_eq!(
        repo.remote_url("origin").await.unwrap().as_deref(),
        Some("https://example.com/r.git")
    );
    assert_eq!(repo.remote_url("nope").await.unwrap(), None);

    let (_o, outside) = outside();
    assert_command_failed(outside.remote_url("origin").await);

    let err = repo
        .remote(RemoteCommand::list())
        .execute_url()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }));
}

#[tokio::test]
async fn cat_file_exists() {
    let (_tmp, repo) = fixture().await;
    assert!(
        repo.cat_file(CatFileCommand::exists("HEAD"))
            .execute_exists()
            .await
            .unwrap()
    );
    let missing = "0123456789012345678901234567890123456789";
    let missing = if repo.resolve("HEAD").await.unwrap().unwrap().len() == 64 {
        format!("{missing}{}", &missing[..24])
    } else {
        missing.to_string()
    };
    assert!(
        !repo
            .cat_file(CatFileCommand::exists(missing))
            .execute_exists()
            .await
            .unwrap()
    );
    // An unresolvable name exits 128 like a real failure.
    assert_command_failed(
        repo.cat_file(CatFileCommand::exists("no-such-branch"))
            .execute_exists()
            .await,
    );

    let (_o, outside) = outside();
    assert_command_failed(
        outside
            .cat_file(CatFileCommand::exists("HEAD"))
            .execute_exists()
            .await,
    );
}

#[tokio::test]
async fn merge_base_is_ancestor() {
    let (_tmp, repo) = fixture().await;
    std::fs::write(repo.path().join("b.txt"), "b\n").unwrap();
    repo.add().path("b.txt").execute().await.unwrap();
    repo.commit().message("c2").execute().await.unwrap();

    assert!(repo.is_ancestor("topic", "main").await.unwrap());
    assert!(!repo.is_ancestor("main", "topic").await.unwrap());
    assert_command_failed(repo.is_ancestor("no-such-branch", "main").await);

    let (_o, outside) = outside();
    assert_command_failed(outside.is_ancestor("a", "b").await);
}

#[tokio::test]
async fn symbolic_ref_target() {
    let (_tmp, repo) = fixture().await;
    let read = |name: &str| repo.symbolic_ref(SymbolicRefCommand::read(name));
    assert_eq!(
        read("HEAD").execute_target().await.unwrap().as_deref(),
        Some("refs/heads/main")
    );
    let mut short = read("HEAD");
    short.short();
    assert_eq!(
        short.execute_target().await.unwrap().as_deref(),
        Some("main")
    );
    // A plain branch and a missing ref are not symbolic refs.
    assert_eq!(
        read("refs/heads/main").execute_target().await.unwrap(),
        None
    );
    assert_eq!(
        read("refs/heads/nope").execute_target().await.unwrap(),
        None
    );

    // Detached HEAD.
    repo.checkout().target("v1").execute().await.unwrap();
    assert_eq!(read("HEAD").execute_target().await.unwrap(), None);

    let (_o, outside) = outside();
    assert_command_failed(
        outside
            .symbolic_ref(SymbolicRefCommand::read("HEAD"))
            .execute_target()
            .await,
    );
}

#[tokio::test]
async fn ref_existence() {
    let (_tmp, repo) = fixture().await;
    assert!(repo.branch_exists("topic").await.unwrap());
    assert!(!repo.branch_exists("nope").await.unwrap());
    assert!(repo.tag_exists("v1").await.unwrap());
    assert!(!repo.tag_exists("v2").await.unwrap());
    assert!(repo.ref_exists("refs/heads/main").await.unwrap());

    let mut both = repo.show_ref();
    both.pattern("refs/heads/main").pattern("refs/heads/nope");
    assert!(!both.execute_exists().await.unwrap());

    let err = repo.show_ref().execute_exists().await.unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }));

    let (_o, outside) = outside();
    assert_command_failed(outside.branch_exists("main").await);
}

#[tokio::test]
async fn cancellation_is_not_absence() {
    let (_tmp, repo) = fixture().await;
    // A cancelled run never yields git's answer; it must not read as absent.
    let token = CancellationToken::new();
    token.cancel();
    let mut cmd = repo.rev_parse();
    cmd.cancellation_token(token);
    let result = cmd.resolve("no-such-branch").await;
    assert!(
        matches!(result, Err(Error::Execution { .. })),
        "cancellation was not reported as an execution failure: {result:?}"
    );
}
