//! Workspace-registry and rescan handlers for the [`Broker`](super::Broker). Split out of
//! `daemon.rs` to keep it under the 1000-line `rust-max-lines` cap; this is a second `impl Broker`
//! block and the request dispatch stays in `daemon.rs`.

#![allow(
    clippy::result_large_err,
    reason = "WorkspacePoolError carries the engine's store and scan errors, which exceed clippy's 128-byte limit on Windows"
)]

use super::*;

use crate::comms::scan_slots::{on_blocking_slot_unless, rescan_slots};

impl Broker {
    /// Scan/rescan a workspace on the sole-writer pool. The scan is CPU-bound, so it runs on a
    /// blocking thread while the reactor keeps serving other links. A scan/store error becomes a
    /// `CommsResponse::Error` (never a torn link). Held under a [`WorkGuard`] while its client
    /// waits: the caller is attached by a plain link only, which does not make the daemon refuse
    /// `Stop`.
    ///
    /// `gone` is cancelled when the client hangs up (its own request timeout included). The scan then
    /// stops at its next per-file check, or never starts when it was still queued for a slot: nobody
    /// is waiting for the answer, and left running it would hold a scan slot (so the retry the client
    /// sends queues behind it). From the hang-up on it no longer counts as work, so a `Stop` is not
    /// refused as `daemon_busy` for a pass no client waits on while its resolve lane winds down.
    #[allow(
        clippy::too_many_arguments,
        reason = "the forwarded request's fields: workspace, ids, paths, the three scan switches"
    )]
    pub(super) async fn on_rescan(
        &self,
        root: std::path::PathBuf,
        workspace_id: Option<String>,
        group_id: Option<String>,
        paths: Option<Vec<std::path::PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        gone: &CancellationToken,
    ) -> CommsResponse {
        self.mark_active().await;
        // The ids are validated before the scan reaches the pool, so a bad one is an error the
        // caller can correct rather than an open failure halfway through.
        let target = match crate::workspace_target::WorkspaceTarget::with_ids(
            &root,
            workspace_id.as_deref(),
            group_id.as_deref(),
        ) {
            Ok(target) => target,
            Err(error) => {
                return CommsResponse::Error {
                    code: "invalid_identity".to_string(),
                    message: error.to_string(),
                };
            }
        };
        // A tripped scan token means the daemon is draining (every drain route cancels first, ~keep
        // and the token never un-trips). Launching a scan now would only produce a doomed ~keep
        // partial pass that defeats coalescing — refuse instead; the client retries against ~keep
        // the next daemon. ~keep
        // The scan counts as work while its client waits, so a `Stop` is refused instead of ~keep
        // cancelling it under that client. Taken under the registry lock, where `on_stop` reads the ~keep
        // count and starts the drain: a rescan either is counted before that read or sees the drain. ~keep
        let mut working = Some({
            let registry = self.registry.lock().await;
            let draining = matches!(registry.state, LifecycleState::Draining | LifecycleState::Stopped);
            if draining || self.scan_cancel.is_cancelled() {
                return CommsResponse::Error {
                    code: "rescan_draining".to_string(),
                    message: "daemon draining; rescan refused (retry against the next daemon)".to_string(),
                };
            }
            self.begin_work()
        });
        let pool = Arc::clone(&self.workspaces);
        let cancel = self.scan_cancel.child();
        let install_target = target.clone();
        let started = Instant::now();
        let scan_cancel = cancel.clone();
        // A scan still queued for a slot when its client hangs up never runs. ~keep
        let scan = on_blocking_slot_unless(rescan_slots(), gone.clone().cancelled_owned(), move || {
            pool.rescan_as(&target, paths, full, embed, verify, &scan_cancel)
        });
        tokio::pin!(scan);
        let joined = tokio::select! {
            joined = &mut scan => joined,
            () = gone.cancelled() => {
                // Nobody waits for this pass any more: it stops at its next check, and until then it ~keep
                // must not keep a `Stop` refused. The drain a stop starts cancels it as SIGTERM does. ~keep
                cancel.cancel();
                drop(working.take());
                scan.await
            }
        };
        let Some(joined) = joined else {
            return CommsResponse::Error {
                code: "rescan_cancelled".to_string(),
                message: "the client hung up before a scan slot was free; nothing was scanned".to_string(),
            };
        };
        match joined {
            // A cancelled pass committed only part of the tree — surface it as an error so no ~keep
            // client mistakes the partial index for a completed rescan. ~keep
            Ok(Ok((_, true))) => CommsResponse::Error {
                code: "rescan_cancelled".to_string(),
                message: "daemon draining; partial scan committed".to_string(),
            },
            Ok(Ok((stats, false))) => {
                // The scan answered from the built-in engine where a component was missing. The
                // daemon's scans never wait on a download, so the install and the language-scoped
                // re-resolve run behind this answer (`wire::set_background_installs`).
                self.workspaces.spawn_component_install(&install_target);
                CommsResponse::Rescanned {
                    scanned: stats.scanned,
                    updated: stats.updated,
                    docs_indexed: stats.docs_indexed,
                    docs_degraded: stats.docs_degraded,
                    docs_text_fallback: stats.docs_text_fallback,
                    doc_timeouts: stats.doc_timeouts,
                    removed: stats.removed,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    escalated_to_full: stats.escalated_to_full.map(|reason| reason.explain().to_owned()),
                }
            }
            Ok(Err(
                conflict @ (crate::comms::workspace_pool::WorkspacePoolError::IdentityConflict { .. }
                | crate::comms::workspace_pool::WorkspacePoolError::RootConflict { .. }),
            )) => CommsResponse::Error {
                code: "invalid_identity".to_string(),
                message: conflict.to_string(),
            },
            Ok(Err(busy @ crate::comms::workspace_pool::WorkspacePoolError::Busy { .. })) => CommsResponse::Error {
                code: "rescan_busy".to_string(),
                message: busy.to_string(),
            },
            Ok(Err(error)) => CommsResponse::Error {
                code: "rescan_failed".to_string(),
                message: error.to_string(),
            },
            Err(join) => CommsResponse::Error {
                code: "rescan_panicked".to_string(),
                message: join.to_string(),
            },
        }
    }

    /// Report the daemon's currently-hot workspaces for the statusline.
    pub(super) fn on_accessed_paths(&self) -> CommsResponse {
        CommsResponse::Accessed {
            workspaces: self.workspaces.accessed(),
        }
    }

    /// List every registered workspace in the machine registry, reconciled with the disk first.
    pub(super) async fn on_workspaces_list(&self) -> CommsResponse {
        let workspaces = self.refreshed_registry(None, MachineRegistry::workspaces).await;
        CommsResponse::Workspaces { workspaces }
    }

    /// List a registered repo's worktrees, reconciled with the repository first. An unknown repo id
    /// yields an empty list.
    pub(super) async fn on_worktrees_list(&self, repo_id: String) -> CommsResponse {
        let id = repo_id.clone();
        let worktrees = self
            .refreshed_registry(Some(repo_id), move |registry| registry.worktrees(&id))
            .await;
        CommsResponse::Worktrees { worktrees }
    }

    /// List a registered repo's local branches, reconciled with the repository first. An unknown
    /// repo id yields an empty list.
    pub(super) async fn on_branches_list(&self, repo_id: String) -> CommsResponse {
        let id = repo_id.clone();
        let branches = self
            .refreshed_registry(Some(repo_id), move |registry| registry.branches(&id))
            .await;
        CommsResponse::Branches { branches }
    }

    /// Drop machine-registry rows whose on-disk path is gone, returning how many were removed.
    ///
    /// The registry is append-only by construction: a row is written when a workspace registers and
    /// nothing ever retires it, so every throwaway checkout and test tempdir stays forever and buries
    /// the live repos `workspace workspaces` exists to surface. Called from the daemon's periodic
    /// maintenance pass; a failure is logged and reported as zero rather than propagated, because a
    /// prune is opportunistic housekeeping and must never take the daemon down.
    pub async fn prune_missing_registry_rows(&self) -> usize {
        match self.registry_blocking(|registry| registry.prune_missing()).await {
            Ok(removed) => removed,
            Err(error) => {
                tracing::warn!(%error, "comms: machine registry prune failed");
                0
            }
        }
    }
}
