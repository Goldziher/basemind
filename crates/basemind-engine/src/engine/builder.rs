//! `Engine::builder()`: a self-contained engine that installs nothing process-wide (ADR-0050).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::config::engine::{self as engine_config, EngineConfig};
use crate::engine::EngineError;
use crate::engine::handle::{Engine, Seams, refusal, same_config};
use crate::engine::pools::EnginePools;
use crate::engine::tokens::TokenEstimate;
use crate::memory_probe::{MemoryProbe, ProbeSetting};

/// The configurations of the live isolated engines. A weak reference, so a dropped engine releases
/// its data home for another configuration.
static ISOLATED: Mutex<Vec<Weak<EngineConfig>>> = Mutex::new(Vec::new());

/// The live isolated engines' configurations, locked. Take it before the process default's lock,
/// as [`EngineBuilder::build`] does, so two constructors never wait on each other.
pub(super) type Live = MutexGuard<'static, Vec<Weak<EngineConfig>>>;

pub(super) fn lock_live() -> Live {
    let mut live = ISOLATED.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|weak| weak.strong_count() > 0);
    live
}

/// A live isolated engine's configuration that shares `config`'s data home with other settings.
pub(super) fn isolated_conflict(live: &Live, config: &EngineConfig) -> Option<Arc<EngineConfig>> {
    live.iter()
        .filter_map(Weak::upgrade)
        .find(|other| other.data_root.same_home(&config.data_root) && !same_config(other, config))
}

/// Configures and builds an [`Engine`] that owns its configuration.
///
/// Unlike [`Engine::new`] it does not install the configuration as the process default, so two
/// engines built here may use different data homes. Two engines on one data home must agree on
/// every setting, the trust grants included; the second is refused otherwise. The pool widths below
/// are not configuration: two engines on one data home may size their pools differently. Readers
/// below the engine layer still read the process default until they take the per-engine context.
#[derive(Default, Clone)]
pub struct EngineBuilder {
    config: Option<EngineConfig>,
    seams: Seams,
    memory_probe: Option<Arc<dyn MemoryProbe>>,
    scan_threads: Option<usize>,
    embed_threads: Option<usize>,
    extract_threads: Option<usize>,
    store_blocking_threads: Option<usize>,
}

impl fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("config", &self.config)
            .field("memory_probe", &self.memory_probe.is_some())
            .field("token_estimate", &self.seams.token_estimate.is_some())
            .field("events", &self.seams.events.is_listening())
            .field("scan_threads", &self.scan_threads)
            .field("embed_threads", &self.embed_threads)
            .field("extract_threads", &self.extract_threads)
            .field("store_blocking_threads", &self.store_blocking_threads)
            .finish()
    }
}

impl EngineBuilder {
    /// Use `config` for the engine; without it the engine takes the process default's.
    #[must_use]
    pub fn config(mut self, config: EngineConfig) -> Self {
        self.config = Some(config);
        self
    }

    /// Read the footprint gate's memory numbers from `probe` instead of [`crate::sysres`]. An embedder
    /// that owns the memory budget (an editor, a program sharing its process with other work) reports
    /// its own usage and limit here; every scan admission point of this engine's workspaces reads it.
    #[must_use]
    pub fn memory_probe(mut self, probe: Arc<dyn MemoryProbe>) -> Self {
        self.memory_probe = Some(probe);
        self
    }

    /// Budget `max_tokens` by `estimate` instead of bytes / 4, in every workspace opened under the
    /// engine, so a client that budgets in another unit gets `budgeted` and `next_cursor` that match it.
    #[must_use]
    pub fn token_estimate(mut self, estimate: Arc<dyn TokenEstimate>) -> Self {
        self.seams.token_estimate = Some(estimate);
        self
    }

    /// Report this engine's events to `sink`, in place of the process default
    /// ([`crate::events::set_events`]). Every workspace, scan and admission gate opened under the
    /// engine uses it, and it keeps reporting there however the process default changes afterwards.
    #[must_use]
    pub fn events(mut self, sink: Arc<dyn crate::events::EngineEvents>) -> Self {
        self.seams.events = crate::events::Sink::fixed(sink);
        self
    }

    /// Run `reranker` in the rerank stage of `code_search` and `docs_search` of every workspace opened
    /// under the engine, in place of xberg's cross-encoder; [`crate::embeddings::NoReranker`] skips
    /// the stage.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn reranker(mut self, reranker: Arc<dyn crate::rerank_seam::Reranker>) -> Self {
        self.seams.reranker = Some(reranker);
        self
    }

    /// Run every workspace's vector searches and scan writes through `retrieval` instead of this
    /// build's own LanceDB stores. A host that supplies an in-memory backend keeps the engine from
    /// creating a Lance directory at all.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn retrieval(mut self, retrieval: crate::scan_retrieval::Retrieval) -> Self {
        self.seams.retrieval = Some(retrieval);
        self
    }

    /// Size this engine's scan pool to `threads` workers (`0` = one per logical CPU) instead of the
    /// process default. The engine owns the pool, so another engine of the same process may use a
    /// different width without either waiting on the other (ADR-0050 decision 7).
    #[must_use]
    pub fn scan_threads(mut self, threads: usize) -> Self {
        self.scan_threads = Some(threads);
        self
    }

    /// Size this engine's embedding pool to `threads` workers (`0` = auto) instead of the process
    /// default.
    #[must_use]
    pub fn embed_threads(mut self, threads: usize) -> Self {
        self.embed_threads = Some(threads);
        self
    }

    /// Give this engine's document-extraction runtime `threads` worker threads (`0` = the platform
    /// default) instead of the process default's.
    #[must_use]
    pub fn extract_threads(mut self, threads: usize) -> Self {
        self.extract_threads = Some(threads);
        self
    }

    /// Cap the blocking pool of each vector store this engine opens at `threads` instead of the
    /// process default (`STORE_BLOCKING_THREADS`, 64). Each store still owns its own runtime.
    #[must_use]
    pub fn store_blocking_threads(mut self, threads: usize) -> Self {
        self.store_blocking_threads = Some(threads);
        self
    }

    /// Build the engine.
    ///
    /// # Errors
    ///
    /// [`EngineError::Unavailable`] when another live engine, or the process default, already uses
    /// the same data home with a different configuration.
    pub fn build(self) -> Result<Engine, EngineError> {
        let mut config = self
            .config
            .unwrap_or_else(|| EngineConfig::clone(&engine_config::current()));
        if let Some(probe) = self.memory_probe {
            config.memory_probe = ProbeSetting::new(probe);
        }
        let mut live = lock_live();
        if let Some(other) = isolated_conflict(&live, &config) {
            return Err(EngineError::unavailable(refusal(&other, &config)));
        }
        let defaults = Engine::process_default()
            .into_iter()
            .chain(engine_config::is_installed().then(engine_config::current));
        for other in defaults {
            if other.data_root.same_home(&config.data_root) && !same_config(&other, &config) {
                return Err(EngineError::unavailable(refusal(&other, &config)));
            }
        }
        let pools = Arc::new(EnginePools::new(
            self.scan_threads,
            self.embed_threads,
            self.extract_threads,
            self.store_blocking_threads,
            config.memory_probe.clone(),
        ));
        let config = Arc::new(config);
        live.push(Arc::downgrade(&config));
        Ok(Engine::isolated(config, self.seams, pools))
    }
}
