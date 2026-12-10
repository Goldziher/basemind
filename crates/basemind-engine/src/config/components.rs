//! `[components]`: which engine helpers a repository may use, and how a missing one behaves
//! (ADR-0063).
//!
//! The repository's file may only *ask*: the operator's environment keeps the last word on where a
//! component may come from (`BASEMIND_OFFLINE`, the cache and store roots in `cli::env_config`), and
//! `install = "never"` narrows what the scan may download. The default enable set is not listed
//! here — a component is attempted when the scan actually needs it, so a Python-free repository
//! never downloads the Python resolver.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether a scan may download a component it needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ComponentInstall {
    /// Install a missing component when a scan needs it.
    #[default]
    Auto,
    /// Never download; a missing component falls back (or fails, per [`ComponentOnMissing`]).
    Never,
}

/// What a scan or query does when a component it needs is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ComponentOnMissing {
    /// Use the engine compiled into the core, and say so in the answer with the install hint.
    #[default]
    Fallback,
    /// Fail the scan or query, naming the component and the install command.
    Fail,
}

/// `[components.limits]`: the per-helper budgets the supervisor enforces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComponentLimitsConfig {
    /// Resident-set ceiling of one helper, in MiB. Unset leaves the helper unmeasured.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub memory_mb: Option<u64>,
    /// Deadline of one call to a helper, in seconds. Unset keeps the supervisor's default.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub deadline_secs: Option<u64>,
}

/// `[components]`: the component policy of this repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComponentsConfig {
    /// Whether a scan may download a component it needs.
    #[serde(default)]
    pub install: ComponentInstall,
    /// What a scan or query does when a component it needs is unavailable.
    #[serde(default)]
    pub on_missing: ComponentOnMissing,
    /// Components to attempt even when nothing in this repository would ask for them. The default
    /// is empty: a component is attempted when the scan needs it, and never otherwise.
    #[serde(default)]
    pub enable: Vec<String>,
    /// Components never to run for this repository, whatever it contains.
    #[serde(default)]
    pub disable: Vec<String>,
    /// Seconds an idle helper stays alive before the supervisor stops it.
    #[serde(default = "ComponentsConfig::default_idle_exit_secs")]
    #[schemars(range(min = 1))]
    pub idle_exit_secs: u64,
    /// Per-helper budgets.
    #[serde(default)]
    pub limits: ComponentLimitsConfig,
}

impl ComponentsConfig {
    fn default_idle_exit_secs() -> u64 {
        300
    }

    /// Whether `component` may run for this repository.
    #[must_use]
    pub fn allows(&self, component: &str) -> bool {
        !self.disable.iter().any(|name| name == component)
    }

    /// Refuse a component named in both lists: the file would otherwise mean two things.
    ///
    /// # Errors
    ///
    /// The first name that appears in `enable` and `disable`, as a load-time message.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(name) = self
            .enable
            .iter()
            .find(|name| self.disable.iter().any(|disabled| disabled == *name))
        {
            return Err(format!(
                "[components] names `{name}` in both `enable` and `disable`; keep it in one list"
            ));
        }
        Ok(())
    }
}

impl Default for ComponentsConfig {
    fn default() -> Self {
        Self {
            install: ComponentInstall::Auto,
            on_missing: ComponentOnMissing::Fallback,
            enable: Vec::new(),
            disable: Vec::new(),
            idle_exit_secs: Self::default_idle_exit_secs(),
            limits: ComponentLimitsConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_refuse_the_same_component_in_enable_and_disable() {
        let config = ComponentsConfig {
            enable: vec!["resolver-python".to_owned()],
            disable: vec!["resolver-python".to_owned()],
            ..ComponentsConfig::default()
        };
        assert!(config.validate().unwrap_err().contains("both `enable` and `disable`"));
    }

    #[test]
    fn should_keep_a_component_out_only_when_disable_names_it() {
        let config = ComponentsConfig {
            disable: vec!["resolver-python".to_owned()],
            ..ComponentsConfig::default()
        };
        assert!(!config.allows("resolver-python"));
        assert!(config.allows("documents"));
    }

    #[test]
    fn should_default_to_auto_install_and_fallback() {
        let config = ComponentsConfig::default();
        assert_eq!(config.install, ComponentInstall::Auto);
        assert_eq!(config.on_missing, ComponentOnMissing::Fallback);
        assert_eq!(config.idle_exit_secs, 300);
        assert!(config.allows("resolver-python"));
    }

    #[test]
    fn should_parse_the_documented_spellings() {
        let config: ComponentsConfig = toml::from_str(
            r#"
            install = "never"
            on_missing = "fail"
            enable = ["resolver-python"]
            disable = ["documents"]
            idle_exit_secs = 60
            [limits]
            memory_mb = 2048
            deadline_secs = 30
            "#,
        )
        .expect("a valid [components] table");
        assert_eq!(config.install, ComponentInstall::Never);
        assert_eq!(config.on_missing, ComponentOnMissing::Fail);
        assert_eq!(config.limits.memory_mb, Some(2048));
        assert_eq!(config.limits.deadline_secs, Some(30));
    }
}
