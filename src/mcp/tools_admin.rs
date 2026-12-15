//! The index verb tools of `BasemindServer`: `index_status` and `index_rescan` (ADR-0018).
//!
//! `index_rescan` is the only code tool that writes. Telemetry has no MCP tool and is reached
//! through `basemind admin telemetry`; the cache operations run offline in `basemind cache …`. See
//! `tools.rs` for the shim contract.

use rmcp::ErrorData as McpError;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::tool;

use super::BasemindServer;
use super::strict::Strict;
use super::types_tools::{IndexRescanParams, IndexStatusParams};
use crate::engine::Workspace;
use crate::engine::ops::index::RescanProgress;
use crate::engine::types::index::StatusResponse;

#[rmcp::tool_router(vis = "pub(super)", router = "tool_router_admin")]
impl BasemindServer {
    #[tool(
        title = "Index status",
        description = "Use when a result is unexpectedly empty or says \"not indexed\": reports \
        files indexed per language, whether a scan is running or the index is degraded, the cache \
        directory, and the branch and HEAD. \
        Example: {}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn index_status(
        &self,
        Parameters(args): Parameters<Strict<IndexStatusParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.index_status_call(p)).await
    }

    #[tool(
        title = "Re-index",
        description = "Use when a result says stale or a new file is missing (the index follows edits): \
        re-indexes `paths`; with none, the whole workspace (an empty, degraded or rescan_needed \
        index, or changed `scan.extra_roots` files, which `paths` skips). Writes only the cache. \
        Example: {\"paths\":[\"src/store.rs\"]}",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn index_rescan(
        &self,
        Parameters(args): Parameters<Strict<IndexRescanParams>>,
        peer: rmcp::Peer<rmcp::RoleServer>,
        meta: rmcp::model::RequestMetaObject,
        ct: tokio_util::sync::CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let progress = Some((&peer, meta.get_progress_token()));
        self.answer(args, |p| self.index_rescan_with(p, progress, ct)).await
    }
}

impl BasemindServer {
    /// Body of `index_status`, shared with `basemind status`: the engine's report with this server's
    /// admission lanes, read before the call (which takes no slot) runs.
    pub(crate) async fn index_status_call(&self, p: IndexStatusParams) -> Result<CallToolResult, McpError> {
        let admission = self.heavy_admission.status();
        self.op_unpaged_custom("index_status", p, move |ws: &Workspace, p| {
            ws.index_status(p).map(|status| StatusResponse {
                admission: Some(admission),
                components: Some(crate::components::status::summary()),
                ..status
            })
        })
        .await
    }

    /// Body of `index_rescan`: [`Workspace::index_rescan`], whose scan runs in the daemon's pool for
    /// a hosted workspace ([`daemon_forward::writer_rescan`](super::daemon_forward::writer_rescan)).
    /// `basemind rescan` reaches the same scanner through its own lock-aware driver
    /// (`src/main_rescan.rs`), which also owns the daemon hand-off.
    ///
    /// Re-indexing is one of the few genuinely slow operations, so it reports MCP progress when the
    /// client supplies a token. The scan reports on a blocking thread; the notifications go out from
    /// this task, which is the one a task-capable client's `tasks/get` status mirrors.
    ///
    /// A hosted workspace's pass stops at its next per-file check once `ct` is cancelled (the
    /// client, or the relay in front of it, gave up) or this call is dropped with its session: left
    /// running, a pass nobody waits for held the workspace's writer, and every later rescan queued
    /// behind it. The answer is then an error, never a partial pass presented as complete.
    async fn index_rescan_with(
        &self,
        p: IndexRescanParams,
        progress: Progress<'_>,
        ct: tokio_util::sync::CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        #[cfg(all(feature = "comms", any(unix, windows)))]
        let pool = self.state.pool.clone();
        #[cfg(all(feature = "comms", any(unix, windows)))]
        let cancel = pool.as_ref().map(|pool| CancelOnDrop(pool.scan_cancel().child()));
        #[cfg(all(feature = "comms", any(unix, windows)))]
        let scan_cancel = cancel.as_ref().map(|cancel| cancel.0.clone());
        let call = super::adapter::call_unpaged_custom(&self.state, "index_rescan", p, move |ws: &Workspace, p| {
            let mut progress = ChannelProgress(sender);
            #[cfg(all(feature = "comms", any(unix, windows)))]
            if let (Some(pool), Some(cancel)) = (&pool, &scan_cancel) {
                return ws.index_rescan(p, &mut progress, |ws, paths| {
                    super::daemon_forward::writer_rescan_until(ws, pool, paths, false, true, true, cancel)
                });
            }
            ws.index_rescan(p, &mut progress, Workspace::rescan_own_store)
        });
        tokio::pin!(call);
        let mut given_up = false;
        let result = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => emit(&progress, event).await,
                () = ct.cancelled(), if !given_up => {
                    given_up = true;
                    #[cfg(all(feature = "comms", any(unix, windows)))]
                    if let Some(cancel) = &cancel {
                        cancel.0.cancel();
                    }
                }
                result = &mut call => break result,
            }
        };
        while let Ok(event) = events.try_recv() {
            emit(&progress, event).await;
        }
        result
    }
}

/// Trips a hosted pass's token when the call that runs it ends, however it ends: a call dropped with
/// its session is a client that stopped waiting. Tripping it after the pass returned changes nothing.
#[cfg(all(feature = "comms", any(unix, windows)))]
struct CancelOnDrop(crate::scanner::ScanCancel);

#[cfg(all(feature = "comms", any(unix, windows)))]
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Where `index_rescan` reports progress: the calling peer and the progress token it sent, if any.
type Progress<'a> = Option<(&'a rmcp::Peer<rmcp::RoleServer>, Option<rmcp::model::ProgressToken>)>;

/// A step of a running rescan, sent from the blocking thread the scan runs on.
enum RescanEvent {
    Started,
    Finished(usize),
}

/// [`RescanProgress`] over a channel to the task that answers the call.
struct ChannelProgress(tokio::sync::mpsc::UnboundedSender<RescanEvent>);

impl RescanProgress for ChannelProgress {
    fn started(&mut self) {
        let _ = self.0.send(RescanEvent::Started);
    }

    fn finished(&mut self, scanned: usize) {
        let _ = self.0.send(RescanEvent::Finished(scanned));
    }
}

/// Send `event` as an MCP progress notification, when the client asked for them.
async fn emit(progress: &Progress<'_>, event: RescanEvent) {
    let Some((peer, Some(token))) = progress else {
        return;
    };
    match event {
        RescanEvent::Started => {
            super::notifications::emit_progress(peer, token.clone(), 0.0, None, "rescan: scanning working tree").await;
        }
        RescanEvent::Finished(scanned) => {
            let total = scanned as f64;
            super::notifications::emit_progress(
                peer,
                token.clone(),
                total,
                Some(total),
                format!("rescan: done, {scanned} files"),
            )
            .await;
        }
    }
}
