//! The helper supervisor: one session per component, spawned on first need and reaped on idle,
//! on a spent restart budget, or when the supervisor is dropped.
//!
//! A session's work is a batch: up to 256 files or 8 MiB of content per call, pipelined
//! `max_in_flight` calls at a time. Every call carries a deadline; a child that misses it is
//! killed, which is the protocol's only cancellation (ADR-0063 point 4). A batch that fails
//! because the child died is not fatal to its siblings: the in-flight batch degrades and each of
//! its files is retried alone once (#848). The restart budget is the supervisor's, not alef's: a
//! crash drops the session's child, counts one restart, and the next call spawns a fresh one
//! through a fresh alef manager. Past `restart_budget` the component is unavailable for the rest of
//! the supervisor's life (one scan), with no further spawns.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ahash::AHashMap;
use basemind_component_protocol::{
    Configure, FileOutcome, ModuleBatch, ModuleBatchResult, ModuleIndex, ModuleItem, ProbeRecord, Request,
    ResolveBatch, ResolveBatchResult, Response, decode_response, encode_request,
};

use super::sidecar::{AlefOpener, validate_identity};
use super::{ComponentLimits, HelperOpener, HostError, Limits, OpenRequest, Sidecar};
use crate::components::{InstallPolicy, Installed, Registry};

#[path = "supervisor_documents.rs"]
mod documents_impl;

pub use documents_impl::{DocumentInput, ExtractReply};

/// One module lookup a module component answers: the importer, the specifier as extracted, and
/// the `from … import x` submodule shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleLookup {
    /// Repository-relative path of the importing file.
    pub importer: String,
    /// The specifier exactly as the extractor recorded it.
    pub specifier: String,
    /// The name a `from` import binds.
    pub imported: Option<String>,
    /// Resolve `imported` as a submodule of `package` rather than the specifier itself.
    pub submodule: bool,
    /// The file the module resolved to, for a submodule lookup.
    pub package: Option<String>,
}

/// What a module batch answered: one target per lookup, the paths the component consulted, and a
/// component-wide failure reason when the call could not be made at all.
#[derive(Debug, Clone, Default)]
pub struct ModuleReply {
    /// One target per lookup, in order; `None` is a miss.
    pub targets: Vec<Option<String>>,
    /// Repository-relative paths the component consulted.
    pub reads: Vec<String>,
    /// Why the whole batch failed, when it did; the targets are then all `None`.
    pub failed: Option<String>,
}

/// How the supervisor is built.
#[derive(Clone)]
pub struct SupervisorOptions {
    /// The repository root the batch paths are relative to.
    pub root: PathBuf,
    /// The supervisor-wide limits; a per-component entry overrides one or more.
    pub limits: Limits,
    /// Per-component overrides, keyed by component id.
    pub components: AHashMap<String, ComponentLimits>,
    /// The session configuration replayed after every spawn (`Configure`); `None` sends none.
    pub configure: Option<Configure>,
    /// Host variables passed through to a child on top of alef's allowlist.
    pub env_passthrough: Vec<String>,
    /// Whether a missing component may be installed when a scan needs it.
    pub install: InstallPolicy,
    /// The repository's indexed Python sources, sent to a module component once per session so it
    /// can answer module lookups without the core shipping its corpus on every call.
    pub module_index: Arc<Vec<String>>,
}

impl std::fmt::Debug for SupervisorOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SupervisorOptions")
            .field("root", &self.root)
            .field("limits", &self.limits)
            .field("components", &self.components.keys().collect::<Vec<_>>())
            .field(
                "configure",
                &self.configure.as_ref().map(|configure| configure.config_id),
            )
            .field("env_passthrough", &self.env_passthrough)
            .field("install", &self.install)
            .field("module_index", &self.module_index.len())
            .finish()
    }
}

impl SupervisorOptions {
    /// Options for `root` with the defaults and no overrides.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: Limits::default(),
            components: AHashMap::new(),
            configure: None,
            env_passthrough: Vec::new(),
            install: InstallPolicy::Never,
            module_index: Arc::new(Vec::new()),
        }
    }

    /// The limits one component runs under.
    fn limits_for(&self, component: &str) -> Limits {
        self.components
            .get(component)
            .map_or_else(|| self.limits.clone(), |overrides| overrides.resolve(&self.limits))
    }
}

/// One file of a batch.
pub struct BatchInput<'a> {
    /// Repository-relative path with forward slashes.
    pub path: String,
    /// The language id the index recorded.
    pub language: &'a str,
    /// The file's bytes.
    pub source: &'a [u8],
}

/// One component's answer to a resolve pass's files, in request order, plus the paths it read
/// outside the batch. A component-wide failure is a `Failed` item per file, never a lost run.
#[derive(Debug, Clone, Default)]
pub struct BatchReply {
    /// One outcome per input file, in request order.
    pub items: Vec<FileOutcome>,
    /// Paths the component read outside the batch.
    pub reads: Vec<ProbeRecord>,
}

/// The component host: sessions, their batches, and their lifetime.
pub struct Supervisor {
    opener: Arc<dyn HelperOpener>,
    installer: Installer,
    options: SupervisorOptions,
    /// The corpus a module component answers over; replaced by [`Supervisor::set_module_index`].
    module_index: RwLock<Arc<Vec<String>>>,
    sessions: Mutex<AHashMap<String, Arc<Session>>>,
    /// Components whose install failed, with the reason: the supervisor lives one scan, so a
    /// download that failed is not attempted again on every call.
    failed_installs: Mutex<AHashMap<String, String>>,
    monitor: AtomicBool,
}

/// How a component name becomes a verified install: the registry's `ensure`, or a test's map.
type Installer = Arc<dyn Fn(&str) -> Result<Installed, crate::components::RegistryError> + Send + Sync>;

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Supervisor")
            .field("options", &self.options)
            .field("live", &self.sessions.lock().map_or(0, |sessions| sessions.len()))
            .finish_non_exhaustive()
    }
}

impl Supervisor {
    /// A supervisor that spawns through alef's registry.
    #[must_use]
    pub fn new(registry: Arc<Registry>, options: SupervisorOptions) -> Arc<Self> {
        let opener = Arc::new(AlefOpener::new(Arc::clone(&registry)));
        Self::with_opener(registry, options, opener)
    }

    /// A supervisor over `opener`; the test seam, and what a host uses when it owns spawning.
    #[must_use]
    pub fn with_opener(
        registry: Arc<Registry>,
        options: SupervisorOptions,
        opener: Arc<dyn HelperOpener>,
    ) -> Arc<Self> {
        let policy = options.install;
        let installer: Installer = Arc::new(move |component: &str| registry.ensure(component, policy));
        Self::build(options, opener, installer)
    }

    fn build(options: SupervisorOptions, opener: Arc<dyn HelperOpener>, installer: Installer) -> Arc<Self> {
        let module_index = RwLock::new(Arc::clone(&options.module_index));
        Arc::new(Self {
            opener,
            installer,
            options,
            module_index,
            sessions: Mutex::new(AHashMap::new()),
            failed_installs: Mutex::new(AHashMap::new()),
            monitor: AtomicBool::new(false),
        })
    }

    /// Bring `component`'s child up and complete the handshake and identity check, sending no
    /// request. `doctor` uses it: a component that spawns, describes itself as its verified
    /// manifest says and speaks the protocol is healthy.
    ///
    /// # Errors
    ///
    /// The same failures a real call would report: no verified install, a child that will not
    /// start, a refused describe, or an identity that does not match the manifest.
    pub fn probe(self: &Arc<Self>, component: &str) -> Result<(), HostError> {
        let session = self.session(component)?;
        let mut state = session.state.lock().unwrap_or_else(PoisonError::into_inner);
        session.ensure_sidecar(&mut state)
    }

    /// The options this supervisor was built with.
    #[must_use]
    pub fn options(&self) -> &SupervisorOptions {
        &self.options
    }

    /// Start a new pass over this supervisor: forget the install failures recorded so far, so a
    /// store the watcher or the daemon reuses verifies the component again instead of reporting the
    /// miss for the rest of the process's life.
    ///
    /// Under [`InstallPolicy::Auto`] the record is kept: this scan already paid for a network
    /// attempt, and the passes of one store must not each repeat it. Under `Never` and `Background`
    /// the attempt was a local verify, so asking again per pass costs a stat and catches a component
    /// installed while the store stayed open.
    pub fn begin_pass(&self) {
        if self.options.install == InstallPolicy::Auto {
            return;
        }
        self.failed_installs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Whether a failed install of `component` is still remembered; the test seam for
    /// [`Supervisor::begin_pass`].
    #[cfg(test)]
    pub(super) fn remembers_failure(&self, component: &str) -> bool {
        self.failed_installs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(component)
    }

    /// A [`FileResolver`](basemind_engine::intel::file_resolver::FileResolver) over `component`'s
    /// helper, for a scan that holds one.
    #[must_use]
    pub fn proxy(self: &Arc<Self>, component: impl Into<String>, engine: impl Into<String>) -> super::HelperProxy {
        super::HelperProxy::new(Arc::clone(self), component, engine)
    }

    /// The session for `component`, spawning its child the first time it is needed.
    fn session(self: &Arc<Self>, component: &str) -> Result<Arc<Session>, HostError> {
        if let Some(session) = self.sessions().get(component).cloned() {
            return Ok(session);
        }
        // A failed install is remembered for this supervisor's life: the supervisor is built per
        // scan, so retrying a download on every call would only repeat the failure.
        if let Some(reason) = self
            .failed_installs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(component)
            .cloned()
        {
            return Err(HostError::Unavailable {
                component: component.to_owned(),
                detail: format!("could not be installed for this scan: {reason}"),
            });
        }
        // Verify before the session exists so a missing component never leaves an empty entry.
        let installed = match (self.installer)(component) {
            Ok(installed) => installed,
            Err(error) => {
                self.failed_installs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(component.to_owned(), error.to_string());
                return Err(error.into());
            }
        };
        let session = Arc::new(Session {
            component: component.to_owned(),
            installed,
            limits: self.options.limits_for(component),
            configure: self.options.configure.clone(),
            env_passthrough: self.options.env_passthrough.clone(),
            opener: Arc::clone(&self.opener),
            state: Mutex::new(State::default()),
            module_index: Mutex::new(Arc::clone(
                &self.module_index.read().unwrap_or_else(PoisonError::into_inner),
            )),
            indexed: AtomicBool::new(false),
        });
        let mut sessions = self.sessions();
        let session = Arc::clone(sessions.entry(component.to_owned()).or_insert(session));
        drop(sessions);
        self.ensure_monitor();
        Ok(session)
    }

    /// Resolve `inputs` through `component`'s helper for `engine`.
    ///
    /// Never fails: a component-wide failure (budget spent, identity refused, transport gone) is a
    /// `Failed` outcome for every file, so a caller can keep the built-in engine's facts for those
    /// files and record the reason.
    pub fn resolve(self: &Arc<Self>, component: &str, engine: &str, inputs: &[BatchInput<'_>]) -> BatchReply {
        let session = match self.session(component) {
            Ok(session) => session,
            Err(error) => return failed_reply(inputs.len(), &error),
        };
        let (chunks, oversized) = plan(inputs, &session.limits);
        let mut reply = BatchReply::default();
        let mut slots: Vec<Option<FileOutcome>> = vec![None; inputs.len()];
        for index in oversized {
            slots[index] = Some(FileOutcome::Failed(format!(
                "{} exceeds the {} byte batch budget",
                inputs[index].path, session.limits.max_batch_bytes
            )));
        }
        for chunk in self.resolve_chunks(&session, engine, inputs, &chunks) {
            for (index, item) in chunk.items {
                slots[index] = Some(item);
            }
            reply.reads.extend(chunk.reads);
        }
        reply.items = slots
            .into_iter()
            .map(|item| item.unwrap_or_else(|| FileOutcome::Failed("no helper outcome for this file".to_owned())))
            .collect();
        reply
    }

    /// Replace the corpus a module component answers over. Every live child is told again on its
    /// next module call, because a new index can name files the previous one did not.
    pub fn set_module_index(&self, files: Vec<String>) {
        let files = Arc::new(files);
        *self.module_index.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&files);
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        for session in sessions {
            *session.module_index.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&files);
            session.indexed.store(false, Ordering::Relaxed);
        }
    }

    /// Answer `lookups` through `component`'s helper as module lookups.
    ///
    /// Never fails: a component-wide failure is reported once in the reply and every target is
    /// `None`, so the caller falls back to the engine compiled into the core for the whole batch.
    pub fn resolve_modules(self: &Arc<Self>, component: &str, engine: &str, lookups: &[ModuleLookup]) -> ModuleReply {
        let mut reply = ModuleReply {
            targets: vec![None; lookups.len()],
            ..ModuleReply::default()
        };
        let session = match self.session(component) {
            Ok(session) => session,
            Err(error) => {
                reply.failed = Some(error.to_string());
                return reply;
            }
        };
        for (chunk_index, chunk) in lookups.chunks(super::MAX_BATCH_FILES).enumerate() {
            match session.resolve_modules(engine, chunk) {
                Ok(result) if result.targets.len() == chunk.len() => {
                    let base = chunk_index * super::MAX_BATCH_FILES;
                    for (offset, target) in result.targets.into_iter().enumerate() {
                        reply.targets[base + offset] = target;
                    }
                    reply.reads.extend(result.reads);
                }
                Ok(result) => {
                    reply.failed = Some(format!(
                        "helper returned {} targets for {} lookups",
                        result.targets.len(),
                        chunk.len()
                    ));
                }
                Err(error) => reply.failed = Some(error.to_string()),
            }
        }
        reply
    }

    /// Run the planned chunks, at most `max_in_flight` a time.
    fn resolve_chunks(
        &self,
        session: &Arc<Session>,
        engine: &str,
        inputs: &[BatchInput<'_>],
        chunks: &[Vec<usize>],
    ) -> Vec<ChunkReply> {
        let concurrency = session.limits.max_in_flight.max(1);
        if concurrency == 1 || chunks.len() == 1 {
            return chunks
                .iter()
                .map(|chunk| session.resolve_chunk(engine, inputs, chunk))
                .collect();
        }
        let next = AtomicUsize::new(0);
        let results: Mutex<Vec<ChunkReply>> = Mutex::new(Vec::with_capacity(chunks.len()));
        std::thread::scope(|scope| {
            for _ in 0..concurrency.min(chunks.len()) {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(chunk) = chunks.get(index) else { break };
                        let result = session.resolve_chunk(engine, inputs, chunk);
                        results.lock().unwrap_or_else(PoisonError::into_inner).push(result);
                    }
                });
            }
        });
        results.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stop every helper that has sat unused for its `idle_exit`. Returns how many were stopped.
    pub fn reap_idle(&self, now: Instant) -> usize {
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        sessions.iter().filter(|session| session.reap_if_idle(now)).count()
    }

    /// Stop every helper child now. Idempotent: a stopped session respawns on its next call.
    pub fn stop_all(&self) {
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        for session in sessions {
            session.stop();
        }
    }

    /// Total resident MiB of every live helper, for the engine-neutral admission budget (#797
    /// rule 4). `None` when no reading is available.
    #[must_use]
    pub fn helper_mb(&self) -> Option<u64> {
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        let readings: Vec<u64> = sessions.iter().filter_map(|session| session.rss_mb()).collect();
        (!readings.is_empty()).then(|| readings.iter().sum())
    }

    /// Start the idle reaper once. It holds the supervisor weakly, so it exits after the drop.
    fn ensure_monitor(self: &Arc<Self>) {
        if self.monitor.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let tick = (self.options.limits.idle_exit / 4).clamp(Duration::from_millis(25), Duration::from_secs(1));
        let spawned = std::thread::Builder::new()
            .name("basemind-helper-monitor".to_owned())
            .spawn(move || {
                loop {
                    std::thread::sleep(tick);
                    let Some(supervisor) = weak.upgrade() else { return };
                    supervisor.reap_idle(Instant::now());
                    drop(supervisor);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "component helper monitor did not start; helpers are reaped at drop");
        }
    }

    fn sessions(&self) -> MutexGuard<'_, AHashMap<String, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// The live half of one component session.
#[derive(Default)]
struct State {
    sidecar: Option<Arc<dyn Sidecar>>,
    last_active: Option<Instant>,
    /// Calls currently between taking the child and finishing with it; the reaper skips them.
    in_flight: usize,
    /// Crashes counted against this scan's budget.
    restarts: u32,
    /// The budget was spent; no further spawn.
    spent: bool,
}

/// One chunk's outcomes, with the paths its reply read outside the batch.
struct ChunkReply {
    items: Vec<(usize, FileOutcome)>,
    reads: Vec<ProbeRecord>,
}

/// One component's child, its limits, and its batch work.
pub(super) struct Session {
    component: String,
    installed: Installed,
    limits: Limits,
    configure: Option<Configure>,
    env_passthrough: Vec<String>,
    opener: Arc<dyn HelperOpener>,
    state: Mutex<State>,
    /// The corpus sent once per child; empty until the host provides one.
    module_index: Mutex<Arc<Vec<String>>>,
    /// Whether this child has been sent the corpus. Reset whenever a new child is installed.
    indexed: AtomicBool,
}

impl Session {
    /// Spawn, describe and validate on first need; then send the batch within its deadline.
    fn resolve_chunk(&self, engine: &str, inputs: &[BatchInput<'_>], chunk: &[usize]) -> ChunkReply {
        let result = self.invoke(engine, inputs, chunk);
        match result {
            Ok(reply) => {
                if reply.items.len() == chunk.len() {
                    return ChunkReply {
                        items: chunk.iter().copied().zip(reply.items).collect(),
                        reads: reply.reads,
                    };
                }
                let reason = format!(
                    "helper returned {} outcomes for {} files",
                    reply.items.len(),
                    chunk.len()
                );
                ChunkReply {
                    items: chunk
                        .iter()
                        .map(|index| (*index, FileOutcome::Failed(reason.clone())))
                        .collect(),
                    reads: reply.reads,
                }
            }
            Err(error) if error.is_crash() => {
                // The child died with this batch. Retry each file alone once: a singleton batch
                // either respawns the child and succeeds, or fails that one file.
                let mut items = Vec::with_capacity(chunk.len());
                for index in chunk {
                    let single = self.invoke(engine, inputs, &[*index]);
                    let item = match single {
                        Ok(reply) if reply.items.len() == 1 => reply
                            .items
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| FileOutcome::Failed("helper returned no outcome".to_owned())),
                        Ok(_) => FileOutcome::Failed("helper returned no outcome".to_owned()),
                        Err(error) => FileOutcome::Failed(error.degrade().to_owned()),
                    };
                    items.push((*index, item));
                }
                ChunkReply {
                    items,
                    reads: Vec::new(),
                }
            }
            Err(error) => ChunkReply {
                items: chunk
                    .iter()
                    .map(|index| (*index, FileOutcome::Failed(error.degrade().to_owned())))
                    .collect(),
                reads: Vec::new(),
            },
        }
    }

    /// One call for `chunk`, spawning the child if needed.
    fn invoke(
        &self,
        engine: &str,
        inputs: &[BatchInput<'_>],
        chunk: &[usize],
    ) -> Result<ResolveBatchResult, HostError> {
        let body = encode_body(inputs, chunk);
        let batch = ResolveBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            threads: self.limits.threads,
            files: batch_files(inputs, chunk),
        };
        let bytes = self.call_request(&Request::Resolve(batch), body)?;
        match decode_response(&bytes)? {
            Response::Resolved(reply) => Ok(reply),
            other => Err(HostError::Refused(format!(
                "component `{}` answered a resolve with {other:?}",
                self.component
            ))),
        }
    }

    /// One request through the child: spawn if needed, check memory, time the call and record a
    /// crash. `body` carries the request's raw file bytes, empty for a header-only request.
    fn call_request(&self, request: &Request, body: Vec<u8>) -> Result<Vec<u8>, HostError> {
        let header = encode_request(request)?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.ensure_sidecar(&mut state)?;
        self.check_memory(&mut state)?;
        let sidecar = state
            .sidecar
            .as_ref()
            .cloned()
            .ok_or_else(|| HostError::Refused("no helper child".to_owned()))?;
        state.in_flight += 1;
        state.last_active = Some(Instant::now());
        drop(state);
        let result = call_timed(
            Arc::clone(&sidecar),
            header,
            body,
            &self.component,
            self.limits.request_timeout,
        );
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_flight = state.in_flight.saturating_sub(1);
        state.last_active = Some(Instant::now());
        match result {
            Ok(bytes) => Ok(bytes),
            Err(error) => {
                self.record_crash(&mut state, &sidecar);
                Err(self.crash_error(&state, error))
            }
        }
    }

    /// Send the corpus to this child unless it already has it. Alef replays the session on a
    /// respawn, so a new child is marked unindexed when it is installed.
    fn ensure_index(&self) -> Result<(), HostError> {
        if self.indexed.load(Ordering::Relaxed) {
            return Ok(());
        }
        let files = Arc::clone(&self.module_index.lock().unwrap_or_else(PoisonError::into_inner));
        let request = Request::Index(ModuleIndex {
            files: (*files).clone(),
        });
        match decode_response(&self.call_request(&request, Vec::new())?)? {
            Response::Indexed => {
                self.indexed.store(true, Ordering::Relaxed);
                Ok(())
            }
            other => Err(HostError::Refused(format!(
                "component `{}` answered an index with {other:?}",
                self.component
            ))),
        }
    }

    /// Answer module lookups over the indexed corpus.
    fn resolve_modules(&self, engine: &str, lookups: &[ModuleLookup]) -> Result<ModuleBatchResult, HostError> {
        self.ensure_index()?;
        let batch = ModuleBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            lookups: lookups
                .iter()
                .map(|lookup| ModuleItem {
                    importer: lookup.importer.clone(),
                    specifier: lookup.specifier.clone(),
                    imported: lookup.imported.clone(),
                    submodule: lookup.submodule,
                    package: lookup.package.clone(),
                })
                .collect(),
        };
        match decode_response(&self.call_request(&Request::ResolveModule(batch), Vec::new())?)? {
            Response::Modules(result) => Ok(result),
            other => Err(HostError::Refused(format!(
                "component `{}` answered a module batch with {other:?}",
                self.component
            ))),
        }
    }

    /// Open the child when there is none, validate its identity, and keep it.
    ///
    /// A spawn, describe or identity failure spends the restart budget like a crash in flight:
    /// otherwise a component that can never start would fork once per file resolved, and one whose
    /// install fails would retry the download on every call.
    fn ensure_sidecar(&self, state: &mut State) -> Result<(), HostError> {
        if state.spent {
            return Err(HostError::RestartBudget {
                component: self.component.clone(),
                restarts: state.restarts,
            });
        }
        if state.sidecar.is_some() {
            return Ok(());
        }
        let request = OpenRequest {
            component: &self.component,
            installed: &self.installed,
            timeout: self.limits.request_timeout,
            restart_budget: self.limits.restart_budget,
            configure: self.configure.as_ref(),
            env_passthrough: &self.env_passthrough,
            on_restart: None,
        };
        let sidecar = match self.opener.open(&request) {
            Ok(sidecar) => sidecar,
            Err(error) => return Err(self.record_start_failure(state, error)),
        };
        let describe = match sidecar.describe() {
            Ok(describe) => describe,
            Err(error) => {
                sidecar.stop();
                return Err(self.record_start_failure(state, error));
            }
        };
        if let Err(error) = validate_identity(&self.component, &self.installed, &describe) {
            sidecar.stop();
            return Err(self.record_start_failure(state, error));
        }
        state.sidecar = Some(Arc::from(sidecar));
        state.last_active = Some(Instant::now());
        // A fresh child has no corpus: the next module call sends it.
        self.indexed.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Spend one restart on a child that could not be brought up, and refuse once the budget is.
    fn record_start_failure(&self, state: &mut State, error: HostError) -> HostError {
        // The caller sees `RestartBudget` once this latches, so the cause has to reach the log.
        tracing::warn!(
            component = %self.component,
            error = %error,
            "the helper could not be started; spending a restart"
        );
        state.restarts = state.restarts.saturating_add(1);
        state.spent = state.restarts > self.limits.restart_budget;
        state.last_active = Some(Instant::now());
        if state.spent {
            return HostError::RestartBudget {
                component: self.component.clone(),
                restarts: state.restarts,
            };
        }
        error
    }

    /// Kill a helper past its resident-set ceiling and spend one restart on it.
    fn check_memory(&self, state: &mut State) -> Result<(), HostError> {
        let Some(limit_mb) = self.limits.memory_mb else {
            return Ok(());
        };
        let Some(used_mb) = state.sidecar.as_ref().and_then(|sidecar| sidecar.rss_mb()) else {
            return Ok(());
        };
        if used_mb <= limit_mb {
            return Ok(());
        }
        if let Some(sidecar) = state.sidecar.take() {
            sidecar.stop();
        }
        state.restarts = state.restarts.saturating_add(1);
        state.spent = state.restarts > self.limits.restart_budget;
        Err(HostError::MemoryCeiling {
            component: self.component.clone(),
            used_mb,
            limit_mb,
        })
    }

    /// Count one crash against the child the failed call used, and drop it.
    ///
    /// A concurrent call can fail on a child another thread has already retired; that generation
    /// was counted once, so a second failure of the same child must not spend the budget again.
    fn record_crash(&self, state: &mut State, used: &Arc<dyn Sidecar>) {
        if !state.sidecar.as_ref().is_some_and(|current| Arc::ptr_eq(current, used)) {
            return;
        }
        if let Some(sidecar) = state.sidecar.take() {
            sidecar.stop();
        }
        state.restarts = state.restarts.saturating_add(1);
        state.spent = state.restarts > self.limits.restart_budget;
    }

    /// A spent budget replaces the failure with its own refusal; otherwise the failure stands.
    fn crash_error(&self, state: &State, error: HostError) -> HostError {
        if state.spent {
            return HostError::RestartBudget {
                component: self.component.clone(),
                restarts: state.restarts,
            };
        }
        error
    }

    /// Stop the child when it has sat unused for `idle_exit`; a call in flight blocks it.
    fn reap_if_idle(&self, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.in_flight > 0 || state.sidecar.is_none() {
            return false;
        }
        let Some(last) = state.last_active else {
            return false;
        };
        if now.saturating_duration_since(last) < self.limits.idle_exit {
            return false;
        }
        if let Some(sidecar) = state.sidecar.take() {
            sidecar.stop();
        }
        true
    }

    /// Stop the child now, if any.
    fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sidecar) = state.sidecar.take() {
            sidecar.stop();
        }
    }

    /// The child's resident set, if it has one and the platform reads it.
    fn rss_mb(&self) -> Option<u64> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sidecar.as_ref().and_then(|sidecar| sidecar.rss_mb())
    }
}

/// Call the helper on a worker thread and give up at `timeout`, killing the child.
///
/// The kill is the protocol's cancellation: alef has no cancel frame, so a child that let a whole
/// deadline pass is killed and the next call respawns it (within the supervisor's budget).
fn call_timed(
    sidecar: Arc<dyn Sidecar>,
    header: Vec<u8>,
    body: Vec<u8>,
    component: &str,
    timeout: Duration,
) -> Result<Vec<u8>, HostError> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker = Arc::clone(&sidecar);
    // ~keep The worker is detached rather than scoped: a child that outlived `stop` would make a
    // scoped `join` block the resolve pass past its deadline, which is the opposite of what the
    // deadline is for. It ends when the transport closes (the child is killed or exits).
    thread::spawn(move || {
        let _ = sender.send(worker.invoke(&header, &body));
    });
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            sidecar.stop();
            Err(HostError::Timeout {
                component: component.to_owned(),
                timeout,
            })
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(HostError::Transport {
            component: component.to_owned(),
            detail: "the helper call ended without an answer".to_owned(),
        }),
    }
}

/// Split `inputs` into chunks of at most the file and byte caps, returning the indices of files
/// larger than the byte cap on their own (they are declined, never sent).
fn plan(inputs: &[BatchInput<'_>], limits: &Limits) -> (Vec<Vec<usize>>, Vec<usize>) {
    let sizes: Vec<usize> = inputs.iter().map(|input| input.source.len()).collect();
    plan_sizes(&sizes, limits)
}

/// [`plan`] over bare sizes, for a batch whose files are documents rather than sources.
fn plan_sizes(sizes: &[usize], limits: &Limits) -> (Vec<Vec<usize>>, Vec<usize>) {
    let mut chunks = Vec::new();
    let mut oversized = Vec::new();
    let mut current = Vec::new();
    let mut bytes = 0usize;
    let max_files = limits.max_batch_files.max(1);
    for (index, size) in sizes.iter().copied().enumerate() {
        if size > limits.max_batch_bytes {
            oversized.push(index);
            continue;
        }
        let would_exceed = current.len() >= max_files || (!current.is_empty() && bytes + size > limits.max_batch_bytes);
        if would_exceed {
            chunks.push(std::mem::take(&mut current));
            bytes = 0;
        }
        bytes += size;
        current.push(index);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    (chunks, oversized)
}

/// The `files` rows for `chunk`, in request order.
fn batch_files(inputs: &[BatchInput<'_>], chunk: &[usize]) -> Vec<basemind_component_protocol::BatchFile> {
    let mut start = 0u32;
    chunk
        .iter()
        .map(|index| {
            let input = &inputs[*index];
            let len = u32::try_from(input.source.len()).unwrap_or(u32::MAX);
            let file = basemind_component_protocol::BatchFile {
                path: input.path.clone(),
                language: input.language.to_owned(),
                digest: hex::encode(blake3::hash(input.source).as_bytes()),
                start,
                len,
            };
            start = start.saturating_add(len);
            file
        })
        .collect()
}

/// The request body: the files' bytes back to back, in `chunk` order.
fn encode_body(inputs: &[BatchInput<'_>], chunk: &[usize]) -> Vec<u8> {
    let bytes = chunk.iter().map(|index| inputs[*index].source.len()).sum();
    let mut body = Vec::with_capacity(bytes);
    for index in chunk {
        body.extend_from_slice(inputs[*index].source);
    }
    body
}

/// Every file failed with `error`'s degradation reason.
fn failed_reply(count: usize, error: &HostError) -> BatchReply {
    let reason = error.degrade().to_owned();
    BatchReply {
        items: (0..count).map(|_| FileOutcome::Failed(reason.clone())).collect(),
        reads: Vec::new(),
    }
}

#[cfg(test)]
impl Supervisor {
    /// A supervisor whose installs are supplied directly, so the fake opener needs no signed cache.
    pub(super) fn for_test(
        options: SupervisorOptions,
        opener: Arc<dyn HelperOpener>,
        installed: Vec<Installed>,
    ) -> Arc<Self> {
        let installed: AHashMap<String, Installed> = installed
            .into_iter()
            .map(|entry| (entry.component.clone(), entry))
            .collect();
        let installer: Installer = Arc::new(move |component: &str| {
            installed
                .get(component)
                .cloned()
                .ok_or_else(|| crate::components::RegistryError::Unknown {
                    name: component.to_owned(),
                    known: installed.keys().cloned().collect(),
                })
        });
        Self::build(options, opener, installer)
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    /// A child that neither answers nor honors `stop`, the case a scoped join used to hang on.
    struct Deaf;

    impl Sidecar for Deaf {
        fn describe(&self) -> Result<basemind_component_protocol::Describe, HostError> {
            Err(HostError::Refused("no description".to_owned()))
        }

        fn invoke(&self, _header: &[u8], _body: &[u8]) -> Result<Vec<u8>, HostError> {
            thread::sleep(Duration::from_secs(2));
            Ok(Vec::new())
        }

        fn restart_count(&self) -> u32 {
            0
        }

        fn rss_mb(&self) -> Option<u64> {
            None
        }

        fn stop(&self) {}
    }

    /// The deadline is the caller's, even when the kill does not land: a scoped worker join would
    /// block the resolve pass until the child gave up.
    #[test]
    fn a_deadline_is_kept_when_the_kill_does_not_reach_the_child() {
        let started = Instant::now();
        let result = call_timed(
            Arc::new(Deaf),
            Vec::new(),
            Vec::new(),
            "slow",
            Duration::from_millis(50),
        );
        assert!(matches!(result, Err(HostError::Timeout { .. })), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(1), "returned at the deadline");
    }
}
