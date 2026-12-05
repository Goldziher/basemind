//! The optional per-workspace byte caps of the cache sweep and the scan.
//!
//! The cache budget is one machine-wide number, so a single very large repository can push every
//! other workspace out. An operator can bound the index and the vector stores of each workspace
//! instead ([`WorkspaceCaps`], from `BASEMIND_WORKSPACE_MAX_INDEX_MB` /
//! `BASEMIND_WORKSPACE_MAX_VECTOR_MB`, else `[cache] workspace_max_index_mb` /
//! `workspace_max_vector_mb` in the user settings file, never from a repository's `basemind.toml`).
//! Both are off by default, and without them nothing here measures or changes anything.
//!
//! A cap bounds the workspace's own index state and its vector stores, not the blob store: blobs are
//! one content-addressed store shared by every workspace and worktree, and stay outside the caps. The
//! repository group's index and retrieval stores are shared by the group's worktrees and are counted
//! for each of them.
//!
//! The budget pass uses the caps to order its victims: a workspace over its own cap is evicted
//! before any workspace within its own, whatever their ages.

use std::path::Path;

use crate::store::VIEWS_DIR;
use crate::store_gc::{GcError, dir_size};

/// Environment variable holding a workspace's index cap in MiB. Unset, blank, `0` or unparseable
/// means no cap (blank falls back to the user settings' `[cache] workspace_max_index_mb`).
pub const WORKSPACE_MAX_INDEX_ENV: &str = "BASEMIND_WORKSPACE_MAX_INDEX_MB";

/// Environment variable holding a workspace's vector-store cap in MiB. Unset, blank, `0` or
/// unparseable means no cap (blank falls back to the user settings' `[cache] workspace_max_vector_mb`).
pub const WORKSPACE_MAX_VECTOR_ENV: &str = "BASEMIND_WORKSPACE_MAX_VECTOR_MB";

const MIB: u64 = 1024 * 1024;

/// A cap in bytes as an operator reads it: whole MiB when it is one, else the byte count. Used in
/// the partial-scan message and the scan's log line, so a sub-MiB test cap does not read as `0 MiB`.
pub fn render_cap(bytes: u64) -> String {
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// A cap in bytes from an environment value in MiB: `None` for no value, a blank one, `0`, or one
/// that is not a number.
pub fn cap_bytes_from(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|mib| *mib > 0)
        .map(|mib| mib.saturating_mul(MIB))
}

/// The byte caps one workspace is held to; each is `None` when unset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceCaps {
    /// Cap on the workspace's views and its repository group's code index.
    pub index_bytes: Option<u64>,
    /// Cap on the workspace's vector stores and its repository group's retrieval stores.
    pub vector_bytes: Option<u64>,
}

impl WorkspaceCaps {
    /// No cap: the sweep measures nothing and orders workspaces as it always has.
    pub const NONE: Self = Self {
        index_bytes: None,
        vector_bytes: None,
    };

    /// The caps of the installed engine configuration.
    pub fn current() -> Self {
        crate::config::engine::with(|config| Self {
            index_bytes: config.gc.workspace_max_index_bytes,
            vector_bytes: config.gc.workspace_max_vector_bytes,
        })
    }

    /// Whether either cap is set.
    pub fn is_set(self) -> bool {
        self.index_bytes.is_some() || self.vector_bytes.is_some()
    }

    /// Whether `usage` is past a cap that is set.
    pub fn exceeded_by(self, usage: WorkspaceUsage) -> bool {
        self.index_bytes.is_some_and(|cap| usage.index_bytes > cap)
            || self.vector_bytes.is_some_and(|cap| usage.vector_bytes > cap)
    }
}

/// What a workspace holds that the caps bound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceUsage {
    /// Bytes of `views/` and the group's code index.
    pub index_bytes: u64,
    /// Bytes of `lance/` and the group's retrieval stores.
    pub vector_bytes: u64,
}

/// Measure the workspace cache dir `basemind_dir`, the way `cache stats` counts the same parts.
pub fn workspace_usage(basemind_dir: &Path) -> Result<WorkspaceUsage, GcError> {
    let mut usage = WorkspaceUsage {
        index_bytes: dir_size(&basemind_dir.join(VIEWS_DIR))?,
        vector_bytes: dir_size(&basemind_dir.join("lance"))?,
    };
    if let Some(group) = crate::store_layout::group_dir_of(basemind_dir) {
        usage.index_bytes += dir_size(&crate::store_layout::group_index_path_in(&group))?;
        usage.vector_bytes += dir_size(&group.join(crate::store_layout::GROUP_LANCE_DIR))?
            + dir_size(&group.join(crate::store_layout::GROUP_CODE_LANCE_DIR))?;
    }
    Ok(usage)
}

/// Whether the workspace cache dir `basemind_dir` is past a cap in `caps`. A workspace that cannot
/// be measured counts as within its caps: the sweep orders it as it would without caps.
pub fn is_over_cap(basemind_dir: &Path, caps: WorkspaceCaps) -> bool {
    caps.is_set()
        && workspace_usage(basemind_dir)
            .map(|usage| caps.exceeded_by(usage))
            .unwrap_or(false)
}

#[cfg(test)]
#[path = "store_gc_workspace_cap_tests.rs"]
mod tests;
