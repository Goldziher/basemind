//! The pools and runtimes an engine owns, and the thread-local scope that makes a scan find them
//! (ADR-0050 decision 7).
//!
//! A process default engine builds none of these: [`EnginePools::scan_pool`] and friends fall back
//! to the process statics (`scanner_file::scanner_pool`, `embeddings::embed_pool`,
//! `lance::runtime::process_extraction`), which stay lazily built and sized by whoever touches them
//! first. An engine built with a width through
//! [`crate::engine::EngineBuilder`] owns the pool/runtime it builds instead, so two engines of one
//! process need not agree on a width and do not serialize behind a shared pool.
//!
//! Why a per-engine rayon pool rather than one shared pool with a per-engine concurrency permit: a
//! permit bounds how many jobs run at once, but not how many worker threads exist, and the
//! configured width is what the scan stack size and the `bm-scan-N` thread names must reflect. The
//! stack cost is virtual: rayon reserves a worker's 256 MiB stack lazily and the pool is built on
//! the engine's first scan, so an idle engine pays nothing. A permit would also not let one engine's
//! scan use two workers while another's uses four on the same shared pool.
//!
//! The scope is thread-local because the scanner and the extraction bridge are synchronous and
//! call their pools from inside rayon workers. `Filters` carries the pools a scan bound once, and
//! `process_file` re-enters them on every worker. A
//! caller outside an engine's scope (a direct `scanner::scan`, the CLI's one-shot path) reads the
//! process statics, exactly as before.

use std::cell::RefCell;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::memory_probe::{MemoryProbe, ProbeSetting};

/// One build at a time across every engine: a pool is built on first use, and two threads racing a
/// first scan of the same engine must not each spawn a whole pool.
static BUILDING: Mutex<()> = Mutex::new(());

/// The widths and readings an engine hands its pools. `None` is the process default: the lazy
/// statics for a pool, the documented cap for a store runtime.
#[derive(Debug, Default)]
pub(crate) struct EnginePools {
    scan_threads: Option<usize>,
    #[cfg_attr(
        not(feature = "intelligence"),
        allow(dead_code, reason = "no embedding tier compiles")
    )]
    embed_threads: Option<usize>,
    #[cfg_attr(
        not(all(feature = "documents", feature = "intelligence")),
        allow(dead_code, reason = "no in-core document extraction compiles")
    )]
    extract_threads: Option<usize>,
    #[cfg_attr(not(feature = "intelligence"), allow(dead_code, reason = "no vector store compiles"))]
    store_blocking_threads: Option<usize>,
    probe: ProbeSetting,
    /// The footprint a long pass of this engine started from, in bytes; `0` when none declared.
    footprint_baseline: std::sync::atomic::AtomicU64,
    scan: OnceLock<std::sync::Arc<rayon::ThreadPool>>,
    #[cfg(feature = "intelligence")]
    embed: OnceLock<std::sync::Arc<rayon::ThreadPool>>,
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    extraction: OnceLock<Result<std::sync::Arc<tokio::runtime::Runtime>, String>>,
}

impl EnginePools {
    /// The pools an engine with these builder widths uses; `None` keeps the process default.
    pub(crate) fn new(
        scan_threads: Option<usize>,
        embed_threads: Option<usize>,
        extract_threads: Option<usize>,
        store_blocking_threads: Option<usize>,
        probe: ProbeSetting,
    ) -> Self {
        Self {
            scan_threads,
            embed_threads,
            extract_threads,
            store_blocking_threads,
            probe,
            ..Self::default()
        }
    }

    /// The pools of an engine that configured none: every method falls back to the process default.
    pub(crate) fn from_config(config: &crate::config::engine::EngineConfig) -> Self {
        Self {
            probe: config.memory_probe.clone(),
            ..Self::default()
        }
    }

    /// The probe this engine's admission gates read.
    pub(crate) fn probe(&self) -> std::sync::Arc<dyn MemoryProbe> {
        self.probe.probe()
    }

    /// The footprint baseline the pass in progress declared, `0` when none did.
    pub(crate) fn footprint_baseline(&self) -> u64 {
        self.footprint_baseline.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Declare `bytes` as the pass's baseline, returning the one it replaced.
    pub(crate) fn replace_footprint_baseline(&self, bytes: u64) -> u64 {
        self.footprint_baseline
            .swap(bytes, std::sync::atomic::Ordering::Relaxed)
    }

    /// The scan pool: `config_threads` decides for the process default, the engine's own width when
    /// one was configured.
    pub(crate) fn scan_pool(
        &self,
        config_threads: usize,
    ) -> Result<std::sync::Arc<rayon::ThreadPool>, crate::scanner::ScanError> {
        match self.scan_threads {
            None => crate::scanner_file::scanner_pool(config_threads),
            Some(threads) => built_pool(&self.scan, || {
                crate::scanner_file::build_scanner_pool(threads, crate::scanner_file::SCANNER_STACK_SIZE)
            })
            .map_err(crate::scanner::ScanError::from),
        }
    }

    /// The embedding pool: `config_threads` decides for the process default, the engine's own width
    /// when one was configured.
    #[cfg(feature = "intelligence")]
    pub(crate) fn embed_pool(
        &self,
        config_threads: usize,
    ) -> Result<std::sync::Arc<rayon::ThreadPool>, crate::scan_retrieval::RetrievalError> {
        match self.embed_threads {
            None => crate::embeddings::embed_pool(config_threads),
            Some(threads) => built_pool(&self.embed, || crate::embeddings::build_embed_pool(threads))
                .map_err(|error| crate::scan_retrieval::RetrievalError::Runtime(format!("{error}"))),
        }
    }

    /// The document-extraction runtime: the process default, or one this engine owns with the
    /// configured worker count.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub(crate) fn extraction_runtime(
        &self,
    ) -> Result<std::sync::Arc<tokio::runtime::Runtime>, crate::scan_retrieval::RetrievalError> {
        match self.extract_threads {
            // The process default, never `runtime::extraction`: that one asks the pools in scope,
            // which is this one, and would call back into this method forever.
            None => crate::lance::runtime::process_extraction(),
            Some(workers) => self
                .extraction
                .get_or_init(|| {
                    crate::lance::runtime::build_extraction(workers)
                        .map(std::sync::Arc::new)
                        .map_err(|error| error.to_string())
                })
                .clone()
                .map_err(crate::scan_retrieval::RetrievalError::Runtime),
        }
    }

    /// The blocking-thread cap of a vector store this engine opens.
    #[cfg(feature = "intelligence")]
    pub(crate) fn store_blocking_threads(&self) -> usize {
        // Zero would disable tokio's blocking pool, which a store's `spawn_blocking` then fails on.
        self.store_blocking_threads
            .map(|threads| threads.max(1))
            .unwrap_or(crate::lance::runtime::STORE_BLOCKING_THREADS)
    }
}

/// The pool in `cell`, built by `build` on first use and shared afterwards. A build the OS refuses
/// is returned and leaves the cell empty, so the next caller retries.
fn built_pool(
    cell: &OnceLock<std::sync::Arc<rayon::ThreadPool>>,
    build: impl FnOnce() -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>,
) -> Result<std::sync::Arc<rayon::ThreadPool>, rayon::ThreadPoolBuildError> {
    if let Some(pool) = cell.get() {
        return Ok(std::sync::Arc::clone(pool));
    }
    let _building = BUILDING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pool) = cell.get() {
        return Ok(std::sync::Arc::clone(pool));
    }
    let pool = std::sync::Arc::new(build()?);
    let pool = std::sync::Arc::clone(cell.get_or_init(|| pool));
    crate::allocator::register_worker_pool(&pool);
    Ok(pool)
}

thread_local! {
    /// The engine whose pools and probe the current thread's scans use, when it runs under one.
    static CURRENT: RefCell<Option<std::sync::Arc<EnginePools>>> = const { RefCell::new(None) };
}

/// Puts an engine's pools in scope for as long as it is held, restoring the previous scope on drop.
/// A scan holds it on the thread that drives the pass, and [`crate::scanner_file::process_file`]
/// holds it again on every worker.
pub(crate) struct Entered(Option<std::sync::Arc<EnginePools>>);

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// Enter `pools` for the rest of this thread's scope, or until the guard drops.
pub(crate) fn enter(pools: &std::sync::Arc<EnginePools>) -> Entered {
    let previous = CURRENT.with(|cell| cell.borrow_mut().replace(std::sync::Arc::clone(pools)));
    Entered(previous)
}

/// The engine in scope on this thread, if any.
pub(crate) fn current() -> Option<std::sync::Arc<EnginePools>> {
    CURRENT.try_with(|cell| cell.borrow().clone()).ok().flatten()
}

/// The scan pool for the engine in scope, else the process default.
pub(crate) fn current_scan_pool(
    config_threads: usize,
) -> Result<std::sync::Arc<rayon::ThreadPool>, crate::scanner::ScanError> {
    match current() {
        Some(pools) => pools.scan_pool(config_threads),
        None => crate::scanner_file::scanner_pool(config_threads),
    }
}

#[cfg(test)]
#[path = "pools_tests.rs"]
mod tests;
