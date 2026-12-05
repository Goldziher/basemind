//! Shared embedding engine for the memory + documents MCP tools.

use std::sync::OnceLock;

mod failure;
mod model_key;
#[cfg(any(feature = "documents", feature = "code-search"))]
mod reranker;
mod residency;
pub mod static_tier;
mod windows;

pub use model_key::model_key;

pub use windows::DEFAULT_BATCH_TOKENS;

#[cfg(any(feature = "documents", feature = "code-search"))]
pub use reranker::{NoReranker, RerankControl, Reranker, XbergReranker};

pub use failure::{embed_failure, known_preset_dimension};
use residency::Use;

use anyhow::{Context, Result, anyhow};
use xberg::embeddings::EMBEDDING_PRESETS;
use xberg::{EmbeddingConfig, EmbeddingModelType};

use crate::config::OnnxProvider;
use crate::scan_retrieval::RetrievalError;

/// Translate `[resources] onnx_provider` into xberg's acceleration setting. `Auto` yields `None`, so
/// xberg applies its own platform default.
pub fn acceleration(provider: OnnxProvider) -> Option<xberg::AccelerationConfig> {
    use xberg::core::config::ExecutionProviderType as Provider;
    let provider = match provider {
        OnnxProvider::Auto => return None,
        OnnxProvider::Cpu => Provider::Cpu,
        OnnxProvider::CoreMl => Provider::CoreMl,
        OnnxProvider::Cuda => Provider::Cuda,
        OnnxProvider::TensorRt => Provider::TensorRt,
    };
    Some(xberg::AccelerationConfig { provider, device_id: 0 })
}

/// Bound ONNX Runtime's memory for every session built from now on: no memory-pattern planning, no
/// retaining CPU arena, and at most `intra_threads` intra-op threads. ORT's defaults keep allocations
/// sized to the largest batch seen and never shrink, so one embedding pass over variable-length
/// documents grew the daemon by ~2.7 GB. Trades some throughput for a bounded footprint.
///
/// Call before the first embedding; resident engines keep the options they were built with. Only the
/// first call in a process takes effect (changing options clears the engine caches, which must not
/// happen under a live session), so an entry point that knows its mode calls this first and the
/// generic CLI default never overrides it.
pub fn bound_ort_memory(intra_threads: usize) {
    static APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if APPLIED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    xberg::set_ort_session_options(&xberg::OrtSessionOptions {
        memory_pattern: false,
        cpu_arena: false,
        max_threads: Some(i32::try_from(intra_threads).unwrap_or(i32::MAX)),
    });
}

/// Which kind of process is about to build ONNX sessions; decides its ORT intra-op budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedProcess {
    /// A one-shot `basemind scan`, which exists only to finish the scan.
    OneShotScan,
    /// The comms daemon: long-lived and sharing the machine with every agent.
    Daemon,
    /// Any other process (`serve`, the query CLI): it shares the machine with the agent driving it.
    Interactive,
}

/// Intra-op threads for each ONNX session in the comms daemon.
pub const DAEMON_ORT_THREADS: usize = 2;

/// ORT intra-op threads for each ONNX session `process` builds.
///
/// `configured` is the user's `[resources] embed_threads` (`0` = auto); `cores` is the core budget
/// of the process (for a scan, the scan pool's width). The daemon always takes
/// [`DAEMON_ORT_THREADS`]: a repository cannot raise a daemon cap. Otherwise an explicit setting
/// wins, and an auto interactive process keeps the embed-pool width, `max(2, cores / 4)`.
///
/// An auto one-shot scan spends its time embedding, so it takes the whole budget minus what the
/// embed pool already occupies. Each of the pool's `W` workers runs its session call on its own
/// thread, and ORT runs an intra-op pool of `n` as the caller plus `n - 1` spawned threads shared
/// by concurrent calls, so `W` concurrent calls keep `W + n - 1` threads busy; `n = cores - (W - 1)`
/// makes that `cores`.
pub fn ort_intra_threads(process: EmbedProcess, configured: usize, cores: usize) -> usize {
    match process {
        EmbedProcess::Daemon => DAEMON_ORT_THREADS,
        _ if configured != 0 => configured,
        EmbedProcess::Interactive => auto_embed_threads(cores),
        EmbedProcess::OneShotScan => cores.saturating_sub(auto_embed_threads(cores) - 1).max(1),
    }
}

/// The auto embed-pool width for `cores`: a bounded fraction that leaves the rest for extraction.
fn auto_embed_threads(cores: usize) -> usize {
    std::cmp::max(2, cores / 4)
}

/// Drop every resident embedding engine so its ONNX session, weights and arena are freed. The next
/// embedding reloads the model. Returns how many engines were dropped. The freed weights and arena
/// are handed back to the OS at once, so an idle process does not keep the engine's high-water mark.
pub fn release_engines() -> usize {
    let dropped = clear_engines();
    release_memory_if(dropped);
    dropped
}

/// Drop every resident engine without returning memory to the OS, so a caller holding a lock can
/// release it before the slow allocator collect ([`release_memory_if`]). Returns how many were dropped.
fn clear_engines() -> usize {
    ENGINE_RELEASES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    xberg::clear_engine_caches()
}

/// Hand the freed engine memory back to the OS when `dropped` engines were cleared.
fn release_memory_if(dropped: usize) {
    if dropped > 0 {
        crate::allocator::release_unused_memory();
    }
}

static ENGINE_RELEASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many times this process released its embedding engines. Exposed for tests.
pub fn engine_releases() -> usize {
    ENGINE_RELEASES.load(std::sync::atomic::Ordering::Acquire)
}

/// RAII marker for one full scan pass in this process. When the last concurrent pass ends, the
/// engine is released only if the passes loaded it themselves, no request embedded while they ran
/// and no embedding is still running: a one-shot scan frees the model it loaded, while a daemon
/// serving searches keeps it across passes. Anything left resident is released once the engine has
/// been idle for [`residency::IDLE_RELEASE_AFTER`].
///
/// Carries an `embed_pass` span (see [`crate::spans`]) that closes with the guard; it is never
/// entered, so the guard may move between threads.
#[must_use = "the engines are released when this guard drops"]
pub struct EmbedPass {
    _span: tracing::Span,
}

impl EmbedPass {
    /// The pass's `embed_pass` span, for a thread that does the pass's work to enter.
    pub fn span(&self) -> &tracing::Span {
        &self._span
    }
}

/// Register the start of an embedding pass; see [`EmbedPass`].
pub fn begin_embed_pass() -> EmbedPass {
    residency::state().begin_pass();
    EmbedPass {
        _span: crate::spans::embed_pass(),
    }
}

impl Drop for EmbedPass {
    fn drop(&mut self) {
        let mut state = residency::state();
        let dropped = state.end_pass().then(|| {
            let dropped = clear_engines();
            state.released();
            dropped
        });
        drop(state);
        if let Some(dropped) = dropped {
            release_memory_if(dropped);
            tracing::info!(dropped, "embedding pass finished; released the engine it loaded");
        }
        residency::notify();
    }
}

/// Number of embedding passes currently in flight. Exposed for tests.
pub fn embed_passes_in_flight() -> usize {
    residency::state().passes()
}

/// Global bounded rayon `ThreadPool` for all ONNX embed calls. Initialized once
/// on first use; subsequent calls to `embed_pool` return the same pool regardless
/// of the `max_threads` argument (the pool size is fixed for the process).
static EMBED_POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();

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

/// Returns the process-wide bounded rayon `ThreadPool` for ONNX embedding.
///
/// Initialized once on first successful call with `resolve_embed_threads(max_threads)`, concurrent
/// first callers sharing one build; a build the OS refuses (no thread can be spawned) is returned as
/// an error and retried on the next call.
/// All `embed_texts` calls from [`SharedEmbedder`] run inside this pool via
/// `pool.install(...)`, which constrains xberg's internal rayon tasks (including
/// the per-chunk embedding fan-out) to at most `current_num_threads()` workers.
///
/// A later caller asking for another width logs once at `warn` which width applies.
pub fn embed_pool(max_threads: usize) -> Result<&'static rayon::ThreadPool> {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let pool = crate::thread_pool::built_once(&EMBED_POOL, || {
        rayon::ThreadPoolBuilder::new()
            .num_threads(resolve_embed_threads(max_threads))
            .thread_name(|i| format!("bm-embed-{i}"))
            .build()
            .context("build the embedding thread pool")
    })?;
    crate::thread_pool::warn_once_on_width_mismatch(&WARNED, "embedding", max_threads, pool);
    Ok(pool)
}

/// What stands in for the model in a test: the vector for a text.
#[cfg(any(test, feature = "test-support"))]
pub type FakeEmbed = fn(&str) -> Result<Vec<f32>>;

/// Vector length of `preset`, or the error [`SharedEmbedder::load`] gives for it: the preset table
/// lookup alone, with no model or config built.
pub(crate) fn preset_dimension(preset: &str) -> Result<u16> {
    if let Some(backend) = static_tier::backend_for(preset) {
        return Ok(backend.dim());
    }
    let meta = EMBEDDING_PRESETS.iter().find(|p| p.name == preset).ok_or_else(|| {
        anyhow!(
            "unknown embedding preset '{preset}'; available: {}",
            EMBEDDING_PRESETS
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    u16::try_from(meta.dimensions)
        .with_context(|| format!("preset '{preset}' dimension {} exceeds u16", meta.dimensions))
}

/// The scan's [`Embedder`](crate::scan_retrieval::Embedder). `dim` reads the preset table;
/// `embed_batch` loads a [`SharedEmbedder`] and embeds through it.
#[cfg(feature = "code-search")]
pub struct ScanEmbedder;

#[cfg(feature = "code-search")]
impl crate::scan_retrieval::Embedder for ScanEmbedder {
    fn dim(
        &self,
        spec: &crate::scan_retrieval::EmbedderSpec<'_>,
    ) -> Result<u16, crate::scan_retrieval::RetrievalError> {
        known_preset_dimension(spec.preset)
    }

    fn model_id(&self, spec: &crate::scan_retrieval::EmbedderSpec<'_>) -> String {
        model_key(spec.preset).into_owned()
    }

    fn embed_batch(
        &self,
        spec: &crate::scan_retrieval::EmbedderSpec<'_>,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, crate::scan_retrieval::RetrievalError> {
        SharedEmbedder::load_with_provider(spec.preset, spec.max_threads, spec.batch_size, spec.provider)?
            .with_batch_tokens(spec.batch_tokens)
            .embed_batch(texts)
            .map_err(|error| embed_failure(&error))
    }
}

/// Loaded, ready-to-query embedding engine. `Clone` is cheap (config is stack-only).
#[derive(Clone)]
pub struct SharedEmbedder {
    config: EmbeddingConfig,
    dim: u16,
    model_name: String,
    /// Resolved embed-thread cap passed through to `embed_pool`. `0` triggers the
    /// auto heuristic inside `resolve_embed_threads`; first caller wins for the
    /// global pool.
    max_embed_threads: usize,
    /// Padded-token budget of one model call (`[resources] embed_batch_tokens`); see
    /// [`windows::plan_windows`].
    batch_tokens: usize,
    /// The in-process backend of a static-tier preset; `None` for an ONNX preset.
    static_backend: Option<std::sync::Arc<dyn static_tier::StaticVectorBackend>>,
    /// A stand-in for the model: tests exercise the callers of an embedder without loading one.
    #[cfg(any(test, feature = "test-support"))]
    fake: Option<FakeEmbed>,
}

impl SharedEmbedder {
    /// An embedder that reports `model` and `dim` and answers every text with `embed`.
    #[cfg(all(any(test, feature = "test-support"), feature = "memory"))]
    pub fn fake(model: &str, dim: u16, embed: FakeEmbed) -> Self {
        let mut embedder = Self::load("fast", 1, 8).expect("the fast preset exists");
        embedder.dim = dim;
        embedder.model_name = model.to_string();
        embedder.fake = Some(embed);
        embedder
    }

    /// Build a `SharedEmbedder` from a named xberg preset.
    ///
    /// `max_embed_threads` bounds the process-wide embedding pool (see
    /// [`embed_pool`]). Pass `0` to use the auto heuristic (`max(2, cores/4)`).
    ///
    /// `batch_size` is the number of texts submitted to ONNX per embed call
    /// (sourced from `[resources].embed_batch_size`). Larger batches amortise
    /// per-call overhead at a higher transient memory spike.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::ModelUnavailable`] when `preset` names no embedding model.
    pub fn load(preset: &str, max_embed_threads: usize, batch_size: usize) -> Result<Self, RetrievalError> {
        Self::load_with_provider(preset, max_embed_threads, batch_size, OnnxProvider::default())
    }

    /// [`load`](Self::load) with an explicit ONNX execution provider (`[resources] onnx_provider`).
    pub fn load_with_provider(
        preset: &str,
        max_embed_threads: usize,
        batch_size: usize,
        provider: OnnxProvider,
    ) -> Result<Self, RetrievalError> {
        let dim = known_preset_dimension(preset)?;
        let config = EmbeddingConfig {
            model: EmbeddingModelType::Preset {
                name: preset.to_string(),
            },
            normalize: true,
            batch_size,
            show_download_progress: false,
            cache_dir: crate::config::engine::model_cache_dir(),
            acceleration: acceleration(provider),
            max_embed_duration_secs: Some(60),
            max_sequence_length: None,
        };
        Ok(Self {
            config,
            dim,
            model_name: preset.to_string(),
            max_embed_threads,
            batch_tokens: DEFAULT_BATCH_TOKENS,
            static_backend: static_tier::backend_for(preset),
            #[cfg(any(test, feature = "test-support"))]
            fake: None,
        })
    }

    /// This embedder with a per-call padded-token budget of `batch_tokens` (`[resources]
    /// embed_batch_tokens`; `0` counts as `1`) in place of [`DEFAULT_BATCH_TOKENS`].
    pub fn with_batch_tokens(mut self, batch_tokens: usize) -> Self {
        self.batch_tokens = batch_tokens.max(1);
        self
    }

    /// Vector dimension produced by this embedder.
    pub fn dim(&self) -> u16 {
        self.dim
    }

    /// The preset name (e.g. `"balanced"`).
    pub fn model(&self) -> &str {
        &self.model_name
    }

    /// Embed a single text string. Returns a `Vec<f32>` of length `self.dim()`.
    ///
    /// The call is routed through the process-wide bounded [`embed_pool`] so it
    /// cannot saturate the global rayon pool used by the code-map scanner.
    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        if text.is_empty() {
            return Err(anyhow!("embed: input text must not be empty"));
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fake) = self.fake {
            return fake(text);
        }
        if let Some(backend) = &self.static_backend {
            return Ok(backend.embed(text));
        }
        load_failure::recent(&self.model_name)?;
        let (config, model, text) = (self.config.clone(), self.model_name.clone(), text.to_string());
        load_failure::remember(
            &self.model_name,
            self.run_tracked(Use::Request, move || {
                let mut results = xberg::embeddings::embed_texts(&[text.as_str()], &config)
                    .with_context(|| format!("embed_texts(preset={model})"))?;
                results
                    .pop()
                    .ok_or_else(|| anyhow!("embed_texts returned empty result"))
            })?,
        )
    }

    /// Embed a search query: [`Self::embed`] with the preset's query prefix in front, which
    /// asymmetric models need to put a query and the passages it should find in one space (for
    /// example `arctic-embed-m-v2.0` wants `query: `). Passages are embedded without it.
    pub fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        self.embed(&with_query_prefix(self.query_prefix().as_deref(), query))
    }

    /// The preset's query prefix, if it has one.
    pub fn query_prefix(&self) -> Option<String> {
        if self.static_backend.is_some() {
            return None;
        }
        xberg::embeddings::embedding_query_prefix(&self.config).filter(|prefix| !prefix.is_empty())
    }

    /// Embed a batch of texts in one call. Returns one `Vec<f32>` of length `self.dim()` per
    /// input, in order.
    ///
    /// The texts are not checked here: xberg refuses a batch holding an empty text, failing the
    /// whole call. An empty batch returns an empty vector without touching the model.
    ///
    /// At most `batch_size` texts (`[resources] embed_batch_size`) and, padded to the longest of
    /// them, at most `batch_tokens` token positions (`[resources] embed_batch_tokens`) reach the
    /// model per call: a longer input is embedded window by window, which bounds peak memory by
    /// the window, not by the number of chunks a file produced.
    ///
    /// The call is routed through the process-wide bounded [`embed_pool`] so it
    /// cannot saturate the global rayon pool used by the code-map scanner.
    pub fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fake) = self.fake {
            return texts.iter().map(|text| fake(text)).collect();
        }
        if let Some(backend) = &self.static_backend {
            return static_tier::embed_batch(backend.as_ref(), texts);
        }
        load_failure::recent(&self.model_name)?;
        embed_in_windows(texts, self.config.batch_size, self.batch_tokens, |window| {
            let (config, model) = (self.config.clone(), self.model_name.clone());
            let owned: Vec<String> = window.iter().map(|t| (*t).to_string()).collect();
            let outcome = self.run_tracked(Use::Pass, move || {
                let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                let started = std::time::Instant::now();
                let embedded = xberg::embeddings::embed_texts(&refs, &config)
                    .with_context(|| format!("embed_texts(preset={model}, batch={})", refs.len()));
                crate::embed_observer::observe_batch(started.elapsed());
                embedded
            })?;
            load_failure::remember(&self.model_name, outcome)
        })
    }

    /// [`Self::run_on_embed_pool`] for a model call serving `kind`, recorded for the release
    /// decisions: an embedding in flight holds the engine, and one that succeeded leaves it resident.
    fn run_tracked<T, F>(&self, kind: Use, work: F) -> Result<Result<T>>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        residency::state().begin_use();
        let result = self.run_on_embed_pool(work);
        residency::end_use(kind, matches!(result, Ok(Ok(_))));
        result
    }

    /// Run `work` on the bounded [`embed_pool`] and block the caller until it finishes.
    ///
    /// Not `ThreadPool::install`: when the caller is a worker of a *different* rayon pool (the scan
    /// pool), `install` parks it in rayon's wait loop, which keeps executing queued jobs from the
    /// caller's own pool while it waits. A scan worker holding a document slot then picked up another
    /// document, blocked on the same slot, and the scan deadlocked (`max_concurrent_documents = 1`
    /// with one scan thread hung forever; with more threads every slot ends up held by a blocked
    /// frame). A plain channel wait never runs foreign work.
    fn run_on_embed_pool<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let pool = embed_pool(self.max_embed_threads)?;
        if pool.current_thread_index().is_some() {
            // Already on an embed worker: blocking it on its own pool could starve the pool.
            return Ok(work());
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // rayon aborts the whole process when a `spawn`ed closure unwinds (no panic handler is
        // installed), so the panic must be contained here and reported through the channel.
        pool.spawn(move || {
            let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
        });
        match rx.recv() {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) | Err(_) => Err(anyhow!("embedding worker panicked")),
        }
    }
}

/// Embed `texts` through `embed_window` one [`windows::plan_windows`] window at a time (at most
/// `batch_size` texts, `0` counting as `1`, and `batch_tokens` padded token positions each),
/// concatenating the vectors in input order. A caller handing over every chunk of a file at once
/// therefore never makes the model hold more than one window's activations, and each window is a
/// separate call on the embed pool, so memory is returned between windows. The first failing
/// window fails the whole call.
fn embed_in_windows<F>(
    texts: &[&str],
    batch_size: usize,
    batch_tokens: usize,
    mut embed_window: F,
) -> Result<Vec<Vec<f32>>>
where
    F: FnMut(&[&str]) -> Result<Vec<Vec<f32>>>,
{
    let mut vectors = Vec::with_capacity(texts.len());
    for window in windows::plan_windows(texts, batch_size, batch_tokens) {
        vectors.extend(embed_window(&texts[window])?);
    }
    Ok(vectors)
}

/// `query` with `prefix` in front, when there is one and the query does not already carry it.
pub fn with_query_prefix(prefix: Option<&str>, query: &str) -> String {
    match prefix {
        Some(prefix) if !query.starts_with(prefix) => format!("{prefix}{query}"),
        _ => query.to_string(),
    }
}

/// Rerank `documents` against `query` with xberg's cross-encoder `preset`. The reranker is one of the
/// engines [`release_engines`] drops, so the call is on the residency books like a request's
/// embedding: in flight it holds the engines, and one that ran leaves them resident until the idle
/// release. A reranker that failed to load is not tried again for a while, so an offline machine
/// does not retry the download on every search.
#[cfg(any(feature = "documents", feature = "code-search"))]
#[deprecated(note = "use `Reranker`; its implementations keep this bookkeeping and name no xberg type")]
pub fn rerank(
    query: String,
    documents: Vec<String>,
    config: &xberg::core::config::RerankerConfig,
    preset: &str,
) -> Result<Vec<xberg::RerankedDocument>> {
    rerank_tracked(preset, || {
        xberg::rerank(query, documents, config).map_err(anyhow::Error::from)
    })
}

/// [`rerank`] around any model call `work`.
#[cfg(any(feature = "documents", feature = "code-search"))]
fn rerank_tracked<T>(preset: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    load_failure::RERANKER.recent(preset)?;
    residency::state().begin_use();
    let result = work();
    residency::end_use(Use::Request, result.is_ok());
    load_failure::RERANKER.remember(preset, result)
}

/// A stand-in for the document embedder, settable by integration tests (the `test-support`
/// feature): `Some(f)` makes every document embedding call answer with `f(texts, dim)`, so a test
/// can make the embedder fail, then work, without a model.
#[cfg(all(feature = "test-support", feature = "documents"))]
pub mod test_document_embedder {
    use std::sync::RwLock;

    /// Embeds `texts` at `dim`, or fails with a reason.
    pub type Embed = fn(&[&str], u16) -> Result<Vec<Vec<f32>>, String>;

    static OVERRIDE: RwLock<Option<Embed>> = RwLock::new(None);

    /// Install (or with `None` remove) the stand-in.
    pub fn set(embed: Option<Embed>) {
        *OVERRIDE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = embed;
    }

    pub(crate) fn get() -> Option<Embed> {
        *OVERRIDE.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The error a model that could not be loaded raises, for tests of the code that classifies it.
#[cfg(test)]
pub(crate) fn load_failure_for_test(reason: &str) -> anyhow::Error {
    anyhow::Error::new(load_failure::LoadFailure(reason.to_string()))
}

/// A model that could not be loaded (offline, a failed download, no ONNX runtime) is not tried
/// again by every call for a while: each attempt can take as long as the download timeout.
mod load_failure {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use anyhow::Result;

    /// A model that could not be loaded. It is raised where the failure is first recognised, so
    /// [`super::embed_failure`] tells it from one input failing by type, not by its text. It
    /// displays as the whole cause chain of the failure it stands for.
    #[derive(Debug)]
    pub(crate) struct LoadFailure(pub(super) String);

    impl std::fmt::Display for LoadFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for LoadFailure {}

    /// Whether `error` is a model that could not be loaded, as raised by [`Memo::recent`] or
    /// [`Memo::remember`].
    pub(crate) fn is_load_failure(error: &anyhow::Error) -> bool {
        error.downcast_ref::<LoadFailure>().is_some()
    }

    /// How long a load failure is answered from memory before the model is tried again.
    pub(super) const RETRY_AFTER: Duration = Duration::from_secs(60);

    /// The last load failure of one kind of model: its name, when, and why.
    pub(super) struct Memo(Mutex<Option<(String, Instant, String)>>);

    /// The embedding model's.
    static EMBEDDER: Memo = Memo(Mutex::new(None));

    /// The cross-encoder reranker's, kept apart so neither model's failure holds back the other.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(super) static RERANKER: Memo = Memo(Mutex::new(None));

    /// The remembered failure of the embedding `model`, while it is recent.
    pub(super) fn recent(model: &str) -> Result<()> {
        EMBEDDER.recent(model)
    }

    /// [`Memo::remember`] for the embedding model.
    pub(super) fn remember<T>(model: &str, result: Result<T>) -> Result<T> {
        EMBEDDER.remember(model, result)
    }

    impl Memo {
        /// A memo that remembers nothing.
        #[cfg(test)]
        pub(super) const fn new() -> Self {
            Self(Mutex::new(None))
        }

        /// The remembered failure of `model`, while it is recent.
        pub(super) fn recent(&self, model: &str) -> Result<()> {
            let failed = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match failed.as_ref() {
                Some((name, at, reason)) if name == model && at.elapsed() < RETRY_AFTER => {
                    Err(anyhow::Error::new(LoadFailure(format!(
                        "{reason} (a load failure less than {} s ago; not retried yet)",
                        RETRY_AFTER.as_secs()
                    ))))
                }
                _ => Ok(()),
            }
        }

        /// Pass `result` through, remembering it when it failed to load `model`, forgetting any
        /// earlier failure when it succeeded.
        pub(super) fn remember<T>(&self, model: &str, result: Result<T>) -> Result<T> {
            let mut failed = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match result {
                Ok(value) => {
                    *failed = None;
                    Ok(value)
                }
                Err(error) if looks_like_load_failure(&format!("{error:#}")) => {
                    let reason = format!("{error:#}");
                    *failed = Some((model.to_string(), Instant::now(), reason.clone()));
                    Err(anyhow::Error::new(LoadFailure(reason)))
                }
                Err(error) => Err(error),
            }
        }
    }

    /// Whether an embedding error is the model failing to load rather than one input failing.
    pub(super) fn looks_like_load_failure(message: &str) -> bool {
        let message = message.to_ascii_lowercase();
        [
            "download",
            "huggingface",
            "onnx",
            "missing dependency",
            "no such file",
            "network",
            "connect",
            "offline mode",
        ]
        .iter()
        .any(|marker| message.contains(marker))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes the tests that move or read the process-wide release counter, which `cargo test`
    /// would otherwise run on parallel threads of one process.
    static RELEASE_COUNTER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_release_counter() -> std::sync::MutexGuard<'static, ()> {
        RELEASE_COUNTER.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn releasing_with_no_resident_engine_is_counted_and_drops_nothing() {
        let _serial = lock_release_counter();
        let before = engine_releases();
        let dropped = release_engines();
        assert!(engine_releases() > before, "the release was not counted");
        assert_eq!(
            dropped, 0,
            "no test in this module loads a model, so nothing is resident"
        );
    }

    #[test]
    fn a_pass_that_embedded_nothing_keeps_the_engine_a_request_loaded() {
        let _serial = lock_release_counter();
        // With INFO enabled, as in the daemon: the release must not depend on a log level.
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .finish();
        residency::state().begin_use();
        residency::end_use(Use::Request, true);
        let before = engine_releases();
        tracing::subscriber::with_default(subscriber, || {
            drop(begin_embed_pass());
            drop(begin_embed_pass());
        });
        assert_eq!(
            engine_releases(),
            before,
            "a pass released an engine it never loaded, so the next search reloads the model"
        );
    }

    #[test]
    fn embed_pass_guards_nest_and_count_down() {
        let _serial = lock_release_counter();
        let base = embed_passes_in_flight();
        let first = begin_embed_pass();
        let second = begin_embed_pass();
        assert!(embed_passes_in_flight() >= base + 2);
        drop(first);
        assert!(
            embed_passes_in_flight() > base,
            "a pass is still running after the first ends"
        );
        drop(second);
    }

    /// The scan deadlock: a scan worker holding a document slot blocked on the embed pool via
    /// `ThreadPool::install`, which parks a rayon worker in a loop that executes other queued jobs of
    /// ITS pool. It picked up a second document, which blocked on the slot the first frame held.
    /// One scan thread and one slot reproduce it deterministically: with `install` this test hangs.
    #[test]
    fn waiting_on_the_embed_pool_never_runs_foreign_work_on_the_waiting_worker() {
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        let embedder = SharedEmbedder::load("fast", 2, 8).expect("fast preset");
        let scan_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("scan pool");
        let slot = Arc::new(Mutex::new(()));
        let (done_tx, done_rx) = mpsc::channel();
        let (first_in_tx, first_in_rx) = mpsc::channel();

        let (holder_slot, holder_embedder, holder_done) = (Arc::clone(&slot), embedder.clone(), done_tx.clone());
        scan_pool.spawn(move || {
            let _held = holder_slot.lock().unwrap();
            first_in_tx.send(()).ok();
            // Give the second job time to be queued behind us, then wait on the embed pool.
            std::thread::sleep(Duration::from_millis(50));
            let answer = holder_embedder.run_on_embed_pool(|| 7).expect("embed pool result");
            holder_done.send(("first", answer)).ok();
        });
        first_in_rx.recv().expect("first job started");
        let second_slot = Arc::clone(&slot);
        scan_pool.spawn(move || {
            let _held = second_slot.lock().unwrap();
            done_tx.send(("second", 0)).ok();
        });

        let mut finished = vec![
            done_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("deadlock: the waiting worker ran the second job inside the first"),
            done_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("second job never ran"),
        ];
        finished.sort_unstable();
        assert_eq!(finished, vec![("first", 7), ("second", 0)]);
    }

    #[test]
    fn a_panicking_embed_job_is_an_error_not_a_hang() {
        let embedder = SharedEmbedder::load("fast", 2, 8).expect("fast preset");
        let result = embedder.run_on_embed_pool(|| -> u8 { panic!("boom") });
        assert!(result.is_err());
    }

    #[test]
    fn provider_setting_maps_onto_xberg_acceleration() {
        use xberg::core::config::ExecutionProviderType as Provider;
        assert!(
            acceleration(OnnxProvider::Auto).is_none(),
            "auto defers to xberg's platform default"
        );
        for (setting, expected) in [
            (OnnxProvider::Cpu, Provider::Cpu),
            (OnnxProvider::CoreMl, Provider::CoreMl),
            (OnnxProvider::Cuda, Provider::Cuda),
            (OnnxProvider::TensorRt, Provider::TensorRt),
        ] {
            assert_eq!(acceleration(setting).expect("pinned provider").provider, expected);
        }
        assert_eq!(
            OnnxProvider::default(),
            OnnxProvider::Cpu,
            "the bounded-memory provider is the default"
        );
    }

    #[test]
    fn bound_ort_memory_is_first_call_wins() {
        bound_ort_memory(2);
        // A second call with another value is a no-op (it must not clear live engine caches).
        bound_ort_memory(7);
    }

    #[test]
    fn a_one_shot_scan_gives_ort_the_cores_the_embed_pool_leaves() {
        use EmbedProcess::OneShotScan;
        // W = max(2, cores / 4) callers plus n - 1 spawned ORT threads add up to the core count.
        assert_eq!(ort_intra_threads(OneShotScan, 0, 4), 3);
        assert_eq!(ort_intra_threads(OneShotScan, 0, 10), 9);
        assert_eq!(ort_intra_threads(OneShotScan, 0, 16), 13);
        assert_eq!(ort_intra_threads(OneShotScan, 0, 2), 1);
        assert_eq!(ort_intra_threads(OneShotScan, 0, 1), 1);
        assert_eq!(ort_intra_threads(OneShotScan, 0, 0), 1);
    }

    #[test]
    fn the_daemon_keeps_its_fixed_ort_budget_whatever_is_configured() {
        assert_eq!(ort_intra_threads(EmbedProcess::Daemon, 0, 16), DAEMON_ORT_THREADS);
        assert_eq!(ort_intra_threads(EmbedProcess::Daemon, 12, 16), DAEMON_ORT_THREADS);
    }

    #[test]
    fn an_interactive_process_keeps_the_embed_pool_width() {
        assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 0, 16), 4);
        assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 0, 4), 2);
        assert_eq!(
            ort_intra_threads(EmbedProcess::Interactive, 0, rayon::current_num_threads()),
            resolve_embed_threads(0)
        );
    }

    #[test]
    fn an_explicit_embed_thread_setting_wins_outside_the_daemon() {
        assert_eq!(ort_intra_threads(EmbedProcess::OneShotScan, 3, 16), 3);
        assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 6, 4), 6);
    }

    fn windowed(texts: &[&str], batch_size: usize) -> (Vec<usize>, Result<Vec<Vec<f32>>>) {
        let mut sizes = Vec::new();
        let result = embed_in_windows(texts, batch_size, usize::MAX, |window| {
            sizes.push(window.len());
            Ok(window.iter().map(|text| vec![text.len() as f32]).collect())
        });
        (sizes, result)
    }

    #[test]
    fn embed_in_windows_submits_at_most_batch_size_texts_per_call() {
        let texts = ["a", "bb", "ccc", "dddd", "eeeee"];
        for (batch_size, expected) in [
            (2, vec![2, 2, 1]),
            (5, vec![5]),
            (32, vec![5]),
            (1, vec![1; 5]),
            (0, vec![1; 5]),
        ] {
            let (sizes, result) = windowed(&texts, batch_size);
            assert_eq!(sizes, expected, "batch_size {batch_size}");
            assert_eq!(
                result.expect("every window embeds"),
                vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
                "vectors keep input order across windows (batch_size {batch_size})"
            );
        }
    }

    #[test]
    fn embed_in_windows_makes_no_call_for_no_texts() {
        let (sizes, result) = windowed(&[], 8);
        assert!(sizes.is_empty());
        assert!(result.expect("nothing to embed").is_empty());
    }

    #[test]
    fn embed_in_windows_stops_at_the_first_failing_window() {
        let texts = ["a", "b", "c", "d", "e"];
        let mut calls = 0;
        let error = embed_in_windows(&texts, 2, usize::MAX, |window| {
            calls += 1;
            if calls == 2 {
                return Err(anyhow!("window failed"));
            }
            Ok(window.iter().map(|_| vec![0.0]).collect())
        })
        .expect_err("the second window fails the call");
        assert_eq!(error.to_string(), "window failed");
        assert_eq!(calls, 2, "no window runs after the failure");
    }

    #[test]
    fn resolve_embed_threads_nonzero_passthrough() {
        assert_eq!(resolve_embed_threads(4), 4);
        assert_eq!(resolve_embed_threads(1), 1);
        assert_eq!(resolve_embed_threads(16), 16);
    }

    #[test]
    fn resolve_embed_threads_zero_gives_auto() {
        let got = resolve_embed_threads(0);
        let expected = std::cmp::max(2, rayon::current_num_threads() / 4);
        assert_eq!(
            got, expected,
            "resolve_embed_threads(0) should yield max(2, cores/4) = {expected}"
        );
        assert!(got >= 2, "auto embed cap must be >= 2, got {got}");
    }

    #[test]
    fn a_load_failure_is_remembered_for_a_while_and_cleared_by_a_success() {
        let model = "load-failure-test-model";
        assert!(super::load_failure::recent(model).is_ok());
        let failed: Result<()> = Err(anyhow!("download of model weights failed: offline"));
        assert!(super::load_failure::remember(model, failed).is_err());
        let recent = super::load_failure::recent(model).unwrap_err().to_string();
        assert!(recent.contains("offline") && recent.contains("not retried"), "{recent}");
        assert!(super::load_failure::recent("another-model").is_ok());
        let one_input: Result<()> = Err(anyhow!("embed: input text must not be empty"));
        let _ = super::load_failure::remember("other", one_input);
        assert!(
            super::load_failure::recent("other").is_ok(),
            "one input failing is not a load failure"
        );
        assert!(super::load_failure::remember(model, Ok(())).is_ok());
        assert!(super::load_failure::recent(model).is_ok());
    }

    /// The class is raised where the failure is recognised: a load failure that went through the
    /// memo reaches `embed_failure` as an unavailable model, a failed input as a retryable embed.
    #[test]
    fn a_failure_is_classed_where_it_is_raised() {
        let (memo, model) = (super::load_failure::Memo::new(), "classified-model");
        let missing = memo
            .remember(model, Err::<(), _>(anyhow!("offline mode: not in the cache")))
            .unwrap_err();
        assert!(matches!(embed_failure(&missing), RetrievalError::ModelUnavailable(_)));
        let remembered = memo.recent(model).unwrap_err();
        assert!(matches!(
            embed_failure(&remembered),
            RetrievalError::ModelUnavailable(_)
        ));
        assert!(memo.remember(model, Ok(())).is_ok());
        let input = memo
            .remember(model, Err::<(), _>(anyhow!("input text must not be empty")))
            .unwrap_err();
        let class = embed_failure(&input);
        assert!(matches!(class, RetrievalError::Embed(_)), "{class:?}");
        assert!(class.retryable());
    }

    #[test]
    fn loading_an_unknown_preset_is_an_unavailable_model() {
        let error = SharedEmbedder::load("no-such-preset", 1, 1)
            .err()
            .expect("no such preset");
        assert!(matches!(error, RetrievalError::ModelUnavailable(_)), "{error:?}");
        assert!(!error.retryable());
    }

    #[test]
    fn a_model_missing_from_the_cache_in_offline_mode_is_a_load_failure() {
        let missing = anyhow!(
            "Hugging Face offline mode is enabled and 'bge-base-en-v1.5/model.onnx' from \
             xberg-io/embedding-models@main is not available in the local cache"
        );
        assert!(super::load_failure::looks_like_load_failure(&format!("{missing:#}")));
        assert!(!super::load_failure::looks_like_load_failure(
            "embed: input text must not be empty"
        ));
    }

    /// The reranker is held on the residency books while it runs, and a reranker that failed to load
    /// is answered from memory instead of being tried (and its download retried) on every search
    /// (review 3 S5).
    #[cfg(any(feature = "documents", feature = "code-search"))]
    #[test]
    fn a_rerank_is_tracked_and_its_load_failure_remembered() {
        let preset = "rerank-memo-test-preset";
        let in_use = super::rerank_tracked(preset, || Ok(residency::state().in_use())).unwrap();
        assert!(in_use >= 1, "the rerank ran outside the residency books");
        let failed: Result<()> = super::rerank_tracked(preset, || Err(anyhow!("download of the reranker failed")));
        assert!(failed.is_err());
        let mut ran = false;
        let again = super::rerank_tracked(preset, || {
            ran = true;
            Ok(())
        });
        assert!(!ran, "a remembered load failure is not tried again");
        assert!(again.unwrap_err().to_string().contains("not retried"));
        assert!(
            super::load_failure::recent(preset).is_ok(),
            "a reranker failure does not hold back the embedder"
        );
    }

    #[test]
    fn an_unknown_preset_names_every_preset() {
        let error = super::preset_dimension("no-such-preset").unwrap_err().to_string();
        for preset in xberg::embeddings::EMBEDDING_PRESETS.iter() {
            assert!(error.contains(preset.name.as_str()), "{error}");
        }
    }

    #[test]
    fn a_query_prefix_is_added_once() {
        assert_eq!(super::with_query_prefix(Some("query: "), "rivers"), "query: rivers");
        assert_eq!(
            super::with_query_prefix(Some("query: "), "query: rivers"),
            "query: rivers"
        );
        assert_eq!(super::with_query_prefix(None, "rivers"), "rivers");
    }
}
