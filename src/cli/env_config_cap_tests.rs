//! The workspace byte caps: the user settings' MiB values with the environment variable winning.

use crate::config::user_settings::UserSettings;

use super::{WORKSPACE_MAX_INDEX_ENV, engine_config_from};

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
