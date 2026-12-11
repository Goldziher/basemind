//! Index-level staleness of an external index (issue #810).
//!
//! The per-document checks live with the ingest ([`crate::intel::scip`]). This module covers the
//! whole index: the sidecar the opt-in runner writes beside it to record the commit it was built
//! from, and the verdict from how far `HEAD` has moved since. The commit distance itself comes from
//! the caller (git is not a dependency of this layer).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What the runner records about an index it produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sidecar {
    /// The commit the index was built from.
    pub head: String,
    /// The indexer program that produced it.
    pub tool: String,
}

/// The sidecar's path for `index`: the index path with `.basemind.json` appended.
pub fn sidecar_path(index: &Path) -> PathBuf {
    let mut name = index.as_os_str().to_owned();
    name.push(".basemind.json");
    PathBuf::from(name)
}

/// Write the sidecar of `index`.
pub fn write_sidecar(index: &Path, sidecar: &Sidecar) -> std::io::Result<()> {
    let text = serde_json::to_string(sidecar).map_err(std::io::Error::other)?;
    std::fs::write(sidecar_path(index), text)
}

/// Read the sidecar of `index`; `None` when it is absent or unreadable.
pub fn read_sidecar(index: &Path) -> Option<Sidecar> {
    let text = std::fs::read_to_string(sidecar_path(index)).ok()?;
    serde_json::from_str(&text).ok()
}

/// How an index stands against `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexStaleness {
    /// Within `max_commits_behind` of `HEAD`.
    Current { commits_behind: u32 },
    /// More than `max_commits_behind` commits behind. Its fresh documents are still used.
    Stale { commits_behind: u32 },
    /// No recorded commit, or the commit is not an ancestor of `HEAD`: only the per-document checks apply.
    Unknown,
}

impl IndexStaleness {
    /// The verdict for an index `commits_behind` commits behind `HEAD` (`None` when unknown).
    pub fn classify(commits_behind: Option<u32>, max_commits_behind: u32) -> Self {
        match commits_behind {
            None => Self::Unknown,
            Some(commits_behind) if commits_behind > max_commits_behind => Self::Stale { commits_behind },
            Some(commits_behind) => Self::Current { commits_behind },
        }
    }

    /// The note `index_status` and `resolution_note` carry; `None` unless stale.
    pub fn note(self, rel: &str) -> Option<String> {
        match self {
            Self::Stale { commits_behind } => Some(format!(
                "external index `{rel}` is {commits_behind} commits behind HEAD; its fresh documents are still used"
            )),
            Self::Current { .. } | Self::Unknown => None,
        }
    }
}

#[cfg(test)]
#[path = "staleness_tests.rs"]
mod tests;
