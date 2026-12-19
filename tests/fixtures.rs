//! `testing::TestRepo` fixtures.
#![cfg(feature = "testing")]

use git_spawn::testing::{FIXTURE_CONFIG, TestRepo};
use git_spawn::*;

#[tokio::test]
async fn new_repository_is_empty_on_main_with_pinned_config() {
    let fixture = TestRepo::new().await.unwrap();
    assert_eq!(
        fixture
            .symbolic_ref(SymbolicRefCommand::read("HEAD"))
            .execute_target()
            .await
            .unwrap()
            .as_deref(),
        Some("refs/heads/main")
    );
    assert_eq!(fixture.resolve("HEAD").await.unwrap(), None);
    for (key, value) in FIXTURE_CONFIG {
        let got = fixture
            .config(ConfigCommand::get(*key))
            .execute_value_opt()
            .await
            .unwrap();
        assert_eq!(got.as_deref(), Some(*value), "{key}");
    }
    assert!(fixture.origin().is_none());
    assert!(fixture.path().starts_with(fixture.root()));
}

#[tokio::test]
async fn commits_are_reproducible() {
    let a = TestRepo::new().await.unwrap();
    let b = TestRepo::new().await.unwrap();
    let files = [("a.txt", "a\n"), ("dir/b.txt", "b\n")];
    let sha_a = a.commit("first", &files).await.unwrap();
    let sha_b = b.commit("first", &files).await.unwrap();
    assert_eq!(sha_a, sha_b);
    assert_eq!(a.resolve("HEAD").await.unwrap(), Some(sha_a.clone()));

    let empty = a.commit("empty", &[]).await.unwrap();
    assert_ne!(empty, sha_a);
    assert!(a.is_ancestor(sha_a, empty).await.unwrap());
}

#[tokio::test]
async fn with_origin_tracks_a_bare_remote() {
    let fixture = TestRepo::with_origin().await.unwrap();
    let origin = fixture.origin().unwrap();
    assert_eq!(
        fixture.resolve("origin/main").await.unwrap(),
        fixture.resolve("HEAD").await.unwrap()
    );
    assert!(origin.branch_exists("main").await.unwrap());

    fixture.commit("second", &[("c.txt", "c\n")]).await.unwrap();
    let mut push = fixture.push();
    push.quiet();
    push.execute().await.unwrap();
    assert_eq!(
        origin.resolve("main").await.unwrap(),
        fixture.resolve("HEAD").await.unwrap()
    );
}

#[cfg(feature = "workflow")]
#[tokio::test]
async fn with_origin_reports_upstream_and_default_branch() {
    let fixture = TestRepo::with_origin().await.unwrap();
    let info = fixture.info().await.unwrap();
    assert_eq!(info.branch.as_deref(), Some("main"));
    assert_eq!(info.upstream.as_deref(), Some("origin/main"));
    assert_eq!(info.default_branch.as_deref(), Some("main"));
    assert!(!info.dirty);
}

#[tokio::test]
async fn into_parts_keeps_the_directory_alive() {
    let fixture = TestRepo::new().await.unwrap();
    let (dir, repo) = fixture.into_parts();
    assert!(repo.path().exists());
    drop(dir);
    assert!(!repo.path().exists());
}
