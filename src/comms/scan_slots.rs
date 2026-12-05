//! The daemon's scan slots: how many scans may hold a blocking thread at once, whoever asked for
//! them — a client's rescan over the socket, or the watcher of a read stack the daemon hosts.
//!
//! A scan holds its thread for the whole pass, and the daemon's blocking pool also runs every
//! agent request and forwarded read. Waiting for a slot holds no thread, so the reads behind a
//! burst of scans are answered while the scans queue.

use std::sync::{Arc, OnceLock};

use crate::mcp::async_gate::AsyncGate;
use crate::pool_config::PoolConfig;

static RESCAN_SLOTS: OnceLock<AsyncGate> = OnceLock::new();

/// Size the daemon's scan slots from `config` ([`PoolConfig::scan_slots`]).
///
/// The slots are process-wide and the first call wins: one gate serves every scan a process runs,
/// and it must not shrink under scans it already admitted. [`crate::comms::workspace_pool::WorkspacePool::with_config`]
/// is the only caller, so the first pool built decides, and a later pool's `scan_slots` is ignored
/// until the pool moves into the engine (#559).
pub(crate) fn configure(config: &PoolConfig) {
    init(&RESCAN_SLOTS, config);
}

fn init<'a>(cell: &'a OnceLock<AsyncGate>, config: &PoolConfig) -> &'a AsyncGate {
    cell.get_or_init(|| AsyncGate::new(config.scan_slots))
}

/// The slots every daemon scan takes one of, held by the engine's permit gate
/// ([`crate::permit_gate`]): the configured [`PoolConfig::scan_slots`], else the default's.
pub(crate) fn rescan_slots() -> &'static AsyncGate {
    init(&RESCAN_SLOTS, &PoolConfig::default())
}

/// Run `f` on a blocking thread once one of `slots` is free. The permit moves into the closure, so
/// it is held until the work itself ends, even when the caller stops waiting for it.
pub(crate) async fn on_blocking_slot<T, F>(slots: &'static AsyncGate, f: F) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permit = slots.acquire().await;
    tokio::task::spawn_blocking(crate::spans::carry(move || {
        let _permit = permit;
        f()
    }))
    .await
}

/// Run the passes `next` yields, each on a blocking thread holding one of `slots`, until it yields
/// none.
///
/// `next` is asked only once a slot is held, so the batches that arrive while the drain waits are
/// merged into the pass it takes ([`crate::engine::scan_queue::ScanQueue::take`]). A pass that
/// panics is logged and the drain goes on with the next one.
pub(crate) async fn drain<P, N, R>(slots: &'static AsyncGate, next: N, run: R)
where
    P: Send + 'static,
    N: Fn() -> Option<P> + Send,
    R: Fn(P) + Send + Sync + 'static,
{
    let run = Arc::new(run);
    loop {
        let permit = slots.acquire().await;
        let Some(pass) = next() else {
            return;
        };
        let run = Arc::clone(&run);
        let ran = tokio::task::spawn_blocking(crate::spans::carry(move || {
            let _permit = permit;
            run(pass)
        }))
        .await;
        if let Err(error) = ran {
            tracing::error!(%error, "queued watcher scan panicked");
        }
    }
}

#[cfg(test)]
#[path = "scan_slots_tests.rs"]
mod tests;
