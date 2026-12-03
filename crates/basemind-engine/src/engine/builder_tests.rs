use super::*;
use crate::data_root::DataRoot;

fn config_at(dir: &tempfile::TempDir) -> EngineConfig {
    EngineConfig::new(DataRoot::new(dir.path()))
}

#[test]
fn engines_on_different_data_homes_coexist_and_install_nothing() {
    let before = DataRoot::current();
    let (a, b) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    let first = Engine::builder().config(config_at(&a)).build().expect("first engine");
    let second = Engine::builder().config(config_at(&b)).build().expect("second engine");
    assert_eq!(first.data_root().path(), a.path());
    assert_eq!(second.data_root().path(), b.path());
    assert_eq!(DataRoot::current(), before, "an isolated engine installs nothing");
}

#[test]
fn a_second_engine_on_one_home_with_another_trust_policy_is_refused() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = Engine::builder()
        .config(config_at(&home))
        .build()
        .expect("first engine");
    let mut granted = config_at(&home);
    granted.trust.allow_follow_symlinks = !granted.trust.allow_follow_symlinks;
    let refused = Engine::builder().config(granted.clone()).build();
    assert!(matches!(refused, Err(EngineError::Unavailable(_))), "{refused:?}");

    Engine::builder()
        .config(config_at(&home))
        .build()
        .expect("an equal configuration shares the home");
    assert_eq!(first.data_root().path(), home.path());
}

#[test]
fn a_dropped_engine_releases_its_home() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = Engine::builder()
        .config(config_at(&home))
        .build()
        .expect("first engine");
    drop(first);
    let mut granted = config_at(&home);
    granted.trust.allow_follow_symlinks = !granted.trust.allow_follow_symlinks;
    Engine::builder()
        .config(granted)
        .build()
        .expect("the home is free again");
}

#[test]
fn engine_new_is_refused_against_a_live_isolated_engine_with_another_trust_policy() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = Engine::builder()
        .config(config_at(&home))
        .build()
        .expect("first engine");
    let mut granted = config_at(&home);
    granted.trust.allow_follow_symlinks = !granted.trust.allow_follow_symlinks;
    let refused = Engine::new(granted);
    assert!(matches!(refused, Err(EngineError::Unavailable(_))), "{refused:?}");
    assert_eq!(first.data_root().path(), home.path());
}

#[test]
fn two_spellings_of_a_home_not_created_yet_must_agree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tmp.path().join("spare")).expect("spare");
    let plain = EngineConfig::new(DataRoot::new(tmp.path().join("home")));
    let mut dotted = EngineConfig::new(DataRoot::new(tmp.path().join("spare").join("..").join("home")));
    dotted.trust.allow_follow_symlinks = !dotted.trust.allow_follow_symlinks;
    let first = Engine::builder().config(plain).build().expect("first engine");
    let refused = Engine::builder().config(dotted).build();
    assert!(matches!(refused, Err(EngineError::Unavailable(_))), "{refused:?}");
    drop(first);
}
