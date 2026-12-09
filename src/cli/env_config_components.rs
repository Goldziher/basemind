//! The component variables, mapped onto [`ComponentsPolicy`] beside the rest of the documented
//! environment in `env_config`, and split into their own file to keep that module under the
//! 1000-line cap.

use std::ffi::OsString;

use crate::config::engine::ComponentsPolicy;

use super::{COMPONENT_CACHE_ENV, COMPONENT_STORE_ENV, RELEASE_BASE_URL_ENV, absolute, text};

/// Fill `policy` from the documented variables: `BASEMIND_OFFLINE` (the global switch, not the
/// grammar-only one), `BASEMIND_COMPONENT_STORE`, `BASEMIND_COMPONENT_CACHE` and
/// `BASEMIND_RELEASE_BASE_URL`.
pub(super) fn apply(lookup: &impl Fn(&str) -> Option<OsString>, offline_all: bool, policy: &mut ComponentsPolicy) {
    policy.offline = offline_all;
    policy.store_dirs = text(lookup, COMPONENT_STORE_ENV)
        .map(|value| {
            std::env::split_paths(&value)
                .map(|path| absolute(path.into_os_string()))
                .collect()
        })
        .unwrap_or_default();
    policy.cache_dir = text(lookup, COMPONENT_CACHE_ENV).map(|value| absolute(value.into()));
    policy.release_base = text(lookup, RELEASE_BASE_URL_ENV);
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;

    use crate::cli::env_config::{
        COMPONENT_CACHE_ENV, COMPONENT_STORE_ENV, GRAMMAR_OFFLINE_ENV, OFFLINE_ENV, RELEASE_BASE_URL_ENV,
        engine_config_from,
    };
    use crate::config::engine::EngineConfig;
    use crate::config::user_settings::UserSettings;

    fn config_of(vars: &[(&str, &str)]) -> EngineConfig {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        engine_config_from(|name| vars.get(name).cloned(), &UserSettings::default()).expect("a valid environment")
    }

    #[test]
    fn only_the_global_offline_variable_keeps_components_offline() {
        let offline = |vars: &[(&str, &str)]| config_of(vars).components.offline;
        assert!(!offline(&[]));
        for word in ["1", "true", " YES ", "on"] {
            assert!(offline(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?} is offline");
        }
        assert!(
            !offline(&[(GRAMMAR_OFFLINE_ENV, "1")]),
            "the grammar switch does not turn component installs off"
        );
    }

    #[test]
    fn the_component_store_cache_and_mirror_variables_are_read() {
        let cwd = std::env::current_dir().unwrap();
        let first = cwd.join("srv").join("components-a");
        let second = cwd.join("srv").join("components-b");
        let joined = std::env::join_paths([&first, &second]).unwrap().into_string().unwrap();
        let cache = cwd.join("var").join("cache").join("bm");
        let config = config_of(&[
            (COMPONENT_STORE_ENV, &joined),
            (COMPONENT_CACHE_ENV, cache.to_str().unwrap()),
            (RELEASE_BASE_URL_ENV, "https://mirror.example/basemind"),
        ]);
        assert_eq!(
            config.components.store_dirs,
            [first, second]
        );
        assert_eq!(config.components.cache_dir.as_deref(), Some(cache.as_path()));
        assert_eq!(
            config.components.release_base.as_deref(),
            Some("https://mirror.example/basemind")
        );
        assert!(
            config_of(&[(COMPONENT_STORE_ENV, " ")])
                .components
                .store_dirs
                .is_empty()
        );
        assert_eq!(config_of(&[]).components.cache_dir, None);
    }
}
