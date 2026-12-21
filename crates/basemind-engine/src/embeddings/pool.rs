//! The embedding rayon pool: the process default, and the builder an engine uses for its own.
//!
//! Split out of `embeddings.rs` (which sits at the module cap): the pool is a small, self-contained
//! scheduler concern that changes for a different reason than model loading does.

use std::sync::OnceLock;

use super::RetrievalError;

/// The auto embed-pool width for `cores`: a bounded fraction that leaves the rest for extraction.
pub(super) fn auto_embed_threads(cores: usize) -> usize {
    std::cmp::max(2, cores / 4)
}

/// Global bounded rayon `ThreadPool` for all ONNX embed calls when no engine configured its own.
/// Initialized once on first use; subsequent calls to `embed_pool` return the same pool regardless
/// of the `max_threads` argument (the pool size is fixed for the process).
static EMBED_POOL: OnceLock<std::sync::Arc<rayon::ThreadPool>> = OnceLock::new();

/// Resolve the embedding thread cap.
///
/// `0` is the sentinel for "auto": `max(2, logical_cpus / 4)` — a bounded
/// fraction of available cores that leaves the full global rayon pool free for
/// code-map extraction and prevents the embedder from pinning all cores.
/// Any non-zero value is used directly.
pub fn resolve_embed_threads(max_threads: usize) -> usize {
    if max_threads == 0 {
        auto_embed_threads(rayon::current_num_threads())
    } else {
        max_threads
    }
}

/// The process-default bounded rayon `ThreadPool` for ONNX embedding.
///
/// Initialized once on first successful call with `resolve_embed_threads(max_threads)`, concurrent
/// first callers sharing one build; a build the OS refuses (no thread can be spawned) is returned as
/// an error and retried on the next call.
/// All `embed_texts` calls from [`SharedEmbedder`](super::SharedEmbedder) run inside this pool via
/// `pool.install(...)`, which constrains xberg's internal rayon tasks (including
/// the per-chunk embedding fan-out) to at most `current_num_threads()` workers.
///
/// A later caller asking for another width logs once at `warn` which width applies. An engine
/// built with its own width does not read this pool (ADR-0050 decision 7).
///
/// # Errors
///
/// [`RetrievalError::Runtime`] when the OS refuses to start the pool's threads.
pub(crate) fn embed_pool(max_threads: usize) -> Result<std::sync::Arc<rayon::ThreadPool>, RetrievalError> {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let pool = crate::thread_pool::built_once(&EMBED_POOL, || build_embed_pool(max_threads).map(std::sync::Arc::new))
        .map_err(|error| RetrievalError::Runtime(format!("{error:#}")))?;
    crate::thread_pool::warn_once_on_width_mismatch(&WARNED, "embedding", max_threads, pool);
    crate::allocator::register_worker_pool(pool);
    Ok(std::sync::Arc::clone(pool))
}

/// The embedding pool an engine owns: `max_threads` (`0` = auto) workers, named `bm-embed-N`.
pub(crate) fn build_embed_pool(max_threads: usize) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(resolve_embed_threads(max_threads))
        .thread_name(|i| format!("bm-embed-{i}"))
        .build()
}
