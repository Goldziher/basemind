//! How a scan's store gets the module resolver an installed component backs (ADR-0063).
//!
//! The engine reads the resolver from a process-global host factory at store open, so every writer
//! open (a CLI scan, a rescan, the daemon's workspace, the watcher) uses the component the
//! repository's `[components]` allows without threading a supervisor through each caller. A miss
//! falls through to the engine compiled into the core; with `on_missing = "fail"` the scan reports
//! the failure instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use ahash::AHashMap;

use basemind_component_protocol::Configure;
use basemind_engine::config::{ComponentInstall, ComponentOnMissing, ConfigV1, RustResolver};
use basemind_engine::embed_seam::{Embedder, install_host as install_embed_host};
#[cfg(feature = "intelligence")]
use basemind_engine::embeddings::{Reranker, install_host as install_rerank_host};
use basemind_engine::extract::doc_seam::{DocumentExtractor, install_host as install_document_host};
use basemind_engine::intel::module_seam::{ModuleAnswer, ModuleResolver, install_host as install_module_host};
use basemind_engine::ner_seam::{NerExtractor, install_host as install_ner_host};
use basemind_engine::token_seam::{Tokenizer, install_host as install_tokenizer_host};
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
use basemind_engine::vector_backend::{ModelId, VectorBackend, VectorNamespace};
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
use basemind_engine::vector_seam::{VectorHostRequest, install_host as install_vector_host};
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
use basemind_engine::workspace_id::GroupId;

#[cfg(feature = "intelligence")]
use super::host::RerankHelperProxy;
use super::host::{DocumentHelperProxy, SemanticHelperProxy};
use super::host::{Limits, ModuleHelperProxy, Supervisor, SupervisorOptions};
use super::routed::RoutedResolver;
use super::{InstallPolicy, Registry, RegistryOptions};

/// The module component this build knows how to run.
pub const MODULE_COMPONENT: &str = "resolver-python";

/// The engine id the component answers targets for.
pub const MODULE_ENGINE: &str = "ty";

/// The Rust module component this build knows how to run (`[code_intel] rust_resolver =
/// "rust-analyzer"`).
pub const RUST_COMPONENT: &str = "resolver-rust";

/// The engine id the Rust module component answers targets for.
pub const RUST_ENGINE: &str = "rust-analyzer";

/// The documents component this build knows how to run.
pub const DOCUMENTS_COMPONENT: &str = "documents";

/// The engine id the documents component extracts with.
pub const DOCUMENTS_ENGINE: &str = "xberg";

/// The semantic component this build knows how to run.
pub const SEMANTIC_COMPONENT: &str = "semantic";

/// The engine id the semantic component embeds with.
pub const SEMANTIC_ENGINE: &str = "xberg";

/// Whether a scan's component miss is repaired in the background instead of inline, process-wide.
/// Off by default, so a CLI scan installs under `auto` as it always did; the daemon turns it on.
static BACKGROUND_INSTALLS: AtomicBool = AtomicBool::new(false);

/// Turn background component installs on (or off) for this process. The daemon sets it before it
/// opens any workspace, so no scan it serves waits on a download: the scan records the fallback and
/// the daemon installs the component and re-resolves the affected languages afterwards.
pub fn set_background_installs(enabled: bool) {
    BACKGROUND_INSTALLS.store(enabled, Ordering::Relaxed);
}

/// Whether this process's scans leave a needed component for the background.
#[must_use]
pub fn background_installs() -> bool {
    BACKGROUND_INSTALLS.load(Ordering::Relaxed)
}

/// The languages a component's engine resolves, as the scanner's language ids. Empty for a
/// component this build has no language scope for: a re-resolve cannot be targeted at it, so an
/// install of one leaves the workspace to the next full scan.
#[must_use]
pub fn component_languages(component: &str) -> &'static [&'static str] {
    match component {
        MODULE_COMPONENT => &["python"],
        RUST_COMPONENT => &["rust"],
        _ => &[],
    }
}

/// Install the host factory once per process. Called by the binary's engine setup, before any
/// store opens; embedders that install none keep the engines compiled into the core.
pub fn install() {
    install_module_host(Arc::new(resolver_for));
    // A `slim` core has no document tier, and the ungated lane is the pass that consults the helper
    // (ADR-0064, #855): the seam is installed in every build that can run a component.
    install_document_host(Arc::new(documents_for));
    // The embedding seam is carried by every build (ADR-0064 slice 3): a build without the
    // in-core embedding stack still vectorises text through the helper when one is installed.
    install_embed_host(Arc::new(semantic_for));
    // Named-entity recognition and token counting ride the same semantic helper (#854): a build
    // without the in-core `documents-ner` or `tokenizer` tier asks the helper when one is installed.
    install_ner_host(Arc::new(ner_for));
    install_tokenizer_host(Arc::new(tokenizer_for));
    // The reranker a `semantic` helper answers for, when the search's configuration enables the
    // stage: a miss keeps xberg's cross-encoder in process (#854).
    #[cfg(feature = "intelligence")]
    install_rerank_host(Arc::new(rerank_for));
    // The vector store a `semantic` helper owns (ADR-0065): a workspace whose `[components]` names
    // the helper writes and ranks through it instead of this build's LanceDB store.
    #[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
    install_vector_host(Arc::new(vector_for));
}

/// The supervisor for `root`, one per root and process: every component a workspace uses shares
/// one child per component (ADR-0065 rule 1: one helper per daemon, not one per seam).
///
/// The embedding seam asks it in every build, and the vector store seam where that tier is
/// compiled. The resolver and document seams still build their own supervisor.
fn supervisor_for(root: &Path, config: &ConfigV1) -> Option<Arc<Supervisor>> {
    let mut cache = supervisors();
    if let Some(supervisor) = cache.get(root) {
        return Some(Arc::clone(supervisor));
    }
    // A worktree that was removed since can never ask again; its supervisor would otherwise keep its
    // monitor thread, and a helper child between calls, for the life of the process.
    forget_vanished(&mut cache, |supervisor| supervisor.stop_all());
    let registry = match Registry::embedded(&RegistryOptions::from_config()) {
        Ok(Some(registry)) => registry,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "the component lock could not be read; the built-in engines answer");
            return None;
        }
    };
    let supervisor = Supervisor::new(Arc::new(registry), supervisor_options(root, config));
    cache.insert(root.to_path_buf(), Arc::clone(&supervisor));
    Some(supervisor)
}

/// The per-root supervisors of this process. A static is never dropped, so the supervisors in it
/// are stopped by [`stop_helpers`] or [`forget_vanished`], never by `Drop`.
fn supervisors() -> std::sync::MutexGuard<'static, AHashMap<PathBuf, Arc<Supervisor>>> {
    static SUPERVISORS: OnceLock<Mutex<AHashMap<PathBuf, Arc<Supervisor>>>> = OnceLock::new();
    SUPERVISORS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Stop every helper child this process supervises and forget the supervisors. The daemon calls it
/// as it exits: the supervisors live in a static, which Rust never drops, so without this a helper
/// outlives the daemon until it notices its closed pipe. A later call spawns its helper again.
pub fn stop_helpers() {
    let drained: Vec<Arc<Supervisor>> = supervisors().drain().map(|(_, supervisor)| supervisor).collect();
    for supervisor in drained {
        supervisor.stop_all();
    }
}

/// Remove the entries of `cache` whose root no longer exists on disk, handing each to `retire`.
/// Returns how many were removed.
fn forget_vanished<V>(cache: &mut AHashMap<PathBuf, V>, mut retire: impl FnMut(V)) -> usize {
    let vanished: Vec<PathBuf> = cache
        .keys()
        .filter(|root| !matches!(root.try_exists(), Ok(true)))
        .cloned()
        .collect();
    let removed = vanished.len();
    for root in vanished {
        if let Some(value) = cache.remove(&root) {
            retire(value);
        }
    }
    removed
}

/// Whether this process routes a workspace's searches and scan writes through the `semantic`
/// helper's store (ADR-0065). Off by default: a workspace keeps this build's own store unless the
/// deployment opts in. The #854 acceptance run and the retrieval benchmark turn it on.
pub const VECTOR_STORE_ENV: &str = "BASEMIND_COMPONENT_VECTOR_STORE";

/// Whether [`VECTOR_STORE_ENV`] asks for the helper's store.
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
fn vector_store_enabled() -> bool {
    std::env::var_os(VECTOR_STORE_ENV).is_some_and(|value| value != "0")
}

/// The configuration a helper store serves `root` under, when [`VECTOR_STORE_ENV`] asks for one and
/// the repository's `[components]` allows the `semantic` helper. `None` keeps this build's store.
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
fn vector_store_config(root: &Path) -> Option<ConfigV1> {
    vector_store_config_with(root, vector_store_enabled())
}

/// [`vector_store_config`] under a given environment switch, so the gate can be tested without
/// mutating the process environment (which races every parallel test).
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
fn vector_store_config_with(root: &Path, enabled: bool) -> Option<ConfigV1> {
    if !enabled {
        return None;
    }
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    config.components.allows(SEMANTIC_COMPONENT).then_some(config)
}

/// The namespace the workspace's vectors live in: its repository group, and the model and dimension
/// its `[documents] embedding_preset` names (ADR-0065).
///
/// The host computes it without loading a model: the preset table carries the model key and the
/// dimension, which is what the engine stamps rows with in every build (ADR-0064).
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
fn namespace_of(config: &ConfigV1, group: &GroupId) -> Option<VectorNamespace> {
    let preset = config.documents.embedding_preset.as_str();
    Some(VectorNamespace {
        partition: group.as_str().to_string(),
        model: ModelId(basemind_engine::embed_presets::model_key(preset).into_owned()),
        dim: basemind_engine::embed_presets::known_preset_dimension(preset).ok()?,
    })
}

/// The reranker a `semantic` helper backs for `root` at `preset`, when the repository's
/// `[components]` allows it. `None` keeps xberg's cross-encoder in process.
#[cfg(feature = "intelligence")]
fn rerank_for(root: &Path, preset: &str) -> Option<Arc<dyn Reranker>> {
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    if !config.components.allows(SEMANTIC_COMPONENT) {
        return None;
    }
    let supervisor = supervisor_for(root, &config)?;
    Some(Arc::new(RerankHelperProxy::new(
        supervisor,
        SEMANTIC_COMPONENT,
        SEMANTIC_ENGINE,
        preset,
    )))
}

/// The vector backend a `semantic` helper backs for `request`'s workspace, when `[components]`
/// allows it and [`VECTOR_STORE_ENV`] asks for it.
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
fn vector_for(request: &VectorHostRequest<'_>) -> Option<Arc<dyn VectorBackend>> {
    let config = vector_store_config(request.root)?;
    let supervisor = supervisor_for(request.root, &config)?;
    let namespace = namespace_of(&config, request.group)?;
    let backend =
        super::vector::ComponentVectorBackend::new(supervisor, SEMANTIC_COMPONENT, request.group, &namespace).ok()?;
    Some(Arc::new(backend))
}

/// The module resolver `root`'s installed components back, when they may run for that repository:
/// the Python helper, and the Rust one when `[code_intel] rust_resolver = "rust-analyzer"`.
fn resolver_for(root: &Path) -> Option<Arc<dyn ModuleResolver>> {
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    let python = python_resolver_for(root, &config);
    match rust_resolver_for(root, &config) {
        Some(rust) => Some(Arc::new(RoutedResolver::new(python, rust))),
        None => python,
    }
}

/// The Python module resolver the `resolver-python` component backs.
fn python_resolver_for(root: &Path, config: &ConfigV1) -> Option<Arc<dyn ModuleResolver>> {
    if !config.components.allows(MODULE_COMPONENT) {
        return None;
    }
    let Some(registry) = embedded_registry(MODULE_COMPONENT) else {
        return unavailable(config, MODULE_COMPONENT);
    };
    let supervisor = Supervisor::new(registry, supervisor_options(root, config));
    let proxy = ModuleHelperProxy::new(supervisor, MODULE_COMPONENT, MODULE_ENGINE)
        .required(config.components.on_missing == ComponentOnMissing::Fail);
    Some(Arc::new(proxy))
}

/// The Rust module resolver the `resolver-rust` component backs, only when the repository asked for
/// it. The helper is configured with the repository root, the deep mode's budgets and the memory
/// ceiling it holds itself to.
fn rust_resolver_for(root: &Path, config: &ConfigV1) -> Option<Arc<dyn ModuleResolver>> {
    if config.code_intel.rust_resolver != RustResolver::RustAnalyzer || !config.components.allows(RUST_COMPONENT) {
        return None;
    }
    let Some(registry) = embedded_registry(RUST_COMPONENT) else {
        return unavailable(config, RUST_COMPONENT);
    };
    let mut options = supervisor_options(root, config);
    options.configure = Some(rust_configure(root, config));
    let supervisor = Supervisor::new(registry, options);
    let proxy = ModuleHelperProxy::new(supervisor, RUST_COMPONENT, RUST_ENGINE)
        .required(config.components.on_missing == ComponentOnMissing::Fail);
    Some(Arc::new(proxy))
}

/// The embedded component registry, or `None` (with the reason logged) when this build has no
/// usable lock for `component`.
fn embedded_registry(component: &str) -> Option<Arc<Registry>> {
    match Registry::embedded(&RegistryOptions::from_config()) {
        Ok(Some(registry)) => Some(Arc::new(registry)),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, component, "the component lock could not be read; the built-in engines answer");
            None
        }
    }
}

/// The resolver a `fail` policy needs when no usable lock exists: every lookup misses, and the first
/// one makes the scan report the missing component. `fallback` answers `None`.
fn unavailable(config: &ConfigV1, component: &str) -> Option<Arc<dyn ModuleResolver>> {
    match config.components.on_missing {
        ComponentOnMissing::Fail => Some(Arc::new(UnavailableResolver {
            component: component.to_owned(),
            called: std::sync::atomic::AtomicBool::new(false),
        })),
        ComponentOnMissing::Fallback => None,
    }
}

/// The session configuration a `resolver-rust` helper runs under: the repository root, the deep
/// mode's budgets with the mode switched on, and the memory ceiling, as `basemind.toml` syntax, with
/// a generation derived from them so a changed setting is a new session.
fn rust_configure(root: &Path, config: &ConfigV1) -> Configure {
    use std::hash::{Hash, Hasher};

    let analyzer = &config.code_intel.rust_analyzer;
    let root = toml::Value::String(root.to_string_lossy().into_owned());
    let mut toml = format!(
        "root = {root}\n\n[code_intel.rust_analyzer]\nenabled = true\nmax_files = {}\nload_timeout_secs = {}\n\
         batch_timeout_secs = {}\nbuild_scripts = {}\nproc_macros = {}\n",
        analyzer.max_files,
        analyzer.load_timeout_secs,
        analyzer.batch_timeout_secs,
        analyzer.build_scripts,
        analyzer.proc_macros,
    );
    if let Some(memory_mb) = config.components.limits.memory_mb {
        toml.push_str(&format!("\n[components.limits]\nmemory_mb = {memory_mb}\n"));
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    toml.hash(&mut hasher);
    let generation = hasher.finish();
    Configure {
        config_id: generation,
        fingerprint: format!("resolver-rust:{generation}"),
        toml,
    }
}

/// The documents extractor `root`'s installed component backs, when it may run for that repository.
///
/// No `UnavailableResolver` counterpart: a missing documents component is never a scan failure. The
/// built-in extractor answers, and a helper that fails on one document degrades that document
/// (`docs_degraded`) rather than stopping the pass, so a `fail` policy has nothing to fail here.
fn documents_for(root: &Path) -> Option<Arc<dyn DocumentExtractor>> {
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    if !config.components.allows(DOCUMENTS_COMPONENT) {
        return None;
    }
    let options = RegistryOptions::from_config();
    let registry = match Registry::embedded(&options) {
        Ok(Some(registry)) => registry,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "the component lock could not be read; the built-in extractors answer");
            return None;
        }
    };
    let version = registry
        .entries()
        .into_iter()
        .find(|entry| entry.name == DOCUMENTS_COMPONENT)
        .map(|entry| entry.version);
    let mut options = supervisor_options(root, &config);
    // ~keep The helper computes the chunks and the enrichment, so the effective document settings
    // ~keep travel with the session: an unconfigured helper would enrich what the repository turned
    // ~keep off and cut with defaults the repository changed.
    options.configure = Some(document_configure(&config));
    let supervisor = Supervisor::new(Arc::new(registry), options);
    let proxy = DocumentHelperProxy::new(supervisor, DOCUMENTS_COMPONENT, DOCUMENTS_ENGINE);
    Some(Arc::new(match version {
        Some(version) => proxy.with_version(version),
        None => proxy,
    }))
}

/// The session configuration a documents helper runs under: the `[documents]` settings it honours,
/// as `basemind.toml` syntax, with a generation derived from those settings.
fn document_configure(config: &ConfigV1) -> Configure {
    use std::hash::{Hash, Hasher};

    let documents = &config.documents;
    let toml = format!(
        "[documents]\nmax_chunks_per_document = {}\n\n[documents.keywords]\nenabled = {}\nmax_keywords = {}\n\n\
         [documents.summarization]\nenabled = {}\n",
        documents.max_chunks_per_document,
        documents.keywords.enabled,
        documents.keywords.max_keywords,
        documents.summarization.enabled,
    );
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    toml.hash(&mut hasher);
    let generation = hasher.finish();
    Configure {
        config_id: generation,
        fingerprint: format!("documents:{generation}"),
        toml,
    }
}

/// The embedder `root`'s installed component backs, when it may run for that repository.
///
/// No `UnavailableResolver` counterpart: a missing semantic component is never a scan failure. The
/// built-in embedder answers, and a helper that fails on a batch is logged and embedded in process
/// rather than stopping the scan, so a `fail` policy has nothing to fail here.
fn semantic_for(root: &Path) -> Option<Arc<dyn Embedder>> {
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    if !config.components.allows(SEMANTIC_COMPONENT) {
        return None;
    }
    // The same supervisor the vector store uses, so a workspace runs one `semantic` child
    // whichever seam asks first (ADR-0065 rule 1).
    let supervisor = supervisor_for(root, &config)?;
    Some(Arc::new(SemanticHelperProxy::new(
        supervisor,
        SEMANTIC_COMPONENT,
        SEMANTIC_ENGINE,
    )))
}

/// The named-entity extractor `root`'s installed component backs, when it may run for that
/// repository (#854). `None` keeps the `documents-ner` tier compiled into the core (or none).
fn ner_for(root: &Path) -> Option<Arc<dyn NerExtractor>> {
    let config = crate::config::load(root).unwrap_or_else(|_| ConfigV1::with_defaults());
    if !config.components.allows(SEMANTIC_COMPONENT) {
        return None;
    }
    let supervisor = supervisor_for(root, &config)?;
    Some(Arc::new(SemanticHelperProxy::new(
        supervisor,
        SEMANTIC_COMPONENT,
        SEMANTIC_ENGINE,
    )))
}

/// The tokenizer an installed `semantic` component backs for `root`, when it may run for that
/// repository (or for the current directory when a process-wide caller names no root) (#854).
fn tokenizer_for(root: Option<&Path>) -> Option<Arc<dyn Tokenizer>> {
    let base = root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let config = crate::config::load(&base).unwrap_or_else(|_| ConfigV1::with_defaults());
    if !config.components.allows(SEMANTIC_COMPONENT) {
        return None;
    }
    let supervisor = supervisor_for(&base, &config)?;
    Some(Arc::new(SemanticHelperProxy::new(
        supervisor,
        SEMANTIC_COMPONENT,
        SEMANTIC_ENGINE,
    )))
}

/// The supervisor limits `[components]` asks for.
fn supervisor_options(root: &Path, config: &ConfigV1) -> SupervisorOptions {
    let mut options = SupervisorOptions::new(root);
    options.limits = limits(config);
    options.install = match config.components.install {
        // The daemon's scans hand the download to the pool and record the fallback instead, so no
        // request waits on it.
        ComponentInstall::Auto
            if background_installs() && config.components.on_missing == ComponentOnMissing::Fallback =>
        {
            InstallPolicy::Background
        }
        // A `fail` workspace is never downgraded to the background: the daemon's forwarded rescan
        // drops the component failure from its answer (`pool.rescan_as` returns stats), so a pass
        // that fell back would report `Rescanned` where this config requires a nonzero failure. It
        // keeps `Auto`, installs inline and fails naming the component, as a CLI scan does.
        ComponentInstall::Auto => InstallPolicy::Auto,
        ComponentInstall::Never => InstallPolicy::Never,
    };
    options
}

fn limits(config: &ConfigV1) -> Limits {
    let mut limits = Limits::default();
    limits.idle_exit = Duration::from_secs(config.components.idle_exit_secs);
    limits.memory_mb = config.components.limits.memory_mb;
    if let Some(secs) = config.components.limits.deadline_secs {
        limits.request_timeout = Duration::from_secs(secs);
    }
    limits
}

/// The resolver used when a component is required but this build has no install for it: every
/// lookup misses and, once one asks, the scan fails naming the component.
struct UnavailableResolver {
    component: String,
    called: std::sync::atomic::AtomicBool,
}

impl UnavailableResolver {
    fn note(&self) -> ModuleAnswer {
        self.called.store(true, std::sync::atomic::Ordering::Relaxed);
        ModuleAnswer::none()
    }
}

impl ModuleResolver for UnavailableResolver {
    fn resolve(&self, _importer: &str, _import: &basemind_engine::intel::model::ImportEdge) -> ModuleAnswer {
        self.note()
    }

    fn resolve_submodule(
        &self,
        _importer: &str,
        _package: Option<&basemind_engine::path::RelPath>,
        _import: &basemind_engine::intel::model::ImportEdge,
    ) -> ModuleAnswer {
        self.note()
    }

    fn begin_pass(&self) {
        self.called.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    fn required(&self) -> bool {
        true
    }

    fn failure(&self) -> Option<String> {
        self.called.load(std::sync::atomic::Ordering::Relaxed).then(|| {
            format!(
                "component `{}` is not installed for this build; run `basemind component install {}`",
                self.component, self.component
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::*;
    use basemind_engine::intel::model::ImportEdge;

    /// Serialises the tests that read or write the process-global background switch, so one test's
    /// setting is never the other's.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        let guard = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        set_background_installs(false);
        guard
    }

    fn import() -> ImportEdge {
        ImportEdge {
            local: "mod".to_owned(),
            specifier: "pkg.mod".to_owned(),
            imported: None,
            is_type: false,
            local_start: 0,
            module_only: false,
        }
    }

    #[test]
    fn should_name_the_install_command_before_any_lookup_asked() {
        let resolver = UnavailableResolver {
            component: MODULE_COMPONENT.to_owned(),
            called: std::sync::atomic::AtomicBool::new(false),
        };
        assert!(resolver.failure().is_none());
        let answer = resolver.resolve("app.py", &import());
        assert!(answer.target.is_none());
        let failure = resolver.failure().expect("a lookup was asked and unanswered");
        assert!(failure.contains(MODULE_COMPONENT), "{failure}");
        assert!(failure.contains("basemind component install"), "{failure}");
    }

    #[test]
    fn should_take_the_idle_exit_and_limits_from_the_components_table() {
        let mut config = ConfigV1::with_defaults();
        config.components.idle_exit_secs = 60;
        config.components.limits.memory_mb = Some(2048);
        config.components.limits.deadline_secs = Some(30);
        let limits = limits(&config);
        assert_eq!(limits.idle_exit, Duration::from_secs(60));
        assert_eq!(limits.memory_mb, Some(2048));
        assert_eq!(limits.request_timeout, Duration::from_secs(30));
    }

    #[test]
    fn should_map_the_install_policy() {
        let _serial = serial();
        let mut config = ConfigV1::with_defaults();
        config.components.install = ComponentInstall::Never;
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Never
        );
        config.components.install = ComponentInstall::Auto;
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Auto
        );
    }

    #[test]
    fn should_leave_the_daemons_auto_install_to_the_background() {
        let _serial = serial();
        let mut config = ConfigV1::with_defaults();
        config.components.install = ComponentInstall::Auto;
        set_background_installs(true);
        assert!(background_installs());
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Background
        );
        // `never` is the repository's refusal, and the daemon's switch does not override it.
        config.components.install = ComponentInstall::Never;
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Never
        );
        set_background_installs(false);
        assert!(!background_installs());
        config.components.install = ComponentInstall::Auto;
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Auto
        );
    }

    #[test]
    fn should_scope_a_component_to_its_languages() {
        assert_eq!(component_languages(MODULE_COMPONENT), ["python"]);
        assert_eq!(component_languages(RUST_COMPONENT), ["rust"]);
        assert!(component_languages("documents").is_empty());
        assert!(component_languages("").is_empty());
    }

    /// The helper's store is opt-in twice over: the deployment's environment switch and the
    /// repository's `[components]`. The switch is passed in, so the test never mutates the
    /// process environment (which races every parallel test).
    #[cfg(all(
        feature = "intelligence",
        any(feature = "documents", feature = "code-search", feature = "memory")
    ))]
    #[test]
    fn should_serve_the_helpers_store_only_when_the_environment_and_the_repository_allow_it() {
        let root = tempfile::tempdir().expect("tempdir");
        // Off, whatever the repository says.
        assert!(
            vector_store_config_with(root.path(), false).is_none(),
            "off without the switch"
        );

        std::fs::write(
            root.path().join("basemind.toml"),
            "\"$schema\" = \"v1\"\n\n[components]\ndisable = [\"semantic\"]\n",
        )
        .expect("config");
        assert!(
            vector_store_config_with(root.path(), true).is_none(),
            "the repository's `[components] disable` refuses the helper"
        );

        // The same switch with a repository that does not refuse it: the gate is the
        // repository's, not a second reason to answer `None`.
        std::fs::write(root.path().join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("config");
        let config = vector_store_config_with(root.path(), true).expect("the helper's store is selected");
        assert!(config.components.allows(SEMANTIC_COMPONENT));
    }

    #[test]
    fn should_not_downgrade_a_fail_workspace_to_the_background() {
        let _serial = serial();
        let mut config = ConfigV1::with_defaults();
        config.components.install = ComponentInstall::Auto;
        config.components.on_missing = ComponentOnMissing::Fail;
        set_background_installs(true);
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Auto,
            "a `fail` workspace installs inline and fails, rather than reporting a fallback"
        );
        // The same workspace under `fallback` is the daemon's background case.
        config.components.on_missing = ComponentOnMissing::Fallback;
        assert_eq!(
            supervisor_options(Path::new("/repo"), &config).install,
            InstallPolicy::Background
        );
        set_background_installs(false);
    }

    #[test]
    fn should_forget_only_the_supervisors_whose_root_is_gone() {
        let kept = tempfile::tempdir().expect("tempdir");
        let gone = tempfile::tempdir().expect("tempdir");
        let gone_root = gone.path().to_path_buf();
        let mut cache: AHashMap<PathBuf, &str> = AHashMap::new();
        cache.insert(kept.path().to_path_buf(), "kept");
        cache.insert(gone_root.clone(), "gone");
        drop(gone);

        let mut retired = Vec::new();
        let removed = forget_vanished(&mut cache, |value| retired.push(value));

        assert_eq!(removed, 1);
        assert_eq!(retired, ["gone"], "only the vanished root's supervisor is stopped");
        assert!(cache.contains_key(kept.path()));
        assert!(!cache.contains_key(&gone_root));
    }

    fn rust_analyzer_config() -> ConfigV1 {
        let mut config = ConfigV1::with_defaults();
        config.code_intel.rust_resolver = RustResolver::RustAnalyzer;
        config
    }

    #[test]
    fn should_send_the_rust_helper_its_root_budgets_and_memory_ceiling() {
        let mut config = rust_analyzer_config();
        config.code_intel.rust_analyzer.max_files = 7;
        config.code_intel.rust_analyzer.proc_macros = true;
        config.components.limits.memory_mb = Some(1536);
        let configure = rust_configure(Path::new("/work/repo"), &config);
        let table: toml::Table = toml::from_str(&configure.toml).expect("the payload is TOML");
        assert_eq!(table["root"].as_str(), Some("/work/repo"));
        let analyzer = &table["code_intel"]["rust_analyzer"];
        assert_eq!(analyzer["enabled"].as_bool(), Some(true));
        assert_eq!(analyzer["max_files"].as_integer(), Some(7));
        assert_eq!(analyzer["proc_macros"].as_bool(), Some(true));
        assert_eq!(table["components"]["limits"]["memory_mb"].as_integer(), Some(1536));

        config.code_intel.rust_analyzer.max_files = 8;
        let changed = rust_configure(Path::new("/work/repo"), &config);
        assert_ne!(
            configure.config_id, changed.config_id,
            "a changed setting is a new session"
        );
    }

    #[test]
    fn should_leave_the_ceiling_out_of_the_payload_when_none_is_set() {
        let configure = rust_configure(Path::new("/work/repo"), &rust_analyzer_config());
        assert!(!configure.toml.contains("memory_mb"), "{}", configure.toml);
    }

    #[test]
    fn should_run_no_rust_helper_unless_the_repository_chose_rust_analyzer() {
        let root = Path::new("/work/repo");
        assert!(rust_resolver_for(root, &ConfigV1::with_defaults()).is_none());
        let mut disabled = rust_analyzer_config();
        disabled.components.disable = vec![RUST_COMPONENT.to_owned()];
        assert!(
            rust_resolver_for(root, &disabled).is_none(),
            "a disabled component never runs"
        );
    }

    #[test]
    fn should_fall_back_or_fail_for_rust_when_this_build_has_no_lock() {
        let root = Path::new("/work/repo");
        let mut config = rust_analyzer_config();
        assert!(
            rust_resolver_for(root, &config).is_none(),
            "a fallback policy answers with the built-in engine"
        );
        config.components.on_missing = ComponentOnMissing::Fail;
        let resolver = rust_resolver_for(root, &config).expect("a fail policy keeps a resolver to report with");
        assert!(resolver.required());
        resolver.resolve("lib.rs", &import());
        let failure = resolver.failure().expect("a lookup was asked and unanswered");
        assert!(failure.contains(RUST_COMPONENT), "{failure}");
    }
}
