//! `[code_intel.rust_analyzer]`: the opt-in deep mode that resolves Rust `use` paths with
//! rust-analyzer (the `resolver-rust` component, ADR-0063, #842).
//!
//! The deep mode loads a whole Cargo workspace, so it is off by default and bounded by a file count
//! and two time budgets. Every bound that trips leaves the built-in Rust resolution in place. The
//! helper's memory ceiling is `[components.limits] memory_mb`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `[code_intel.rust_analyzer]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RustAnalyzerConfig {
    /// Resolve Rust `use` paths with rust-analyzer, through the `resolver-rust` component. Default
    /// `false`: the deep mode follows `pub use` re-exports and macro-generated items, at the cost of
    /// loading the Cargo workspace into a helper process.
    #[serde(default)]
    pub enabled: bool,
    /// Repositories with more indexed Rust files than this keep the built-in resolution.
    #[serde(default = "RustAnalyzerConfig::default_max_files")]
    #[schemars(range(min = 1))]
    pub max_files: u64,
    /// Seconds the Cargo workspace load may take before the built-in resolution answers instead.
    #[serde(default = "RustAnalyzerConfig::default_load_timeout_secs")]
    #[schemars(range(min = 1))]
    pub load_timeout_secs: u64,
    /// Seconds one batch of lookups may take; the lookups left when it passes use the built-in
    /// resolution.
    #[serde(default = "RustAnalyzerConfig::default_batch_timeout_secs")]
    #[schemars(range(min = 1))]
    pub batch_timeout_secs: u64,
    /// Run `cargo check` for build scripts so generated modules resolve. Executes repository code.
    #[serde(default)]
    pub build_scripts: bool,
    /// Expand procedural macros. Executes repository code.
    #[serde(default)]
    pub proc_macros: bool,
}

impl RustAnalyzerConfig {
    fn default_max_files() -> u64 {
        20_000
    }

    fn default_load_timeout_secs() -> u64 {
        300
    }

    fn default_batch_timeout_secs() -> u64 {
        60
    }
}

impl Default for RustAnalyzerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_files: Self::default_max_files(),
            load_timeout_secs: Self::default_load_timeout_secs(),
            batch_timeout_secs: Self::default_batch_timeout_secs(),
            build_scripts: false,
            proc_macros: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_default_to_off_with_the_documented_budgets() {
        let config = RustAnalyzerConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.max_files, 20_000);
        assert_eq!(config.load_timeout_secs, 300);
        assert_eq!(config.batch_timeout_secs, 60);
        assert!(!config.build_scripts);
        assert!(!config.proc_macros);
    }

    #[test]
    fn should_parse_every_key() {
        let config: RustAnalyzerConfig = toml::from_str(
            "enabled = true\nmax_files = 5\nload_timeout_secs = 6\nbatch_timeout_secs = 7\nbuild_scripts = true\nproc_macros = true\n",
        )
        .expect("a valid table");
        assert_eq!(
            config,
            RustAnalyzerConfig {
                enabled: true,
                max_files: 5,
                load_timeout_secs: 6,
                batch_timeout_secs: 7,
                build_scripts: true,
                proc_macros: true,
            }
        );
    }

    #[test]
    fn should_refuse_an_unknown_key() {
        assert!(toml::from_str::<RustAnalyzerConfig>("enabeld = true\n").is_err());
    }
}
