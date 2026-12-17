//! The configuration a session receives in `Configure`: the host's `[code_intel.rust_analyzer]`
//! table, the repository root the workspace is loaded from, and the `[components.limits]` memory
//! ceiling the session holds itself to.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// Repositories with more indexed Rust files than this skip the deep mode.
pub const DEFAULT_MAX_FILES: u64 = 20_000;

/// Seconds the workspace load may take before the session gives up on it.
pub const DEFAULT_LOAD_TIMEOUT_SECS: u64 = 300;

/// Seconds one batch of lookups may take before its remaining lookups miss.
pub const DEFAULT_BATCH_TIMEOUT_SECS: u64 = 60;

/// `[code_intel.rust_analyzer]`, the engine crate's `RustAnalyzerConfig` as the component reads it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The master switch. Off, the component answers every lookup as a miss.
    pub enabled: bool,
    /// Most indexed Rust files the deep mode loads.
    pub max_files: u64,
    /// Seconds the workspace load may take.
    pub load_timeout_secs: u64,
    /// Seconds one batch may take.
    pub batch_timeout_secs: u64,
    /// Run `cargo check` for build scripts so generated modules resolve.
    pub build_scripts: bool,
    /// Expand procedural macros.
    pub proc_macros: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_files: DEFAULT_MAX_FILES,
            load_timeout_secs: DEFAULT_LOAD_TIMEOUT_SECS,
            batch_timeout_secs: DEFAULT_BATCH_TIMEOUT_SECS,
            build_scripts: false,
            proc_macros: false,
        }
    }
}

/// The time budgets of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budgets {
    /// How long the workspace load may take.
    pub load: Duration,
    /// How long one batch may take.
    pub batch: Duration,
}

impl From<&Settings> for Budgets {
    fn from(settings: &Settings) -> Self {
        Self {
            load: Duration::from_secs(settings.load_timeout_secs),
            batch: Duration::from_secs(settings.batch_timeout_secs),
        }
    }
}

/// What `Configure` carries: the repository root and the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configuration {
    /// The absolute repository root the Cargo workspace is loaded from; `None` when the host sent
    /// none, which leaves the session unable to load.
    pub root: Option<PathBuf>,
    /// The deep-mode settings.
    pub settings: Settings,
    /// The resident-set ceiling of this helper in MiB (`[components.limits] memory_mb`); `None`
    /// leaves the session unmeasured.
    pub memory_mb: Option<u64>,
}

#[derive(Deserialize)]
struct Envelope {
    root: Option<PathBuf>,
    #[serde(default)]
    code_intel: CodeIntel,
    #[serde(default)]
    components: Components,
}

#[derive(Default, Deserialize)]
struct Components {
    #[serde(default)]
    limits: Limits,
}

#[derive(Default, Deserialize)]
struct Limits {
    memory_mb: Option<u64>,
}

#[derive(Default, Deserialize)]
struct CodeIntel {
    #[serde(default)]
    rust_analyzer: Settings,
}

impl Configuration {
    /// Parse the `toml` of a `Configure` request. Keys the component does not read are ignored, so
    /// the host may send the whole effective configuration.
    ///
    /// # Errors
    ///
    /// The TOML is malformed, a `[code_intel.rust_analyzer]` key is unknown or mistyped, or a
    /// numeric budget or the memory ceiling is zero.
    pub fn parse(toml: &str) -> Result<Self, String> {
        let envelope: Envelope =
            toml::from_str(toml).map_err(|error| format!("reading the Configure payload: {error}"))?;
        let settings = envelope.code_intel.rust_analyzer;
        for (key, value) in [
            ("max_files", settings.max_files),
            ("load_timeout_secs", settings.load_timeout_secs),
            ("batch_timeout_secs", settings.batch_timeout_secs),
        ] {
            if value == 0 {
                return Err(format!("[code_intel.rust_analyzer] {key} must be at least 1"));
            }
        }
        let memory_mb = envelope.components.limits.memory_mb;
        if memory_mb == Some(0) {
            return Err("[components.limits] memory_mb must be at least 1".to_owned());
        }
        Ok(Self {
            root: envelope.root,
            settings,
            memory_mb,
        })
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
