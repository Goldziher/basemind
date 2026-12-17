//! One component session: the configuration, the indexed Rust files, and the loaded engine, with
//! the budgets that keep a deep resolution from outrunning the scan.
//!
//! Every way the engine can be unavailable (switched off, no root, too many files, a load that
//! failed or timed out) ends the same way: each lookup answers `None`, which the host reads as "use
//! the built-in resolution". A lookup the engine answers wrongly is not possible to detect, so the
//! session only returns targets inside the indexed corpus.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use basemind_component_protocol::{ModuleBatchResult, ModuleItem};

use crate::analyzer::{Analyzer, AnalyzerError, Loader};
use crate::locate::locate;
use crate::memory::{self, Reader};
use crate::settings::{Budgets, Configuration, Settings};

/// How often a load in progress reads the helper's resident set.
const MEMORY_POLL: Duration = Duration::from_millis(250);

/// The manifest every Cargo workspace answer depends on.
const MANIFEST: &str = "Cargo.toml";

pub(crate) enum Engine {
    /// Not loaded yet; the first lookup loads it.
    Idle,
    Ready(Box<dyn Analyzer>),
    /// Why the engine will not answer this session.
    Unavailable(String),
}

/// A component session over a [`Loader`].
pub struct Session<L: Loader> {
    loader: Arc<L>,
    settings: Settings,
    budgets: Budgets,
    pub(crate) root: Option<PathBuf>,
    indexed: HashSet<String>,
    pub(crate) engine: Engine,
    /// The `[components.limits] memory_mb` ceiling, when the host sent one.
    memory_mb: Option<u64>,
    /// How this session reads its own resident set.
    rss: Reader,
}

impl<L: Loader> Session<L> {
    /// A session with default settings: off, so every lookup misses until `Configure` arrives.
    #[must_use]
    pub fn new(loader: L) -> Self {
        let settings = Settings::default();
        Self {
            loader: Arc::new(loader),
            budgets: Budgets::from(&settings),
            settings,
            root: None,
            indexed: HashSet::new(),
            engine: Engine::Idle,
            memory_mb: None,
            rss: memory::resident_mb,
        }
    }

    /// Apply a `Configure` payload, dropping any loaded engine.
    ///
    /// # Errors
    ///
    /// The payload does not parse; the session keeps its previous configuration.
    pub fn configure(&mut self, toml: &str) -> Result<(), String> {
        let Configuration {
            root,
            settings,
            memory_mb,
        } = Configuration::parse(toml)?;
        self.budgets = Budgets::from(&settings);
        self.settings = settings;
        self.root = root;
        self.memory_mb = memory_mb;
        self.engine = Engine::Idle;
        Ok(())
    }

    /// Replace the corpus with the Rust files of `files`, dropping any loaded engine. A corpus
    /// over `max_files` makes the engine unavailable for the session.
    pub fn index(&mut self, files: &[String]) {
        self.indexed = files.iter().filter(|file| file.ends_with(".rs")).cloned().collect();
        let count = u64::try_from(self.indexed.len()).unwrap_or(u64::MAX);
        self.engine = if count > self.settings.max_files {
            Engine::Unavailable(format!(
                "{count} indexed Rust files exceed [code_intel.rust_analyzer] max_files = {}",
                self.settings.max_files
            ))
        } else {
            Engine::Idle
        };
    }

    /// The time budget of one batch.
    #[must_use]
    pub fn batch_budget(&self) -> std::time::Duration {
        self.budgets.batch
    }

    /// Read the resident set through `reader` instead of the operating system.
    #[cfg(test)]
    pub(crate) fn set_reader(&mut self, reader: Reader) {
        self.rss = reader;
    }

    /// The message of a memory failure, when the engine was given up for passing its ceiling. The
    /// host reports it as the component's failure and falls back to its built-in resolution.
    #[must_use]
    pub fn memory_failure(&self) -> Option<&str> {
        self.unavailable_reason().filter(|reason| reason.starts_with("memory:"))
    }

    /// Why the engine will not answer, once a lookup has found out.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        match &self.engine {
            Engine::Unavailable(reason) => Some(reason),
            Engine::Idle | Engine::Ready(_) => None,
        }
    }

    /// Answer `lookups`, each by its own deadline check: a lookup that starts at or after
    /// `deadline` misses. Reads name every importer and answered target, the manifest and the
    /// root, so a non-empty batch is never reported as having read nothing.
    pub fn resolve(&mut self, lookups: &[ModuleItem], deadline: Instant) -> ModuleBatchResult {
        self.ensure_engine();
        self.enforce_memory();
        let mut reads: BTreeSet<String> = BTreeSet::from([String::new(), MANIFEST.to_owned()]);
        let targets = lookups
            .iter()
            .map(|lookup| {
                reads.insert(lookup.importer.clone());
                let target = self.lookup(lookup, deadline);
                reads.extend(target.clone());
                target
            })
            .collect();
        ModuleBatchResult {
            targets,
            reads: reads.into_iter().collect(),
        }
    }

    fn lookup(&mut self, lookup: &ModuleItem, deadline: Instant) -> Option<String> {
        if lookup.submodule || Instant::now() >= deadline {
            return None;
        }
        let root = self.root.clone()?;
        let Engine::Ready(analyzer) = &mut self.engine else {
            return None;
        };
        let source = match std::fs::read_to_string(root.join(&lookup.importer)) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("resolver-rust: reading {}: {error}", lookup.importer);
                return None;
            }
        };
        let offset = locate(&source, &lookup.specifier)?;
        match analyzer.definition_file(&lookup.importer, offset) {
            Ok(target) => target.filter(|file| self.indexed.contains(file)),
            Err(error) => {
                eprintln!(
                    "resolver-rust: resolving {} in {}: {error}",
                    lookup.specifier, lookup.importer
                );
                None
            }
        }
    }

    /// Give up a loaded engine whose resident set passed the ceiling: dropping the analysis host
    /// returns its memory, and every later lookup misses.
    pub(crate) fn enforce_memory(&mut self) {
        if !matches!(self.engine, Engine::Ready(_)) {
            return;
        }
        if let Some(message) = self.over_ceiling() {
            eprintln!("resolver-rust: {message}");
            self.engine = Engine::Unavailable(message);
        }
    }

    /// The message naming the ceiling, when this process's resident set is over it.
    fn over_ceiling(&self) -> Option<String> {
        let limit = self.memory_mb?;
        memory::exceeded((self.rss)(), Some(limit))
    }

    pub(crate) fn ensure_engine(&mut self) {
        if !matches!(self.engine, Engine::Idle) {
            return;
        }
        self.engine = match self.load() {
            Ok(analyzer) => Engine::Ready(analyzer),
            Err(error) => {
                eprintln!("resolver-rust: {error}; lookups fall back to the built-in resolution");
                Engine::Unavailable(error.to_string())
            }
        };
    }

    /// Load the engine on a thread the session can abandon: a workspace load cannot be cancelled,
    /// and the supervisor restarts a helper that stays over budget.
    fn load(&self) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        if !self.settings.enabled {
            return Err(AnalyzerError::new("[code_intel.rust_analyzer] enabled is false"));
        }
        let root = self
            .root
            .clone()
            .ok_or_else(|| AnalyzerError::new("the Configure payload named no root"))?;
        let loader = Arc::clone(&self.loader);
        let settings = self.settings.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(loader.load(&root, &settings));
        });
        let started = Instant::now();
        loop {
            let left = self.budgets.load.saturating_sub(started.elapsed());
            match receiver.recv_timeout(MEMORY_POLL.min(left)) {
                Ok(loaded) => return loaded,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(AnalyzerError::new("the workspace loader panicked"));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(message) = self.over_ceiling() {
                        return Err(AnalyzerError::new(message));
                    }
                    if started.elapsed() >= self.budgets.load {
                        return Err(AnalyzerError::new(format!(
                            "loading the Cargo workspace took longer than load_timeout_secs ({})",
                            self.settings.load_timeout_secs
                        )));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
