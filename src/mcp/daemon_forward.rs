//! Scans for a daemon-hosted workspace.
//!
//! The daemon's pool holds the workspace's writer store and the hosted store is a read-only one
//! borrowing its index handle per call, so a hosted scan runs through the pool ([`writer_rescan`]),
//! then serves the file map the pool wrote ([`Workspace::publish_store`]), so the caller sees fresh
//! results without waiting on the passive view watcher. The pool is reached as a concrete type from
//! the session, not through an engine seam (ADR-0042).

#![cfg(all(feature = "comms", any(unix, windows)))]

use std::path::PathBuf;
use std::sync::Arc;

use crate::comms::workspace_pool::{WorkspacePool, WorkspacePoolError};
use crate::engine::EngineError;
use crate::engine::Workspace;
use crate::engine::ops::index::RescanStats;

/// Run a hosted workspace's scan through the daemon's pool on the calling thread, then serve the
/// index it wrote.
///
/// `paths` (with `full == false`) drives an incremental rescan of just those files; `None`/empty or
/// `full` scans the whole working tree. `embed` asks for an
/// [`EmbedMode::Inline`](crate::scanner::EmbedMode::Inline) vector-fill pass so documents and code
/// chunks land in LanceDB; `false` is the fast code-map-only pass. `verify` says the paths were named
/// by a person or an agent (`index_rescan paths`), not seen changing by the watcher: the writer
/// validates the blob of a named file it would skip. The pool reports no per-file skip breakdown, so
/// those counts read 0.
pub(super) fn writer_rescan(
    ws: &Workspace,
    pool: &Arc<WorkspacePool>,
    paths: Option<Vec<PathBuf>>,
    full: bool,
    embed: bool,
    verify: bool,
) -> Result<RescanStats, EngineError> {
    let target = crate::workspace_target::WorkspaceTarget::of(ws);
    let outcome = pool.hosted_rescan(&target, paths, full, embed, verify);
    served_after(ws, pool, &target, outcome)
}

/// [`writer_rescan`] for a call a client waits on, that `cancel` stops too: an `index_rescan` call's
/// own token, tripped when its client gives up on the call, so a pass nobody waits for does not hold
/// the workspace's writer. It preempts the workspace's background passes rather than queueing behind
/// them.
pub(super) fn writer_rescan_until(
    ws: &Workspace,
    pool: &Arc<WorkspacePool>,
    paths: Option<Vec<PathBuf>>,
    full: bool,
    embed: bool,
    verify: bool,
    cancel: &crate::scanner::ScanCancel,
) -> Result<RescanStats, EngineError> {
    let target = crate::workspace_target::WorkspaceTarget::of(ws);
    let outcome = pool.hosted_rescan_until(&target, paths, full, embed, verify, cancel);
    served_after(ws, pool, &target, outcome)
}

/// Serve the index a hosted pass wrote, and report its counts.
fn served_after(
    ws: &Workspace,
    pool: &Arc<WorkspacePool>,
    target: &crate::workspace_target::WorkspaceTarget,
    outcome: Result<(crate::scanner::ScanStats, bool), WorkspacePoolError>,
) -> Result<RescanStats, EngineError> {
    let (stats, cancelled) = match outcome {
        Err(WorkspacePoolError::AfterPartialPass { partial, source }) => {
            // Earlier attempts of the pass committed files before it failed: serve them. ~keep
            if changed_the_index(&partial)
                && let Ok(Some(cache)) = pool.serve_written(ws, target, true)
            {
                super::background::warm_terms(&cache);
            }
            return Err(pool_error("host rescan", *source));
        }
        other => other.map_err(|error| pool_error("host rescan", error))?,
    };
    // A cancelled pass may have flushed a file map whose resolve pass never ran. The session keeps
    // its map until a completed pass, and the caller is told, as on the socket path. ~keep
    if cancelled {
        return Err(EngineError::internal(
            "host rescan cancelled: the call was cancelled or the daemon is draining; files indexed before \
             it stopped stay indexed, retry for the rest",
        ));
    }
    // A pass that changed nothing itself still serves what another pass flushed before this call
    // (a watcher batch that already removed the file this rescan was asked about, whose own publish
    // may not have landed): the map is swapped in only when it differs, since a publish bumps the
    // generations, which invalidates every cursor and cached graph.
    let published = pool
        .serve_written(ws, target, changed_the_index(&stats))
        .map_err(|error| pool_error("reopen read-only store", error))?;
    if let Some(cache) = published {
        super::background::warm_terms(&cache);
    }
    Ok(RescanStats {
        scanned: stats.scanned,
        updated: stats.updated,
        docs_indexed: stats.docs_indexed,
        docs_degraded: stats.docs_degraded,
        docs_text_fallback: stats.docs_text_fallback,
        doc_timeouts: stats.doc_timeouts,
        removed: stats.removed,
        escalated_to_full: stats.escalated_to_full.map(|reason| reason.explain().to_owned()),
        ..RescanStats::default()
    })
}

/// Whether a host rescan that reported `stats` wrote anything the served map must pick up.
fn changed_the_index(stats: &crate::scanner::ScanStats) -> bool {
    stats.updated + stats.removed + stats.docs_indexed + stats.tier_migrated > 0
}

/// A failed pool call as the caller reads it, after `context: `: a store or scan failure is worded as
/// the in-process rescan words it ([`EngineError::settled`]), naming the repair and no host path; any
/// other failure is internal and keeps its text.
pub(super) fn pool_error(context: &str, error: WorkspacePoolError) -> EngineError {
    let wrapped = match error {
        WorkspacePoolError::Store(error) => EngineError::Store(error),
        WorkspacePoolError::Scan(error) => EngineError::Scan(error),
        conflict @ (WorkspacePoolError::IdentityConflict { .. } | WorkspacePoolError::RootConflict { .. }) => {
            EngineError::invalid_argument(conflict.to_string())
        }
        busy @ WorkspacePoolError::Busy { .. } => EngineError::busy(busy.to_string()),
        WorkspacePoolError::AfterPartialPass { source, .. } => return pool_error(context, *source),
        other => EngineError::internal(other.to_string()),
    };
    wrapped.settled().in_context(context)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::scanner::ScanError;
    use crate::store::StoreError;

    #[test]
    fn a_pool_store_or_scan_failure_names_the_repair_and_no_path() {
        let corrupt = pool_error(
            "host rescan",
            WorkspacePoolError::Store(StoreError::CorruptBlob {
                path: PathBuf::from("/home/someone/.local/share/basemind/cache/blobs/v34/ab/cdef"),
            }),
        );
        assert!(matches!(corrupt, EngineError::IndexUnavailable(_)), "{corrupt:?}");
        assert_eq!(
            corrupt.to_string(),
            format!(
                "host rescan: a stored blob is corrupt: {}",
                crate::engine::error::BLOB_REPAIR
            )
        );

        let poisoned = pool_error(
            "host rescan",
            WorkspacePoolError::Scan(ScanError::IndexFault(
                "index handle poisoned: fjall error: Poisoned".to_string(),
            )),
        );
        assert!(matches!(poisoned, EngineError::IndexUnavailable(_)), "{poisoned:?}");
        assert_eq!(
            poisoned.to_string(),
            format!(
                "host rescan: a write to the code index failed, so it takes no more writes: {}",
                crate::engine::error::INDEX_REPAIR
            )
        );
    }

    #[test]
    fn an_unchanged_rescan_does_not_republish_the_map_and_bump_the_cache_generation() {
        let unchanged = crate::scanner::ScanStats {
            scanned: 3,
            skipped_unchanged: 3,
            ..crate::scanner::ScanStats::default()
        };
        assert!(!changed_the_index(&unchanged));
        for changed in [
            crate::scanner::ScanStats {
                updated: 1,
                ..unchanged
            },
            crate::scanner::ScanStats {
                removed: 1,
                ..unchanged
            },
            crate::scanner::ScanStats {
                docs_indexed: 1,
                ..unchanged
            },
        ] {
            assert!(changed_the_index(&changed), "{changed:?}");
        }
    }

    #[test]
    fn any_other_pool_failure_stays_internal() {
        let refused = pool_error(
            "host rescan",
            WorkspacePoolError::RootRefused {
                root: PathBuf::from("/"),
                message: "basemind does not index the filesystem root".to_string(),
            },
        );
        assert!(matches!(refused, EngineError::Internal(_)), "{refused:?}");
        assert_eq!(
            refused.to_string(),
            "host rescan: basemind does not index the filesystem root"
        );
    }
}
