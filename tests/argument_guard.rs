//! Typed builders refuse positional values that git would read as options,
//! and commands that split revisions from paths always end revisions with
//! `--`.

mod common;

use git_spawn::command::check_positional;
use git_spawn::*;

/// A working directory that does not exist. If a command reached the spawn
/// step it would fail with a spawn/IO error; getting `InvalidConfig` back
/// proves validation ran before git was started.
fn nowhere() -> std::path::PathBuf {
    std::env::temp_dir().join("git-spawn-argument-guard-does-not-exist")
}

fn assert_refused(result: Result<impl std::fmt::Debug>) {
    match result {
        Err(Error::InvalidConfig { .. }) => {}
        other => panic!("expected InvalidConfig before spawning git, got {other:?}"),
    }
}

#[test]
fn check_positional_rejects_only_leading_dash() {
    assert!(check_positional("branch", "main").is_ok());
    assert!(check_positional("branch", "feature-x").is_ok());
    assert!(check_positional("revision", "a..b").is_ok());
    assert!(check_positional("branch", "-f").is_err());
    assert!(check_positional("revision", "--output=/tmp/x").is_err());
}

#[test]
fn error_message_does_not_echo_the_value() {
    let err = check_positional("branch", "--secret-looking-value").unwrap_err();
    assert!(!err.to_string().contains("secret-looking-value"));
    if let Error::InvalidConfig { message } = &err {
        assert!(!message.contains("secret-looking-value"), "{message}");
    }
}

#[tokio::test]
async fn branch_refuses_leading_dash() {
    let mut c = BranchCommand::new();
    c.delete("-f").current_dir(nowhere());
    assert_refused(c.execute().await);

    let mut c = BranchCommand::new();
    c.create("ok")
        .start_point("--orphan")
        .current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn checkout_refuses_leading_dash() {
    let mut c = CheckoutCommand::new();
    c.target("--detach").current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn log_refuses_leading_dash() {
    let mut c = LogCommand::new();
    c.revision("--output=/tmp/x").current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn push_refuses_leading_dash() {
    let mut c = PushCommand::new();
    c.remote("--receive-pack=evil").current_dir(nowhere());
    assert_refused(c.execute().await);

    let mut c = PushCommand::new();
    c.remote("origin")
        .refspec("--delete")
        .current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn fetch_refuses_leading_dash() {
    let mut c = FetchCommand::new();
    c.remote("--upload-pack=evil").current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn remote_refuses_leading_dash() {
    let mut c = RemoteCommand::add("--mirror", "https://example.com/r.git");
    c.current_dir(nowhere());
    assert_refused(c.execute().await);

    let mut c = RemoteCommand::add("origin", "--upload-pack=evil");
    c.current_dir(nowhere());
    assert_refused(c.execute().await);

    let mut c = RemoteCommand::remove("-v");
    c.current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn tag_refuses_leading_dash() {
    let mut c = TagCommand::new();
    c.name("-d").current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn rev_parse_refuses_leading_dash() {
    let mut c = RevParseCommand::new();
    c.arg_str("--show-toplevel").current_dir(nowhere());
    assert_refused(c.execute().await);
}

#[tokio::test]
async fn raw_escape_hatch_is_unchanged() {
    let (_tmp, repo) = common::init_repo().await;
    let mut c = repo.rev_parse();
    c.arg("--is-inside-work-tree");
    assert_eq!(c.execute().await.unwrap().trim(), "true");
}

#[tokio::test]
async fn branch_named_like_a_file_is_read_as_the_branch() {
    let (_tmp, repo) = common::init_repo().await;
    let root = repo.path().to_path_buf();

    // `topic` is a tracked file on main...
    std::fs::write(root.join("topic"), "file\n").unwrap();
    repo.add().path("topic").execute().await.unwrap();
    repo.commit()
        .message("add topic file")
        .execute()
        .await
        .unwrap();

    // ...and also a branch with one more commit.
    repo.branch().create("topic").execute().await.unwrap();
    repo.checkout().target("topic").execute().await.unwrap();
    std::fs::write(root.join("other"), "x\n").unwrap();
    repo.add().path("other").execute().await.unwrap();
    repo.commit().message("on topic").execute().await.unwrap();
    repo.checkout().target("main").execute().await.unwrap();

    // Without a trailing `--`, git refuses `topic` as ambiguous.
    let mut log = repo.log();
    log.revision("topic").format("%s");
    let out = log.execute().await.expect("log topic");
    let subjects = out.stdout_lines();
    assert_eq!(subjects, ["on topic", "add topic file"]);

    let mut diff = repo.diff();
    diff.revision("main").revision("topic").name_only();
    let out = diff.execute().await.expect("diff main topic");
    assert_eq!(out.stdout_trimmed(), "other");
}
