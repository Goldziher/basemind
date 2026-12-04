//! A stoppable thread that runs the blob and cache sweep on an interval, for a host that keeps a
//! data home alive without the daemon.
//!
//! The sweep deletes blobs no file map references, so it must not run while a scan is between
//! writing a blob and writing the file map that names it. The scheduler takes the exclusive side of
//! the [`BlobGcGate`] for every cycle and skips the cycle when scans keep the gate for longer than
//! [`GcSchedulerConfig::lock_timeout`]. [`GcScheduler::spawn`] refuses a gate no host has registered
//! on, so a host that scans without holding the shared side gets an error instead of a sweep that
//! can reap its blobs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use thiserror::Error;

use crate::blob_gc_gate::BlobGcGate;
use crate::data_root::DataRoot;
use crate::store_gc::{GcError, GcReport, run_gc};

/// How long a sweep waits for running scans to release the gate before the cycle is skipped.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How a scheduled sweep runs.
#[derive(Debug, Clone, Copy)]
pub struct GcSchedulerConfig {
    /// Time between the end of one cycle and the start of the next.
    pub interval: Duration,
    /// The longest a cycle waits for running scans before it is skipped and retried next tick.
    pub lock_timeout: Duration,
}

impl GcSchedulerConfig {
    /// A configuration that sweeps every `interval` with the default lock timeout.
    pub fn every(interval: Duration) -> Self {
        Self {
            interval,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
        }
    }
}

/// Why [`GcScheduler::spawn`] did not start.
#[derive(Debug, Error)]
pub enum GcSchedulerError {
    /// No host registered on the gate, so nothing guarantees that a scan holds its shared side.
    #[error(
        "the blob GC gate has no registered host: open workspaces through a pool or call BlobGcGate::register_host"
    )]
    NoRegisteredHost,
    /// The operating system refused to start the thread.
    #[error("failed to start the GC thread: {0}")]
    Thread(#[source] std::io::Error),
}

/// Runs the blob and cache sweep on a thread of its own.
#[derive(Debug)]
pub struct GcScheduler;

impl GcScheduler {
    /// Start the sweep thread over `data`, serialised against scans by `gate`.
    ///
    /// # Errors
    ///
    /// [`GcSchedulerError::NoRegisteredHost`] when no host holds a registration on `gate`, and
    /// [`GcSchedulerError::Thread`] when the thread cannot start.
    pub fn spawn(
        data: DataRoot,
        gate: Arc<BlobGcGate>,
        config: GcSchedulerConfig,
    ) -> Result<GcHandle, GcSchedulerError> {
        if !gate.has_host() {
            return Err(GcSchedulerError::NoRegisteredHost);
        }
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let cycles = Arc::new(AtomicU64::new(0));
        let thread = {
            let cycles = Arc::clone(&cycles);
            std::thread::Builder::new()
                .name("basemind-gc".into())
                .spawn(move || {
                    while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(config.interval) {
                        log_cycle(run_cycle(&data, &gate, config.lock_timeout));
                        cycles.fetch_add(1, Ordering::AcqRel);
                    }
                })
                .map_err(GcSchedulerError::Thread)?
        };
        Ok(GcHandle {
            stop: Some(stop_tx),
            thread: Some(thread),
            cycles,
        })
    }
}

/// One sweep under the gate's exclusive side: [`GcError::Starved`] when scans held it for all of
/// `lock_timeout`.
pub fn run_cycle(data: &DataRoot, gate: &BlobGcGate, lock_timeout: Duration) -> Result<GcReport, GcError> {
    let Some(_sweeping) = gate.try_sweep(lock_timeout) else {
        return Err(GcError::Starved(lock_timeout));
    };
    run_gc(data)
}

fn log_cycle(result: Result<GcReport, GcError>) {
    match result {
        Ok(report) if report.removed > 0 || report.workspaces_reaped > 0 => tracing::info!(
            removed = report.removed,
            bytes_freed = report.bytes_freed,
            workspaces_reaped = report.workspaces_reaped,
            "gc scheduler: reclaimed cache"
        ),
        Ok(_) => {}
        Err(error @ GcError::Starved(_)) => {
            tracing::warn!(%error, "gc scheduler: skipped a cycle; retrying on the next tick");
        }
        Err(error) => tracing::warn!(%error, "gc scheduler: sweep failed"),
    }
}

/// The running sweep thread; stopping it joins the thread.
#[derive(Debug)]
pub struct GcHandle {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
    cycles: Arc<AtomicU64>,
}

impl GcHandle {
    /// How many sweep cycles have ended, skipped or failed ones included.
    pub fn cycles(&self) -> u64 {
        self.cycles.load(Ordering::Acquire)
    }

    /// Ask the thread to stop after its current cycle and wait for it to end.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("gc scheduler: the sweep thread panicked");
        }
    }
}

impl Drop for GcHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
#[path = "gc_scheduler_tests.rs"]
mod tests;
