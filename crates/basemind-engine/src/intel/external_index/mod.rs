//! External indexes: opt-in use of indexes built by a language's own indexer (issue #809).
//!
//! An index is the output of a compiler-grade tool (`scip-go`, `scip-typescript`, ...) that needs the
//! language toolchain and a build, so nothing here runs by default. The submodules are the
//! pieces the config surface needs, none of which reads the environment (the caller passes the
//! `PATH` directories) or spawns anything on its own:
//!
//! - [`discover`] finds artefacts on disk and resolves the configured entries.
//! - [`toolchain`] names, per family, the indexer, its build inputs and the command that would
//!   produce an index, and reports which of them are present.
//! - [`prepare`] checks what an indexer needs beyond its binary (a compilation database for
//!   `scip-clang`, a Sorbet-style input for `scip-ruby`) and names the fix.
//! - [`release`] pins the downloadable indexer releases and plans a download under the offline and
//!   mirror rules.
//! - [`run`] is the opt-in runner behind `scan --external-indexes`: a child process under a
//!   wall-clock limit, its output captured to a log and its output path checked.
//! - [`runner`] plans one command per configured entry (its `command`, or its family's preset) and
//!   runs them, recording the commit each index was built from.
//! - [`record`] is what the last ingest of an index left, for the next scan and `index_status`.
//! - [`staleness`] holds the index-level staleness rules (age against the sources, commits behind).
//!
//! With the default configuration none of them is called, which the tests assert.

pub mod discover;
pub mod prepare;
pub mod record;
pub mod release;
pub mod run;
pub mod runner;
pub mod staleness;
pub mod toolchain;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::{ExternalIndexEntry, ExternalIndexFormat, ExternalIndexesConfig};

const BYTES_PER_MB: u64 = 1024 * 1024;

/// What became of one configured or detected index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexStatus {
    /// The file exists and is within its size cap.
    Usable,
    /// No file matches the entry's path.
    Missing,
    /// The file is larger than the entry's `max_mb`; it is skipped.
    TooLarge { size_bytes: u64, max_bytes: u64 },
}

impl IndexStatus {
    /// The warning `index_status` and `doctor` print for an index that cannot be used; `None` when usable.
    pub fn warning(&self, rel: &str) -> Option<String> {
        match self {
            Self::Usable => None,
            Self::Missing => Some(format!(
                "external index `{rel}` does not exist; run your indexer to create it"
            )),
            Self::TooLarge { size_bytes, max_bytes } => Some(format!(
                "external index `{rel}` is {} MiB, over its max_mb of {} MiB; it is skipped",
                size_bytes / BYTES_PER_MB,
                max_bytes / BYTES_PER_MB
            )),
        }
    }
}

/// One index the configuration names, resolved against the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIndex {
    /// The entry's path as written (repo-relative or absolute), or the repo-relative path of a detected artefact.
    pub rel: String,
    /// The file the entry resolved to; the entry's literal path when nothing matched.
    pub path: PathBuf,
    pub format: ExternalIndexFormat,
    /// Languages the entry limits the index to; empty for all.
    pub languages: Vec<String>,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
    pub max_bytes: u64,
    pub status: IndexStatus,
    /// True for an artefact found by `auto_detect` rather than listed.
    pub detected: bool,
}

/// The indexes `config` selects for the repository at `root`: the listed entries, or with none listed and
/// `auto_detect` on, the artefacts [`discover::discover`] finds. Empty, and the disk untouched, unless
/// `enabled`.
pub fn resolve_configured(root: &Path, config: &ExternalIndexesConfig) -> Vec<ResolvedIndex> {
    if !config.enabled {
        return Vec::new();
    }
    if !config.index.is_empty() {
        return config.index.iter().map(|entry| resolve_entry(root, entry)).collect();
    }
    if !config.auto_detect {
        return Vec::new();
    }
    discover::discover(root)
        .into_iter()
        .map(|artefact| ResolvedIndex {
            rel: artefact.rel,
            path: artefact.path,
            format: artefact.format,
            languages: Vec::new(),
            size_bytes: artefact.size_bytes,
            modified: artefact.modified,
            max_bytes: ExternalIndexEntry::DEFAULT_MAX_MB * BYTES_PER_MB,
            status: IndexStatus::Usable,
            detected: true,
        })
        .map(|mut index| {
            if index.size_bytes > index.max_bytes {
                index.status = IndexStatus::TooLarge {
                    size_bytes: index.size_bytes,
                    max_bytes: index.max_bytes,
                };
            }
            index
        })
        .collect()
}

/// Whether any of the repo-relative `rels` is a configured index, or inside one (an index store is a
/// directory). What the watcher asks to know whether an index was rebuilt under it. Nothing is read
/// from the disk unless `config` is enabled.
pub fn touches_configured_index(root: &Path, config: &ExternalIndexesConfig, rels: &[String]) -> bool {
    !touched_configured_indexes(root, config, rels).is_empty()
}

/// The repo-relative `rels` that are a configured index, or inside one. The watcher forwards these even
/// though no scan indexes them (a `.scip` or `.hiedb` file is not source, and is usually gitignored).
/// Resolves the configuration once for all of `rels`; nothing is read unless `config` is enabled.
pub fn touched_configured_indexes(root: &Path, config: &ExternalIndexesConfig, rels: &[String]) -> Vec<String> {
    let relatives: Vec<String> = resolve_configured(root, config)
        .iter()
        .filter_map(|index| index.path.strip_prefix(root).ok())
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .collect();
    rels.iter()
        .filter(|rel| {
            relatives.iter().any(|relative| {
                *rel == relative
                    || rel
                        .strip_prefix(relative.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        })
        .cloned()
        .collect()
}

/// The absolute `dropped` event paths that are a configured external index or inside one. The watcher's
/// path filter drops a `.scip` or `.hiedb` file as unindexable (not source, usually gitignored); a
/// rebuilt index must still reach the scan, which re-ingests it.
pub fn rebuilt_index_paths(root: &Path, config: &ExternalIndexesConfig, dropped: &[PathBuf]) -> Vec<PathBuf> {
    if !config.enabled || dropped.is_empty() {
        return Vec::new();
    }
    let rels: Vec<String> = dropped
        .iter()
        .filter_map(|p| p.strip_prefix(root).ok())
        .filter(|rel| rel.components().all(|c| c.as_os_str() != crate::config::BASEMIND_DIR))
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .collect();
    touched_configured_indexes(root, config, &rels)
        .into_iter()
        .map(|rel| root.join(rel))
        .collect()
}

fn resolve_entry(root: &Path, entry: &ExternalIndexEntry) -> ResolvedIndex {
    let max_bytes = entry.max_mb.saturating_mul(BYTES_PER_MB);
    let matched = match entry.format {
        ExternalIndexFormat::Indexstore => discover::match_store_dir(root, &entry.path),
        ExternalIndexFormat::Scip | ExternalIndexFormat::Hiedb => discover::match_entry_path(root, &entry.path),
    };
    let (path, size_bytes, modified) = match &matched {
        Some(found) => (found.path.clone(), found.size_bytes, found.modified),
        None => (root.join(&entry.path), 0, None),
    };
    let status = match matched {
        None => IndexStatus::Missing,
        Some(_) if size_bytes > max_bytes => IndexStatus::TooLarge { size_bytes, max_bytes },
        Some(_) => IndexStatus::Usable,
    };
    ResolvedIndex {
        rel: entry.path.clone(),
        path,
        format: entry.format,
        languages: entry.languages.clone(),
        size_bytes,
        modified,
        max_bytes,
        status,
        detected: false,
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
