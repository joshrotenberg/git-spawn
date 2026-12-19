//! A fixture ignores the developer's global config. One test per binary:
//! it changes the process environment.
#![cfg(feature = "testing")]

use git_spawn::testing::TestRepo;
use git_spawn::*;

#[tokio::test]
async fn global_signing_config_does_not_reach_fixtures() {
    let home = tempfile::tempdir().unwrap();
    let global = home.path().join(".gitconfig");
    std::fs::write(
        &global,
        "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = git-spawn-no-such-gpg\n[marker]\n\tvalue = leaked\n",
    )
    .unwrap();
    // SAFETY: this binary has a single test, so no other thread reads the
    // environment concurrently.
    unsafe {
        std::env::set_var("HOME", home.path());
        std::env::set_var("XDG_CONFIG_HOME", home.path());
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
    }

    let fixture = TestRepo::new().await.unwrap();
    fixture
        .commit("signed?", &[("a.txt", "a\n")])
        .await
        .unwrap();
    let marker = fixture
        .config(ConfigCommand::get("marker.value"))
        .execute_value_opt()
        .await
        .unwrap();
    assert_eq!(marker, None, "global config leaked into the fixture");
}
