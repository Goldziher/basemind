//! The pool's error and the two seams a host plugs into it, split from `workspace_pool` to keep
//! that module under its size cap.

use std::path::PathBuf;
use std::time::Duration;

use crate::scanner::{self, ScanStats};
use crate::{config, store};

/// Failure opening or scanning a workspace through the pool. The host's dispatch layer maps it to
/// its own error reply rather than tearing down the link.
#[derive(Debug, thiserror::Error)]
pub enum WorkspacePoolError {
    /// The workspace's read-write store could not be opened (e.g. the index lock is held by another
    /// process that has not yet migrated to the daemon-as-writer model).
    #[error("open workspace store: {0}")]
    Store(#[from] store::StoreError),
    /// The scan itself failed.
    #[error("scan workspace: {0}")]
    Scan(#[from] scanner::ScanError),
    /// The workspace config could not be loaded (a genuine parse/IO error; a missing file falls
    /// back to defaults and never reaches here).
    #[error("load workspace config: {0}")]
    Config(#[from] config::ConfigError),
    /// The root is not a project basemind will index (issue #62). `message` is the full
    /// operator-facing guidance from [`config::root_guard::refusal_message`], carried verbatim so
    /// the host's generic `Err` arm relays the real explanation instead of a status word; `root`
    /// stays a structured field so a caller can key on the path without parsing the prose.
    #[error("{message}")]
    RootRefused { root: PathBuf, message: String },
    /// The request named a workspace id already hot under a different identity: the entry is keyed
    /// by the workspace id, so serving it would answer from another group's index and memory
    /// (or from the root-derived group where the caller named its own). Refused, not reused.
    #[error(
        "workspace id `{workspace}` is already open with group id `{open_group}`, so the request's group id \
         `{requested_group}` cannot share it; restart the daemon or name a different workspace id"
    )]
    IdentityConflict {
        workspace: String,
        open_group: String,
        requested_group: String,
    },
    /// The request's workspace id is hot under a DIFFERENT root: the entry is keyed by the id, so
    /// serving it would scan the open entry's tree while the caller expects its own. Both paths are
    /// named in the message, each resolved where it can be, so the operator sees what is actually
    /// open and what was asked for. Refused, not reused.
    #[error(
        "workspace id `{workspace}` is already open at `{open_root}`, so the request's root `{requested_root}` \
         cannot share it; restart the daemon or name a different workspace id"
    )]
    RootConflict {
        workspace: String,
        open_root: PathBuf,
        requested_root: PathBuf,
    },
    /// A scan waited the pool's [`PoolConfig::scan_wait`] for something that did not finish, so it
    /// gave up rather than hold its caller. Nothing was scanned; the request may be retried.
    #[error("workspace busy: waited {waited:?} for {waiting_on}; retry once it finishes")]
    Busy {
        /// What the scan was waiting for; names the holder and how long it has held the lock when
        /// that is a background pass.
        waiting_on: String,
        /// How long it waited.
        waited: Duration,
    },
    /// A background pass failed after earlier attempts of the same pass had committed work, which
    /// stays indexed: `partial` counts it.
    #[error("{source}")]
    AfterPartialPass {
        /// What the attempts before the failure did.
        partial: Box<ScanStats>,
        /// The failure.
        source: Box<WorkspacePoolError>,
    },
}

/// What a scan waits for behind the blob sweep.
pub(super) const WAIT_SWEEP: &str = "the blob sweep";
/// What a scan waits for behind another scan of the same workspace.
pub(super) const WAIT_SCAN: &str = "another scan of this workspace";

/// The host's hosted read stacks, which the engine core never builds. The core asks them only
/// whether a workspace is pinned by a live connection, and tells them when a workspace it drops
/// leaves the pool.
pub trait HostedStacks: Send + Sync {
    /// Hosted relay connections currently being served against `key`.
    fn live_conns(&self, key: &str) -> usize;
    /// Whether `key` currently holds a warm read stack.
    fn warm(&self, key: &str) -> bool;
    /// `key` left the pool: drop its read stack and stop lending its writer handle.
    fn evicted(&self, key: &str);
    /// Drop `key`'s read stack if nothing holds it, returning whether one was dropped.
    fn shed(&self, key: &str) -> bool;
    /// The config `key`'s stack was built from no longer applies: drop it once its last connection
    /// has left.
    fn config_changed(&self, key: &str);
    /// `key`'s index changed under its hosted read stack without a full scan (a component refresh
    /// wrote resolution rows): advance the generation the session's cached import graph, symbol ids
    /// and cursors are keyed by, or a live session keeps serving the previous engine's edges.
    fn index_changed(&self, key: &str);
}

/// The host's signal raised after a pass displaced artifacts, so the host can reclaim the orphaned
/// blobs promptly. A no-op until a host installs one.
pub trait CleanupSignal: Send + Sync {
    /// Raise the signal; a stored permit coalesces any number of passes into one wake-up.
    fn notify(&self);
}
