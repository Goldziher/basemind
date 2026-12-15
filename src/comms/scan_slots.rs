//! The daemon's scan slots: how many scans may hold a blocking thread at once, whoever asked for
//! them — a client's rescan over the socket, or the watcher of a read stack the daemon hosts.
//!
//! A scan holds its thread for the whole pass, and the daemon's blocking pool also runs every
//! agent request and forwarded read. Waiting for a slot holds no thread, so the reads behind a
//! burst of scans are answered while the scans queue.
//!
//! A background component install is bounded here too ([`install_slots`]), on its own count: a
//! download is network-bound and must never hold the slot a scan queues for.

use std::sync::{Arc, OnceLock};

use crate::mcp::async_gate::AsyncGate;
use crate::pool_config::PoolConfig;

static RESCAN_SLOTS: OnceLock<AsyncGate> = OnceLock::new();
static INSTALL_SLOTS: OnceLock<AsyncGate> = OnceLock::new();

/// How many component installs may hold a blocking thread at once.
///
/// A download is network-bound, not CPU-bound, and the component budget bounds it (1.7 MiB for
/// `resolver-python`). Two at a time keeps a burst of workspace rescans each owing an install from
/// opening one socket per workspace, without the count ever competing with the scans it exists to
/// keep waiting.
const INSTALL_PERMITS: usize = 2;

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

/// The slots a background component install takes one of, [`INSTALL_PERMITS`] at a time.
///
/// Deliberately not [`rescan_slots`]: a download holds its thread for the whole transfer, and a scan
/// queued behind it would be exactly the wait the background install exists to remove. The refresh a
/// completed install owes takes a scan slot like any other pass.
pub(crate) fn install_slots() -> &'static AsyncGate {
    INSTALL_SLOTS.get_or_init(|| AsyncGate::new(INSTALL_PERMITS))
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

/// [`on_blocking_slot`] for a caller that can stop waiting: `None`, with `f` never run, when
/// `abandoned` completes before a slot is free. Once a slot is held `f` runs to its end, as there.
///
/// A scan queued behind a long pass whose client has hung up would otherwise wait out that pass for
/// a slot only to return at once, holding the daemon's work count the whole time.
pub(crate) async fn on_blocking_slot_unless<T, F>(
    slots: &'static AsyncGate,
    abandoned: impl Future<Output = ()>,
    f: F,
) -> Option<Result<T, tokio::task::JoinError>>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permit = tokio::select! {
        biased;
        () = abandoned => return None,
        permit = slots.acquire() => permit,
    };
    Some(
        tokio::task::spawn_blocking(crate::spans::carry(move || {
            let _permit = permit;
            f()
        }))
        .await,
    )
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
