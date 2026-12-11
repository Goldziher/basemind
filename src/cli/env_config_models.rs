//! The model offline switch, mapped onto [`ModelPolicy::offline`](crate::config::engine::ModelPolicy)
//! beside the rest of the documented environment in `env_config`, and split into its own file to
//! keep that module under the 1000-line cap.

use std::ffi::OsString;

use crate::config::engine::parse_bool;

use super::{HF_HUB_OFFLINE_ENV, text};

/// The Hugging Face client's legacy spelling of its offline switch.
const LEGACY_HF_HUB_OFFLINE_ENV: &str = "HUGGINGFACE_HUB_OFFLINE";

/// Whether model downloads are off: `BASEMIND_OFFLINE` (`offline_all`) or either Hugging Face
/// switch set true. The Hugging Face variables belong to another tool, so a value that is not a
/// boolean counts as unset instead of failing the start.
pub(super) fn offline(lookup: &impl Fn(&str) -> Option<OsString>, offline_all: bool) -> bool {
    offline_all
        || [HF_HUB_OFFLINE_ENV, LEGACY_HF_HUB_OFFLINE_ENV]
            .iter()
            .filter_map(|name| text(lookup, name))
            .any(|value| parse_bool(&value) == Some(true))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;

    use crate::cli::env_config::{HF_HUB_OFFLINE_ENV, OFFLINE_ENV, engine_config_from};
    use crate::config::user_settings::UserSettings;

    fn offline_with(vars: &[(&str, &str)]) -> bool {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        engine_config_from(|name| vars.get(name).cloned(), &UserSettings::default())
            .expect("a valid environment")
            .models
            .offline
    }

    #[test]
    fn models_are_online_unless_a_switch_says_otherwise() {
        assert!(!offline_with(&[]));
        assert!(!offline_with(&[(OFFLINE_ENV, "0")]));
        assert!(!offline_with(&[(HF_HUB_OFFLINE_ENV, "0")]));
        assert!(!offline_with(&[(HF_HUB_OFFLINE_ENV, "maybe")]), "not a boolean: unset");
    }

    #[test]
    fn either_switch_turns_the_models_offline() {
        for word in ["1", "true", " YES ", "on"] {
            assert!(offline_with(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?}");
            assert!(
                offline_with(&[(HF_HUB_OFFLINE_ENV, word)]),
                "{HF_HUB_OFFLINE_ENV}={word:?}"
            );
            assert!(offline_with(&[("HUGGINGFACE_HUB_OFFLINE", word)]), "legacy={word:?}");
        }
    }
}
