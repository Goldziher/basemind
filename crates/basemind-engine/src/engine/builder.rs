//! `Engine::builder()`: a self-contained engine that installs nothing process-wide (ADR-0050).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::config::engine::{self as engine_config, EngineConfig};
use crate::engine::EngineError;
use crate::engine::handle::{Engine, Seams, refusal, same_config};
use crate::engine::tokens::TokenEstimate;
use crate::memory_probe::MemoryProbe;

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
/// every setting, the trust grants included; the second is refused otherwise. Readers below the
/// engine layer still read the process default until they take the per-engine context.
#[derive(Default, Clone)]
pub struct EngineBuilder {
    config: Option<EngineConfig>,
    seams: Seams,
}

impl fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("config", &self.config)
            .field("memory_probe", &self.seams.memory_probe.is_some())
            .field("token_estimate", &self.seams.token_estimate.is_some())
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
    /// its own usage and limit here.
    #[must_use]
    pub fn memory_probe(mut self, probe: Arc<dyn MemoryProbe>) -> Self {
        self.seams.memory_probe = Some(probe);
        self
    }

    /// Budget `max_tokens` by `estimate` instead of bytes / 4, in every workspace opened under the
    /// engine, so a client that budgets in another unit gets `budgeted` and `next_cursor` that match it.
    #[must_use]
    pub fn token_estimate(mut self, estimate: Arc<dyn TokenEstimate>) -> Self {
        self.seams.token_estimate = Some(estimate);
        self
    }

    /// Run `reranker` in the rerank stage of `code_search` and `docs_search` of every workspace opened
    /// under the engine, in place of xberg's cross-encoder; [`crate::embeddings::NoReranker`] skips
    /// the stage.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn reranker(mut self, reranker: Arc<dyn crate::embeddings::Reranker>) -> Self {
        self.seams.reranker = Some(reranker);
        self
    }

    /// Build the engine.
    ///
    /// # Errors
    ///
    /// [`EngineError::Unavailable`] when another live engine, or the process default, already uses
    /// the same data home with a different configuration.
    pub fn build(self) -> Result<Engine, EngineError> {
        let config = self
            .config
            .unwrap_or_else(|| EngineConfig::clone(&engine_config::current()));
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
        let config = Arc::new(config);
        live.push(Arc::downgrade(&config));
        Ok(Engine::isolated(config, self.seams))
    }
}
