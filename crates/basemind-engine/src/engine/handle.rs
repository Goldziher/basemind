//! The process's engine handle: it installs the [`EngineConfig`] every layer below reads in place
//! of the environment (ADR-0050).

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use crate::config::engine::{self as engine_config, EngineConfig};
use crate::data_root::DataRoot;
use crate::engine::EngineError;
use crate::engine::builder::{EngineBuilder, isolated_conflict, lock_live};
use crate::engine::pools::EnginePools;
use crate::engine::tokens::TokenEstimate;
use crate::memory_probe::MemoryProbe;

/// The configuration the first engine of this process installed. The blob store, the parser pool,
/// the daemon registry and the resource ceilings are process-wide, so every later engine shares it.
static BUILT: Mutex<Option<Arc<EngineConfig>>> = Mutex::new(None);

/// The engine of this process: the configuration every workspace it serves is read under.
///
/// A process has one configuration. The first `Engine::new` installs it; a later one with the same
/// configuration is another handle on it, and one with any other configuration is refused, so the
/// [`Engine::config`] of every handle is the configuration the library uses.
#[derive(Clone)]
pub struct Engine {
    config: Arc<EngineConfig>,
    seams: Seams,
    /// The pools and runtimes this engine's scans and stores use; the process default when the
    /// builder configured no width (ADR-0050 decision 7).
    pools: Arc<EnginePools>,
}

/// What a host plugs into an engine: every workspace opened under it takes these.
#[derive(Clone, Default)]
pub(super) struct Seams {
    pub(super) token_estimate: Option<Arc<dyn TokenEstimate>>,
    /// The host's events sink; the process default when the builder set none.
    pub(super) events: crate::events::Sink,
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(super) reranker: Option<Arc<dyn crate::rerank_seam::Reranker>>,
    /// The host's retrieval stack (its vector backend and scan lanes), in place of this build's.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(super) retrieval: Option<crate::scan_retrieval::Retrieval>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("config", &self.config)
            .field("memory_probe", &self.memory_probe().is_some())
            .field("token_estimate", &self.seams.token_estimate.is_some())
            .finish()
    }
}

impl Engine {
    /// Install `config` as this process's configuration, or return a handle on the installed one
    /// when `config` equals it (the data home compared as a directory, so a symlinked or trailing-`/`
    /// spelling of it is the same home).
    ///
    /// # Errors
    ///
    /// [`EngineError::Unavailable`] when this process already built an engine with another
    /// configuration, when its data home differs from the one already installed, or when a live
    /// [`Engine::builder`] engine uses the same data home with another configuration.
    pub fn new(config: EngineConfig) -> Result<Self, EngineError> {
        let live = lock_live();
        if let Some(other) = isolated_conflict(&live, &config) {
            return Err(EngineError::unavailable(refusal(&other, &config)));
        }
        let mut built = BUILT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(first) = built.as_ref() {
            if !same_config(first, &config) {
                return Err(EngineError::unavailable(refusal(first, &config)));
            }
            return Ok(Self {
                pools: Arc::new(EnginePools::from_config(first)),
                config: Arc::clone(first),
                seams: Seams::default(),
            });
        }
        let installed = engine_config::current();
        if engine_config::is_installed() && !installed.data_root.same_home(&config.data_root) {
            return Err(EngineError::unavailable(refusal(&installed, &config)));
        }
        let config = engine_config::install(config);
        *built = Some(Arc::clone(&config));
        Ok(Self {
            pools: Arc::new(EnginePools::from_config(&config)),
            config,
            seams: Seams::default(),
        })
    }

    /// A builder for a self-contained engine that installs nothing process-wide.
    pub fn builder() -> EngineBuilder {
        EngineBuilder::default()
    }

    /// An engine over `config` that did not install it as the process default.
    pub(super) fn isolated(config: Arc<EngineConfig>, seams: Seams, pools: Arc<EnginePools>) -> Self {
        Self { config, seams, pools }
    }

    /// Hand the workspace the seams this engine holds: its reranker and its token estimate, the
    /// pools and probe its scans run under, and the events sink it reports to.
    pub(super) fn equip(&self, workspace: &super::Workspace) {
        workspace.set_pools(Arc::clone(&self.pools));
        // A second engine equipping a workspace another one already equipped would silently keep the
        // first engine's sink; the workspace is opened once per engine, so that is a bug.
        debug_assert!(
            workspace.set_events(self.seams.events.clone()),
            "workspace already equipped with a sink"
        );
        if let Some(estimate) = &self.seams.token_estimate {
            workspace.set_token_estimate(Arc::clone(estimate));
        }
        #[cfg(any(feature = "documents", feature = "code-search"))]
        {
            if let Some(reranker) = &self.seams.reranker {
                workspace.set_reranker(Arc::clone(reranker));
            }
        }
        #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
        {
            if let Some(retrieval) = &self.seams.retrieval {
                workspace.set_retrieval(retrieval.clone());
            }
        }
    }

    /// The host's memory probe, when it supplied one through [`EngineBuilder::memory_probe`]; the
    /// footprint gate reads [`crate::sysres`] otherwise.
    pub fn memory_probe(&self) -> Option<&Arc<dyn MemoryProbe>> {
        self.config.memory_probe.custom()
    }

    /// The pools and runtimes this engine owns, with the process default for every width it did not
    /// configure.
    #[cfg(test)]
    pub(crate) fn pools(&self) -> &Arc<EnginePools> {
        &self.pools
    }

    /// The installed process default, when `Engine::new` has run in this process.
    pub(super) fn process_default() -> Option<Arc<EngineConfig>> {
        BUILT.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn data_root(&self) -> &DataRoot {
        &self.config.data_root
    }
}

#[cfg(test)]
impl Engine {
    /// A handle on `config` without checking it against the installed configuration. A test uses it
    /// to build an engine on another data home.
    pub(crate) fn unchecked_for_test(config: EngineConfig) -> Self {
        Self {
            pools: Arc::new(EnginePools::from_config(&config)),
            config: Arc::new(config),
            seams: Seams::default(),
        }
    }
}

/// `a` and `b` are one configuration: every setting equal, the data homes one directory.
pub(super) fn same_config(a: &EngineConfig, b: &EngineConfig) -> bool {
    a.data_root.same_home(&b.data_root)
        && *a
            == EngineConfig {
                data_root: a.data_root.clone(),
                ..b.clone()
            }
}

pub(super) fn refusal(installed: &EngineConfig, wanted: &EngineConfig) -> String {
    if installed.data_root.same_home(&wanted.data_root) {
        "this process already runs an engine with another configuration; every engine of a process \
         shares the first one's"
            .to_string()
    } else {
        format!(
            "this process already serves the data home {}; an engine for {} needs its own process",
            installed.data_root.path().display(),
            wanted.data_root.path().display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because the engine is process-wide: the steps would race as separate tests.
    #[test]
    fn a_process_has_one_engine_configuration() {
        let current = engine_config::current();
        let engine = Engine::new(EngineConfig::clone(&current)).expect("the process's own configuration");
        assert_eq!(engine.data_root(), &current.data_root);

        let again = Engine::new(EngineConfig::clone(&current)).expect("the same configuration again");
        assert!(
            Arc::ptr_eq(&engine.config, &again.config),
            "a handle on the installed one"
        );

        let mut spelled = EngineConfig::clone(&current);
        spelled.data_root = DataRoot::new(current.data_root.path().join("."));
        Engine::new(spelled).expect("another spelling of the same home");

        let mut granted = EngineConfig::clone(&current);
        granted.trust.allow_follow_symlinks = !granted.trust.allow_follow_symlinks;
        let refused = Engine::new(granted);
        assert!(matches!(refused, Err(EngineError::Unavailable(_))), "{refused:?}");

        let elsewhere = tempfile::tempdir().expect("tempdir");
        let refused = Engine::new(EngineConfig::new(DataRoot::new(elsewhere.path())));
        assert!(matches!(refused, Err(EngineError::Unavailable(_))), "{refused:?}");
        assert_eq!(
            DataRoot::current(),
            current.data_root,
            "a refused engine installs nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_home_is_the_same_home() {
        let home = tempfile::tempdir().expect("tempdir");
        let link = home.path().join("link");
        std::os::unix::fs::symlink(home.path(), &link).expect("symlink");
        let mut first = EngineConfig::new(DataRoot::new(home.path()));
        first.parse_timeout = std::time::Duration::from_millis(7);
        let mut second = first.clone();
        second.data_root = DataRoot::new(&link);
        assert!(same_config(&first, &second));
        second.parse_timeout = std::time::Duration::from_millis(8);
        assert!(!same_config(&first, &second));
    }
}
