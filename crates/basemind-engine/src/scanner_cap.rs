//! The scan-time half of the per-workspace byte caps (issue #562).
//!
//! The cache sweep orders its victims by [`WorkspaceCaps`], but ordering only decides which
//! workspace goes first: a single very large repository still grows unbounded until a sweep runs.
//! This module bounds the growth where it happens. A full pass measures the workspace's index bytes
//! once, before the drive, then charges every file's staged index rows to a running total. When the
//! total would pass the cap the pass trips a stop that is checked at each candidate, so the rows
//! already committed are kept, the remaining candidates are skipped, and the scan ends partial
//! through the ordinary [`ScanHealth::partial`] record (which names the cap).
//!
//! The charge is the writer's own staged-byte count per file boundary — the same ledger the memory
//! ceiling reads — so the check costs one atomic add and compare per file, never a directory walk.
//! A cap that is set is measured once per pass, which is also where the repository group's index is
//! counted once for the group rather than once per worktree.
//!
//! Vector stores are left out first: when the index cap is hit, or the vector cap is already
//! exceeded, the pass leaves the owed rows owed instead of writing them. The resolve pass comes
//! next (a cut pass returns before it), and the code map last — the cap only cuts what the drive
//! would otherwise keep adding. See ADR-0061.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::store_gc_workspace_cap::{WorkspaceCaps, workspace_usage};

/// One pass's progress against a workspace's index cap.
pub struct ScanCap {
    caps: WorkspaceCaps,
    /// The workspace's index bytes (`views/` plus the group's code index) as the pass found them.
    base_index_bytes: u64,
    /// Index bytes this pass has staged so far, summed over every worker boundary.
    charged_index_bytes: AtomicU64,
    /// Set once the running total passes the cap; every later candidate is skipped.
    hit: AtomicBool,
    /// The reason a hit records, built once so the scan body can name the cap in the sidecar.
    reason: std::sync::OnceLock<String>,
}

impl ScanCap {
    /// [`Self::for_workspace`] with explicit caps, for the tests and for a caller that holds the
    /// operator's settings already.
    pub(crate) fn with_caps(basemind_dir: &Path, caps: WorkspaceCaps) -> Option<Arc<Self>> {
        if !caps.is_set() {
            return None;
        }
        let usage = match workspace_usage(basemind_dir) {
            Ok(usage) => usage,
            Err(error) => {
                tracing::warn!(
                    workspace = %basemind_dir.display(),
                    %error,
                    "workspace byte cap: usage could not be measured; the pass runs uncapped"
                );
                return None;
            }
        };
        let cap = Self {
            caps,
            base_index_bytes: usage.index_bytes,
            charged_index_bytes: AtomicU64::new(0),
            hit: AtomicBool::new(caps.index_bytes.is_some_and(|cap| usage.index_bytes > cap)),
            reason: std::sync::OnceLock::new(),
        };
        if cap.hit.load(Ordering::Relaxed) {
            cap.record_hit();
        }
        Some(Arc::new(cap))
    }

    /// Whether the pass must stop adding index rows.
    pub(crate) fn is_hit(&self) -> bool {
        self.hit.load(Ordering::Relaxed)
    }

    /// Charge `bytes` of index rows this pass staged. Cheap enough for every file boundary: an
    /// atomic add and a compare, and nothing at all when no index cap is set.
    pub(crate) fn charge_index(&self, bytes: u64) {
        let Some(cap) = self.caps.index_bytes else {
            return;
        };
        if self.is_hit() {
            return;
        }
        let charged = self
            .charged_index_bytes
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        if self.base_index_bytes.saturating_add(charged) > cap {
            self.hit.store(true, Ordering::Relaxed);
            self.record_hit();
        }
    }

    /// Whether the pass may write this scan's owed vector rows. The index cap outranks the vector
    /// cap: a pass cut short writes no rows at all, so the drive's work is not duplicated by a
    /// vector flush the next pass must redo anyway. A vector cap that is already exceeded leaves
    /// the owed set intact for a later pass.
    pub(crate) fn may_write_vectors(&self, basemind_dir: &Path) -> bool {
        if self.is_hit() {
            return false;
        }
        let Some(cap) = self.caps.vector_bytes else {
            return true;
        };
        match workspace_usage(basemind_dir) {
            Ok(usage) if usage.vector_bytes > cap => {
                tracing::warn!(
                    vector_bytes = usage.vector_bytes,
                    cap_bytes = cap,
                    "workspace vector store past its cap; this pass leaves its owed vector rows for a later one"
                );
                false
            }
            Ok(_) => true,
            Err(_) => true,
        }
    }

    /// The partial-scan reason when the index cap stopped the pass, naming the cap and the setting
    /// that raises it.
    pub(crate) fn reason(&self) -> Option<String> {
        self.is_hit().then(|| {
            self.reason
                .get_or_init(|| {
                    let cap = self.caps.index_bytes.unwrap_or_default();
                    format!(
                        "workspace index cap of {cap} bytes ({}) reached; raise {} and rescan",
                        crate::store_gc_workspace_cap::render_cap(cap),
                        crate::store_gc_workspace_cap::WORKSPACE_MAX_INDEX_ENV
                    )
                })
                .clone()
        })
    }

    fn record_hit(&self) {
        let _ = self.reason();
        tracing::warn!(
            cap_bytes = self.caps.index_bytes.unwrap_or_default(),
            base_bytes = self.base_index_bytes,
            "workspace index cap reached; the scan stops adding rows and ends partial"
        );
    }

    /// The index bytes the pass has charged so far (its growth estimate).
    #[cfg(test)]
    pub(crate) fn charged_index_bytes(&self) -> u64 {
        self.charged_index_bytes.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "scanner_cap_tests.rs"]
mod tests;
