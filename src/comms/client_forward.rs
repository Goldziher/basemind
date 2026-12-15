//! Daemon-forwarding half of [`CommsClient`](super::client::CommsClient): the write/read RPCs a
//! client ships to the daemon (the machine's sole fjall writer) rather than running in-process —
//! rescan and git-history.
//!
//! Split out of `client.rs` to keep it under the 1000-line `rust-max-lines` cap. These are a second
//! `impl CommsClient` block; the request/response correlation core stays in `client.rs`.

use std::path::PathBuf;

use super::client::{CommsClient, CommsClientError, RescanReport};
use super::protocol::{CommsRequest, CommsResponse};

impl CommsClient {
    /// Ask the daemon (the machine's sole fjall writer) to scan or rescan a workspace. Front-ends
    /// forward their writes here so concurrent read-only sessions never contend for the index lock.
    /// A non-empty `paths` (with `full == false`) drives an incremental rescan; otherwise the whole
    /// working tree is scanned. `embed` requests an
    /// [`EmbedMode::Inline`](crate::scanner::EmbedMode::Inline) vector-fill pass (documents + code
    /// chunks); `false` is the fast `Deferred` code-map pass. Idempotent, so the transparent
    /// reconnect-and-retry is replay-safe.
    pub async fn rescan(
        &mut self,
        root: PathBuf,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
    ) -> Result<RescanReport, CommsClientError> {
        self.rescan_as(root, paths, full, embed, false).await
    }

    /// [`rescan`](Self::rescan), with `verify` set when `paths` were named by a person or an agent
    /// rather than seen changing by a watcher: the daemon then validates the blob of a named file
    /// it would skip as unchanged.
    pub async fn rescan_as(
        &mut self,
        root: PathBuf,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
    ) -> Result<RescanReport, CommsClientError> {
        self.rescan_as_identity(root, None, None, paths, full, embed, verify)
            .await
    }

    /// [`rescan_as`](Self::rescan_as) naming the workspace and group ids the daemon scans under;
    /// without them it derives both from `root`.
    #[allow(
        clippy::too_many_arguments,
        reason = "the forwarded request's fields: workspace, the two ids and the three scan switches"
    )]
    pub async fn rescan_as_identity(
        &mut self,
        root: PathBuf,
        workspace_id: Option<String>,
        group_id: Option<String>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
    ) -> Result<RescanReport, CommsClientError> {
        match self
            .request(CommsRequest::Rescan {
                root,
                workspace_id,
                group_id,
                paths,
                full,
                embed,
                verify,
            })
            .await?
        {
            CommsResponse::Rescanned {
                scanned,
                updated,
                docs_indexed,
                docs_degraded,
                docs_text_fallback,
                doc_timeouts,
                removed,
                elapsed_ms,
                escalated_to_full,
            } => Ok(RescanReport {
                scanned,
                updated,
                docs_indexed,
                docs_degraded,
                docs_text_fallback,
                doc_timeouts,
                removed,
                elapsed_ms,
                escalated_to_full,
            }),
            other => Err(self.shape_err(other, "rescan")),
        }
    }

    /// Forward a git-history operation to the daemon — the sole holder of `git-history.fjall/`
    /// (fjall's directory lock is exclusive, so no front-end may open it): the index BUILD a
    /// `basemind scan` requests after its scan, and the history reads.
    ///
    /// Every op is idempotent — the reads are pure and `Sync` is freshness-checked (a replayed sync
    /// against an up-to-date index is a no-op) — so the transparent reconnect-and-retry is safe.
    pub async fn git_history(
        &mut self,
        root: PathBuf,
        op: crate::git_history::proto::GitHistoryOp,
    ) -> Result<crate::git_history::proto::GitHistoryReply, CommsClientError> {
        match self.request(CommsRequest::GitHistory { root, op }).await? {
            CommsResponse::GitHistory(reply) => Ok(reply),
            other => Err(self.shape_err(other, "git_history")),
        }
    }
}
