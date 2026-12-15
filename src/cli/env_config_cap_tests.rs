//! The workspace byte caps: the user settings' MiB values with the environment variable winning.

use crate::config::user_settings::UserSettings;

use super::{SCAN_WAIT_ENV, WARM_READ_STACKS_ENV, WORKSPACE_MAX_INDEX_ENV, engine_config_from};

fn config_with(vars: &[(&str, &str)], settings: &UserSettings) -> crate::config::engine::EngineConfig {
    let vars: ahash::AHashMap<&str, std::ffi::OsString> =
        vars.iter().map(|(name, value)| (*name, value.into())).collect();
    engine_config_from(|name| vars.get(name).cloned(), settings).expect("a valid environment")
}

#[test]
fn the_workspace_caps_come_from_the_settings_and_the_variable_wins() {
    let mut settings = UserSettings::default();
    settings.cache.workspace_max_index_mb = Some(64);
    settings.cache.workspace_max_vector_mb = Some(128);
    let caps = |vars: &[(&str, &str)], settings: &UserSettings| {
        let config = config_with(vars, settings);
        (
            config.gc.workspace_max_index_bytes,
            config.gc.workspace_max_vector_bytes,
        )
    };
    assert_eq!(caps(&[], &UserSettings::default()), (None, None), "off by default");
    assert_eq!(
        caps(&[], &settings),
        (Some(64 << 20), Some(128 << 20)),
        "settings.toml sets the MiB caps"
    );
    assert_eq!(
        caps(&[(WORKSPACE_MAX_INDEX_ENV, "8")], &settings),
        (Some(8 << 20), Some(128 << 20)),
        "the variable wins over the file, per cap"
    );
    assert_eq!(
        caps(&[(WORKSPACE_MAX_INDEX_ENV, "0")], &settings),
        (None, Some(128 << 20)),
        "0 in the variable means no cap, not the file's value"
    );
    assert_eq!(
        caps(&[(WORKSPACE_MAX_INDEX_ENV, " ")], &settings),
        (Some(64 << 20), Some(128 << 20)),
        "a blank variable counts as unset"
    );
}

/// The pool's bounds are `EngineConfig`'s, and the one variable the CLI still reads for them is the
/// warm read-stack cap: zero or unparseable falls back to the documented default, never to zero.
#[test]
fn the_pool_bounds_come_from_the_config_and_the_warm_cap_from_the_variable() {
    use crate::pool_config::{DEFAULT_HOT_CAP, DEFAULT_SCAN_SLOTS, DEFAULT_WARM_READ_STACK_CAP};

    let pool = |vars: &[(&str, &str)]| config_with(vars, &UserSettings::default()).pool;
    let defaults = pool(&[]);
    assert_eq!(defaults.hot_cap, DEFAULT_HOT_CAP);
    assert_eq!(defaults.warm_read_stack_cap, DEFAULT_WARM_READ_STACK_CAP);
    assert_eq!(defaults.scan_slots, DEFAULT_SCAN_SLOTS);

    assert_eq!(
        pool(&[(WARM_READ_STACKS_ENV, "7")]).warm_read_stack_cap,
        7,
        "the variable sizes the warm-stack cap"
    );
    for fallback in ["0", "nope", " "] {
        assert_eq!(
            pool(&[(WARM_READ_STACKS_ENV, fallback)]).warm_read_stack_cap,
            DEFAULT_WARM_READ_STACK_CAP,
            "{fallback:?} falls back to the default"
        );
    }
}

#[test]
fn the_scan_wait_comes_from_the_variable_and_falls_back_to_the_default() {
    use crate::pool_config::DEFAULT_SCAN_WAIT;
    use std::time::Duration;

    let wait = |vars: &[(&str, &str)]| config_with(vars, &UserSettings::default()).pool.scan_wait;
    assert_eq!(wait(&[]), DEFAULT_SCAN_WAIT);
    assert_eq!(wait(&[(SCAN_WAIT_ENV, "5")]), Duration::from_secs(5));
    for fallback in ["0", "nope", " "] {
        assert_eq!(
            wait(&[(SCAN_WAIT_ENV, fallback)]),
            DEFAULT_SCAN_WAIT,
            "{fallback:?} falls back to the default"
        );
    }
}
