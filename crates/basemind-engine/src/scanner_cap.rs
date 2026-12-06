//! The scan-time half of the per-workspace byte caps (issue #562).
//!
//! The cache sweep orders its victims by [`WorkspaceCaps`], but ordering only decides which
//! workspace goes first: a single very large repository still grows unbounded until a sweep runs.
//! This module bounds the growth where it happens. A full pass measures the workspace's index bytes
//! once, before the drive, then charges every file's staged index rows to a running total. When the
//! total would pass the cap the pass trips a stop that is checked at each candidate, so the rows
//! already committed are kept, the remaining candidates are skipped, and the scan ends partial
//! through the ordinary [`crate::store_layout::ScanHealth::partial`] record (which names the cap).
//!
//! The charge is the writer's own staged-byte count per file boundary — the same ledger the memory
//! ceiling reads — so the check costs one atomic add and compare per file, never a directory walk.
//! A cap that is set is measured before the pass, again after the code map is written, and once
//! after the resolve pass: the file map rewrite and the resolve rows are part of the index the cap
//! bounds, so a pass that finishes the drive just under the cap cannot end far over it. The
//! repository group's index is counted once for the group rather than once per worktree.
//!
//! The index cap outranks everything the pass would write next: a drive stopped at it returns
//! before the resolve pass and leaves the owed vector rows owed. A vector cap that is already
//! exceeded is narrower — it declines the owed vector flush at the end, while the code map and the
//! resolve pass still run (the vector stores are filled by the background embedding pass, so the
//! scan can only decline to add rows, not bound a store it does not fill). See ADR-0061.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::store_gc_workspace_cap::{WorkspaceCaps, workspace_usage};

/// One pass's progress against a workspace's index cap.
pub struct ScanCap {
    caps: WorkspaceCaps,
    /// The workspace whose bytes the cap bounds, kept so the pass can re-measure after a phase whose
    /// writes it cannot charge file by file (the code map rewrite, the resolve pass).
    basemind_dir: PathBuf,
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
            basemind_dir: basemind_dir.to_path_buf(),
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
    ///
    /// Every committed file's rows are charged, including the file whose boundary flipped the cap:
    /// the bytes are added before the compare, and a later file in the same in-flight batch still
    /// adds its bytes. That is what lets `done` mean "in the code map" rather than "committed
    /// after an uncharged tail".
    pub(crate) fn charge_index(&self, bytes: u64) {
        let Some(cap) = self.caps.index_bytes else {
            return;
        };
        let charged = self
            .charged_index_bytes
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        if self.base_index_bytes.saturating_add(charged) > cap && !self.is_hit() {
            self.hit.store(true, Ordering::Relaxed);
            self.record_hit();
        }
    }

    /// Re-measure the workspace against the cap after a phase that writes outside the per-file
    /// ledger (the file-map rewrite, the resolve pass) and report whether the pass is over.
    pub(crate) fn remeasure(&self) -> bool {
        if self.is_hit() {
            return true;
        }
        let Some(cap) = self.caps.index_bytes else {
            return false;
        };
        match workspace_usage(&self.basemind_dir) {
            Ok(usage) if usage.index_bytes > cap => {
                self.hit.store(true, Ordering::Relaxed);
                self.record_hit();
                true
            }
            Ok(_) => false,
            Err(error) => {
                tracing::warn!(%error, "workspace byte cap: usage could not be re-measured; the pass continued");
                false
            }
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

/// How many of this pass's candidates the file map actually holds. A cap can stop a pass that
/// indexes nothing at all (its predecessor already filled the cap), so the pass's own seen count
/// would report zero coverage and hide the files the index does hold. Used for the cap stop's
/// `partial_scan.done`, whose meaning is "files in the code map", not "files this pass touched".
pub(crate) fn covered_candidates(store: &crate::store::Store, candidates: &[String]) -> usize {
    let indexed: ahash::AHashSet<&str> = store
        .index
        .files
        .keys()
        .filter_map(crate::path::RelPath::as_str)
        .collect();
    candidates.iter().filter(|rel| indexed.contains(rel.as_str())).count()
}

/// The partial health a cap stop records: the reason, the coverage the file map reached, and the
/// candidates this pass saw.
pub(crate) fn partial_health(
    store: &crate::store::Store,
    reason: String,
    candidates: &[String],
) -> crate::store_layout::ScanHealth {
    crate::store_layout::ScanHealth::partial(reason, covered_candidates(store, candidates), candidates.len())
}

/// Record a pass stopped at the workspace index cap: the status sidecar names the cap and the
/// coverage the file map reached, and the owed vector rows stay owed for a later pass.
pub(crate) fn record_cap_stop(store: &mut crate::store::Store, reason: String, candidates: &[String]) {
    let health = partial_health(store, reason, candidates);
    store.mark_status_health(&health);
    leave_vectors_owed(store);
}

/// Persist the owed vector set a cap stop leaves for a later pass.
pub(crate) fn leave_vectors_owed(store: &mut crate::store::Store) {
    if let Err(error) = store.pending_vectors.persist(&store.view_dir) {
        tracing::warn!(%error, "could not record the vector rows the cap left owed");
    }
}

/// Charge the code-map rewrite this pass wrote and, when it takes the pass over the cap, record the
/// stop. Returns true when the pass ended here.
pub(crate) fn charge_file_map(
    store: &mut crate::store::Store,
    cap: &ScanCap,
    candidates: &[String],
    growth: u64,
) -> bool {
    cap.charge_index(growth);
    let Some(reason) = cap.reason() else {
        return false;
    };
    record_cap_stop(store, reason, candidates);
    true
}

/// Re-measure after the resolve pass and, when it took the index over the cap, record the stop.
pub(crate) fn cap_took_index_over(store: &mut crate::store::Store, cap: &ScanCap, candidates: &[String]) -> bool {
    if !cap.remeasure() {
        return false;
    }
    if let Some(reason) = cap.reason() {
        record_cap_stop(store, reason, candidates);
    }
    true
}

#[cfg(test)]
#[path = "scanner_cap_tests.rs"]
mod tests;
