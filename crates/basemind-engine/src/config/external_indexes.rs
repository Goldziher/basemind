//! `[code_intel.external_indexes]`: opt-in use of indexes built by a language's own indexer
//! (SCIP, GHC `hiedb`, Swift and Objective-C index stores), which carry compiler-grade definitions
//! and references for the files they cover.
//!
//! Nothing here runs by default. With `enabled = false` no index is read, no artefact is searched
//! for and no process is spawned. An index is used only when it is listed under `index` (or found by
//! `auto_detect`), and an indexer is run only by an explicit `scan --external-indexes` with
//! `run_indexers = true`. The repository's own `basemind.toml` can never turn the runner on or name a
//! command: `run_indexers`, `command` and `args` are dropped from the file layer
//! ([`super::trust::strip_operator_external_index_keys`]), because a cloned repository would
//! otherwise choose the program basemind executes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The on-disk format of an external index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExternalIndexFormat {
    /// A SCIP protobuf index (`index.scip`).
    #[default]
    Scip,
    /// A GHC `hiedb` database, read with the `sqlite3` tool.
    Hiedb,
    /// An Xcode or SwiftPM index store (a directory), read with `c-index-test`.
    Indexstore,
}

impl ExternalIndexFormat {
    /// The lower-case name used in answers and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scip => "scip",
            Self::Hiedb => "hiedb",
            Self::Indexstore => "indexstore",
        }
    }
}

/// One `[[code_intel.external_indexes.index]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalIndexEntry {
    /// The index file, repo-relative or absolute. A path with glob characters (`*`, `?`, `[`)
    /// matches every file it names; the newest match is used.
    #[schemars(length(min = 1))]
    pub path: String,
    /// The index format. Default `scip`.
    #[serde(default)]
    pub format: ExternalIndexFormat,
    /// Languages the index covers (the names `basemind lang` prints). Empty: every language its
    /// documents name.
    #[serde(default)]
    pub languages: Vec<String>,
    /// The program that produces the index. Used only when `run_indexers` is on and the operator,
    /// not the repository, set it. Run directly, never through a shell.
    #[serde(default)]
    pub command: Option<String>,
    /// Arguments of `command`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Largest index file, in MiB. A larger one is skipped with a warning.
    #[serde(default = "ExternalIndexEntry::default_max_mb")]
    #[schemars(range(min = 1))]
    pub max_mb: u64,
}

impl ExternalIndexEntry {
    /// Default per-index size cap, in MiB.
    pub const DEFAULT_MAX_MB: u64 = 2048;

    fn default_max_mb() -> u64 {
        Self::DEFAULT_MAX_MB
    }
}

/// `[code_intel.external_indexes]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalIndexesConfig {
    /// Master switch. Off: no external index is read or searched for and no process is spawned.
    #[serde(default)]
    pub enabled: bool,
    /// With `enabled` and no `index` entries, use the artefacts basemind finds (`index.scip` and
    /// `*.scip` at the root and under `.scip/`, `build/`, `target/`) instead of only reporting them
    /// in `basemind doctor` and `index_status`.
    #[serde(default)]
    pub auto_detect: bool,
    /// Let `basemind scan --external-indexes` run each entry's `command`. Never honoured from the
    /// repository's own `basemind.toml`, and never run by the daemon.
    #[serde(default)]
    pub run_indexers: bool,
    /// An index more than this many commits behind `HEAD` is reported stale; its fresh documents are
    /// still used.
    #[serde(default = "ExternalIndexesConfig::default_max_commits_behind")]
    pub max_commits_behind: u32,
    /// Wall-clock limit of the ingest stage, in seconds. On expiry the edges written so far stay and
    /// the rest of the index degrades to the per-file engines, with the reason recorded.
    #[serde(default = "ExternalIndexesConfig::default_stage_timeout_secs")]
    #[schemars(range(min = 1))]
    pub stage_timeout_secs: u64,
    /// Wall-clock limit of one indexer run, in seconds.
    #[serde(default = "ExternalIndexesConfig::default_indexer_timeout_secs")]
    #[schemars(range(min = 1))]
    pub indexer_timeout_secs: u64,
    /// The indexes to use.
    #[serde(default)]
    pub index: Vec<ExternalIndexEntry>,
}

impl ExternalIndexesConfig {
    fn default_max_commits_behind() -> u32 {
        50
    }
    fn default_stage_timeout_secs() -> u64 {
        300
    }
    fn default_indexer_timeout_secs() -> u64 {
        1800
    }

    /// True for the table as written by default; the serializer skips it so a config that never
    /// mentions external indexes keeps the scan-input digest it had before the table existed.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Cross-field checks the JSON schema cannot express.
    pub fn validate(&self) -> Result<(), String> {
        for (position, entry) in self.index.iter().enumerate() {
            if entry.path.trim().is_empty() {
                return Err(format!(
                    "[[code_intel.external_indexes.index]] #{}: path must not be empty",
                    position + 1
                ));
            }
            if entry
                .command
                .as_deref()
                .is_some_and(|command| command.trim().is_empty())
            {
                return Err(format!(
                    "[[code_intel.external_indexes.index]] #{}: command must not be empty",
                    position + 1
                ));
            }
            if entry.command.is_none() && !entry.args.is_empty() {
                return Err(format!(
                    "[[code_intel.external_indexes.index]] #{}: args need a command",
                    position + 1
                ));
            }
        }
        Ok(())
    }
}

impl Default for ExternalIndexesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_detect: false,
            run_indexers: false,
            max_commits_behind: Self::default_max_commits_behind(),
            stage_timeout_secs: Self::default_stage_timeout_secs(),
            indexer_timeout_secs: Self::default_indexer_timeout_secs(),
            index: Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "external_indexes_tests.rs"]
mod tests;
