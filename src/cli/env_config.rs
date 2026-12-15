//! The documented `BASEMIND_*` environment variables, mapped onto the engine configuration, over
//! the operator's user settings file ([`crate::config::user_settings`]).
//!
//! This is the one place the library reads them: the binary installs the result before any command
//! runs, and core, retrieval and engine code read the installed [`EngineConfig`] (ADR-0050). Each
//! variable keeps the meaning, defaults and parsing it had when the code that uses it read it
//! directly, except the booleans: every one goes through [`crate::config::engine::parse_bool`], and
//! a value that is not one of its spellings is an error.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::daemon::{AdmissionLimits, DaemonCaps};
use crate::config::engine::{DependencyHomes, DocIsolation, DocSandbox};
use crate::config::engine::{ExtraRootsGrant, bool_env};
use crate::config::root_guard::ALLOW_ANY_ROOT_ENV;
use crate::config::trust::{ALLOW_DEPENDENCY_ROOTS_ENV, ALLOW_FOLLOW_SYMLINKS_ENV};
use crate::config::user_settings::UserSettings;
use crate::daemon_lock::{MAX_LIVE_DAEMONS_ENV, max_live_daemons_from};
use crate::disk_space::{MIN_FREE_ENV, headroom_bytes};
use crate::engine::{DataRoot, Engine, EngineConfig, EngineError};
use crate::git_history::{DISCOVER_PARENTS_ENV, HISTORY_INDEX_ENV};
use crate::index::INDEX_CACHE_BYTES_ENV;
use crate::scanner_candidates::ALLOW_EXTRA_ROOTS_ENV;
use crate::scanner_filter::ALLOW_REPO_CREDENTIALS_ENV;
use crate::store_gc::{BLOB_GC_GRACE_ENV, grace_from};
use crate::store_gc_budget::{CACHE_BUDGET_ENV, cache_budget_with};
use crate::store_gc_namespaces::{PRUNE_AFTER_DAYS_ENV, prune_hold_from};
use crate::store_gc_protect::{CACHE_GRACE_ENV, cache_grace_from};
use crate::store_gc_workspace_cap::{WORKSPACE_MAX_INDEX_ENV, WORKSPACE_MAX_VECTOR_ENV, cap_bytes_from};
use crate::store_layout::DATA_HOME_ENV;

pub const PARSE_TIMEOUT_MS_ENV: &str = "BASEMIND_PARSE_TIMEOUT_MS";
pub const GRAMMAR_OFFLINE_ENV: &str = "BASEMIND_GRAMMAR_OFFLINE";
/// Turns every runtime download off: grammars, components, the Hugging Face models and the
/// launcher's binary.
pub const OFFLINE_ENV: &str = "BASEMIND_OFFLINE";
/// Read-only component stores searched before the writable cache, separated like `PATH`.
pub const COMPONENT_STORE_ENV: &str = "BASEMIND_COMPONENT_STORE";
/// Writable component cache root, replacing `<data home>/components`.
pub const COMPONENT_CACHE_ENV: &str = "BASEMIND_COMPONENT_CACHE";
/// Component release-download mirror, keeping GitHub's layout (`<base>/v<version>/<archive>`).
pub const RELEASE_BASE_URL_ENV: &str = "BASEMIND_RELEASE_BASE_URL";
/// The Hugging Face client's own offline switch, the one the model downloads read.
pub const HF_HUB_OFFLINE_ENV: &str = "HF_HUB_OFFLINE";
/// The language pack's own override of its grammar cache base, honoured as before.
pub const GRAMMAR_CACHE_DIR_ENV: &str = "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR";
/// Base directory of the embedding and reranker model cache.
pub const MODEL_CACHE_DIR_ENV: &str = "BASEMIND_MODEL_CACHE_DIR";
/// Base directory of the tokenizer cache.
pub const TOKENIZER_CACHE_DIR_ENV: &str = "BASEMIND_TOKENIZER_CACHE_DIR";
/// The Hugging Face client's own cache variable, which the tokenizer download reads.
pub const HF_HUB_CACHE_ENV: &str = "HF_HUB_CACHE";
/// The directory OCR reads its `<lang>.traineddata` files from; with it set nothing is downloaded.
pub const TESSDATA_DIR_ENV: &str = "BASEMIND_TESSDATA_DIR";
pub const GIT_DELTA_CACHE_BYTES_ENV: &str = "BASEMIND_GIT_DELTA_CACHE_BYTES";
pub const BLAME_MAX_BYTES_ENV: &str = "BASEMIND_BLAME_MAX_BYTES";
pub const BLAME_MAX_LINES_ENV: &str = "BASEMIND_BLAME_MAX_LINES";
pub const GIT_CACHE_MAX_BYTES_ENV: &str = "BASEMIND_GIT_CACHE_LOG_MAX_BYTES";
pub const GREP_BLOOM_ENV: &str = "BASEMIND_GREP_BLOOM";
/// Daemon-hosted read stacks kept warm at once.
pub const WARM_READ_STACKS_ENV: &str = "BASEMIND_WARM_READ_STACKS";
/// Seconds a scan waits for the blob sweep or another scan of its workspace before it reports the
/// workspace busy.
pub const SCAN_WAIT_ENV: &str = "BASEMIND_SCAN_WAIT_SECS";
/// `off` skips the reference-resolution warm-up during a scan; any other value keeps it.
pub const RESOLVE_WARM_ENV: &str = "BASEMIND_RESOLVE_WARM";
/// `thread` or `process`: where document extraction runs.
pub const DOCUMENTS_ISOLATE_ENV: &str = "BASEMIND_DOCUMENTS_ISOLATE";
/// Most document extraction worker processes alive at once in `process` mode.
pub const DOCUMENT_WORKERS_ENV: &str = "BASEMIND_DOCUMENT_WORKERS";
/// Memory ceiling of one document extraction worker in MiB; `0` disables it.
pub const DOCUMENT_WORKER_MEMORY_MB_ENV: &str = "BASEMIND_DOCUMENT_WORKER_MEMORY_MB";
/// CPU seconds one document extraction worker may consume; `0` disables it.
pub const DOCUMENT_WORKER_CPU_SECS_ENV: &str = "BASEMIND_DOCUMENT_WORKER_CPU_SECS";
/// `auto`, `off` or `require`: whether a document extraction worker sandboxes itself.
pub const DOCUMENT_WORKER_SANDBOX_ENV: &str = "BASEMIND_DOCUMENT_WORKER_SANDBOX";
/// Cargo's home; `~/.cargo` when unset.
pub const CARGO_HOME_ENV: &str = "CARGO_HOME";
/// The Go module cache; `$GOPATH/pkg/mod` when unset.
pub const GOMODCACHE_ENV: &str = "GOMODCACHE";
/// Go's workspace path list; its first entry holds `pkg/mod`. `~/go` when unset.
pub const GOPATH_ENV: &str = "GOPATH";
/// The active Python virtual environment.
pub const VIRTUAL_ENV_ENV: &str = "VIRTUAL_ENV";

/// `lookup` with `std::env::var`'s reading: a value that is not Unicode counts as unset, and so
/// does a blank one (an exported but empty variable).
fn text(lookup: &impl Fn(&str) -> Option<OsString>, name: &str) -> Option<String> {
    lookup(name)
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.trim().is_empty())
}

/// Whether `value` is an exported but empty variable: empty or whitespace only. A value that is
/// not Unicode is never blank.
fn is_blank(value: &OsString) -> bool {
    value.to_str().is_some_and(|value| value.trim().is_empty())
}

/// The boolean variable `name`, `None` when it is unset or blank. A value that is not Unicode is
/// read lossily, so it is refused like any other non-boolean instead of counting as unset.
fn flag(lookup: &impl Fn(&str) -> Option<OsString>, name: &str) -> Result<Option<bool>, EngineError> {
    let value = lookup(name).map(|value| value.to_string_lossy().into_owned());
    bool_env(name, value.as_deref()).map_err(EngineError::invalid_argument)
}

/// The engine configuration the process environment and the user settings file describe, or the
/// error naming a boolean variable set to a value that is not one.
pub fn engine_config_from_env() -> Result<EngineConfig, EngineError> {
    crate::config::trust::warn_removed_variables(|name| std::env::var_os(name).is_some());
    engine_config_from(|name| std::env::var_os(name), &UserSettings::load())
}

/// The engine configuration `lookup` describes over `settings`, `lookup` standing in for
/// `std::env::var_os`: a variable that is set wins over the setting it names. A boolean variable
/// set to a value that is not one is an error naming it.
pub fn engine_config_from(
    lookup: impl Fn(&str) -> Option<OsString>,
    settings: &UserSettings,
) -> Result<EngineConfig, EngineError> {
    let mut config = EngineConfig::default();
    if let Some(home) = lookup(DATA_HOME_ENV).filter(|value| !is_blank(value)) {
        config.data_root = data_root_from(home);
    }
    config.trust.allow_repo_credentials = flag(&lookup, ALLOW_REPO_CREDENTIALS_ENV)?.unwrap_or(false);
    config.trust.allow_any_root = flag(&lookup, ALLOW_ANY_ROOT_ENV)?.unwrap_or(false);
    config.trust.allow_follow_symlinks = flag(&lookup, ALLOW_FOLLOW_SYMLINKS_ENV)?.unwrap_or(false);
    if let Some(value) = text(&lookup, ALLOW_EXTRA_ROOTS_ENV) {
        config.trust.extra_roots = ExtraRootsGrant::parse(&value, ALLOW_EXTRA_ROOTS_ENV);
    }
    if let Some(value) = text(&lookup, ALLOW_DEPENDENCY_ROOTS_ENV) {
        config.trust.dependency_roots = ExtraRootsGrant::parse(&value, ALLOW_DEPENDENCY_ROOTS_ENV);
    }
    config.dependency_homes = dependency_homes(&lookup);
    if let Some(millis) = text(&lookup, PARSE_TIMEOUT_MS_ENV).and_then(|raw| raw.parse::<u64>().ok()) {
        config.parse_timeout = Duration::from_millis(millis);
    }
    let offline_all = flag(&lookup, OFFLINE_ENV)?.unwrap_or(false);
    config.grammars.offline = flag(&lookup, GRAMMAR_OFFLINE_ENV)?.unwrap_or(false) || offline_all;
    env_config_components::apply(&lookup, offline_all, &mut config.components);
    // Blank counts as unset, as the language pack reads it. ~keep
    config.grammars.cache_dir = lookup(GRAMMAR_CACHE_DIR_ENV)
        .filter(|value| !is_blank(value))
        .map(absolute);
    config.models.cache_dir = lookup(MODEL_CACHE_DIR_ENV)
        .filter(|value| !is_blank(value))
        .map(absolute);
    config.models.offline = env_config_models::offline(&lookup, offline_all);
    config.ocr.tessdata_dir = lookup(TESSDATA_DIR_ENV)
        .filter(|value| !is_blank(value))
        .map(absolute)
        .or_else(|| settings.ocr.tessdata_dir.clone());
    config.gc.budget = cache_budget_with(text(&lookup, CACHE_BUDGET_ENV).as_deref(), settings.cache.budget_mb);
    config.gc.grace = cache_grace_from(text(&lookup, CACHE_GRACE_ENV).as_deref());
    config.gc.blob_grace = grace_from(text(&lookup, BLOB_GC_GRACE_ENV).as_deref());
    config.gc.superseded_hold = prune_hold_from(text(&lookup, PRUNE_AFTER_DAYS_ENV).as_deref());
    config.gc.workspace_max_index_bytes = workspace_cap_bytes(
        text(&lookup, WORKSPACE_MAX_INDEX_ENV).as_deref(),
        settings.cache.workspace_max_index_mb,
    );
    config.gc.workspace_max_vector_bytes = workspace_cap_bytes(
        text(&lookup, WORKSPACE_MAX_VECTOR_ENV).as_deref(),
        settings.cache.workspace_max_vector_mb,
    );
    config.min_free_bytes = headroom_bytes(text(&lookup, MIN_FREE_ENV).as_deref());
    config.max_live_daemons = max_live_daemons_from(text(&lookup, MAX_LIVE_DAEMONS_ENV).as_deref());
    git(&lookup, &mut config)?;
    config.index_cache_bytes = text(&lookup, INDEX_CACHE_BYTES_ENV).and_then(|raw| raw.parse::<u64>().ok());
    config.grep_bloom = flag(&lookup, GREP_BLOOM_ENV)?.unwrap_or(true);
    config.resolve_warm = lookup(RESOLVE_WARM_ENV).is_none_or(|value| value != "off");
    doc_isolation(&lookup, settings, &mut config)?;
    config.daemon_caps = DaemonCaps::from_vars(|name| text(&lookup, name));
    config.admission = AdmissionLimits::from_vars(|name| text(&lookup, name));
    config.pool.warm_read_stack_cap =
        crate::pool_config::warm_read_stack_cap_from(text(&lookup, WARM_READ_STACKS_ENV).as_deref());
    config.pool.scan_wait = crate::pool_config::scan_wait_from(text(&lookup, SCAN_WAIT_ENV).as_deref());
    check_runtime_flags(&lookup)?;
    Ok(config)
}

/// A workspace cap in bytes: the variable when it is set (blank or `0` meaning no cap), else the
/// user settings' MiB value. A variable always wins, including when it says "no cap".
fn workspace_cap_bytes(env: Option<&str>, settings_mb: Option<u64>) -> Option<u64> {
    match env.map(str::trim).filter(|raw| !raw.is_empty()) {
        Some(raw) => cap_bytes_from(Some(raw)),
        None => settings_mb
            .filter(|mb| *mb > 0)
            .map(|mb| mb.saturating_mul(1024 * 1024)),
    }
}

/// The document-extraction isolation: the variable over the user settings over the default. A mode
/// that is neither `thread` nor `process`, or a worker count that is not a positive integer, is an
/// error: a misspelt isolation setting must not fall back to the weaker mode in silence.
fn doc_isolation(
    lookup: &impl Fn(&str) -> Option<OsString>,
    settings: &UserSettings,
    config: &mut EngineConfig,
) -> Result<(), EngineError> {
    let policy = &mut config.doc_isolation;
    if let Some(mode) = settings.documents.isolate {
        policy.mode = mode;
    }
    if let Some(workers) = settings.documents.workers.filter(|workers| *workers > 0) {
        policy.workers = workers;
    }
    if let Some(mb) = settings.documents.worker_memory_mb {
        policy.worker_memory_mb = mb;
    }
    if let Some(secs) = settings.documents.worker_cpu_secs {
        policy.worker_cpu_secs = secs;
    }
    if let Some(mode) = settings.documents.worker_sandbox {
        policy.sandbox = mode;
    }
    if let Some(value) = text(lookup, DOCUMENTS_ISOLATE_ENV) {
        policy.mode = DocIsolation::parse(&value).ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "{DOCUMENTS_ISOLATE_ENV} must be `thread` or `process`, not {value:?}"
            ))
        })?;
    }
    if let Some(value) = text(lookup, DOCUMENT_WORKERS_ENV) {
        policy.workers = value
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|workers| *workers > 0)
            .ok_or_else(|| {
                EngineError::invalid_argument(format!(
                    "{DOCUMENT_WORKERS_ENV} must be a positive integer, not {value:?}"
                ))
            })?;
    }
    // `0` is the documented way to disable a limit, so it is accepted here even though the worker
    // count above is refused at zero.
    if let Some(value) = text(lookup, DOCUMENT_WORKER_MEMORY_MB_ENV) {
        policy.worker_memory_mb = value.trim().parse::<u64>().map_err(|_| {
            EngineError::invalid_argument(format!(
                "{DOCUMENT_WORKER_MEMORY_MB_ENV} must be a whole number of mebibytes (0 disables the limit), not {value:?}"
            ))
        })?;
    }
    if let Some(value) = text(lookup, DOCUMENT_WORKER_CPU_SECS_ENV) {
        policy.worker_cpu_secs = value.trim().parse::<u64>().map_err(|_| {
            EngineError::invalid_argument(format!(
                "{DOCUMENT_WORKER_CPU_SECS_ENV} must be a whole number of seconds (0 disables the limit), not {value:?}"
            ))
        })?;
    }
    if let Some(value) = text(lookup, DOCUMENT_WORKER_SANDBOX_ENV) {
        policy.sandbox = DocSandbox::parse(&value).ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "{DOCUMENT_WORKER_SANDBOX_ENV} must be `auto`, `off` or `require`, not {value:?}"
            ))
        })?;
    }
    Ok(())
}

/// Refuse a non-boolean value of the booleans the comms layer reads when it acts rather than at
/// install, so a mistyped one stops this process before any command runs.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn check_runtime_flags(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<(), EngineError> {
    for name in [
        crate::comms::http_auth::ALLOW_HTTP_ENV,
        crate::comms::http_auth::ALLOW_HTTP_REMOTE_ENV,
        crate::comms::singleton::NO_AUTOSPAWN_ENV,
        super::embed_worker::EMBED_BACKGROUND_ENV,
    ] {
        flag(lookup, name)?;
    }
    Ok(())
}

#[cfg(not(all(feature = "comms", any(unix, windows))))]
fn check_runtime_flags(_lookup: &impl Fn(&str) -> Option<OsString>) -> Result<(), EngineError> {
    Ok(())
}

fn git(lookup: &impl Fn(&str) -> Option<OsString>, config: &mut EngineConfig) -> Result<(), EngineError> {
    let git = &mut config.git;
    if let Some(bytes) = text(lookup, GIT_DELTA_CACHE_BYTES_ENV).and_then(|raw| raw.trim().parse::<usize>().ok()) {
        git.delta_cache_bytes = bytes;
    }
    if let Some(bytes) = text(lookup, BLAME_MAX_BYTES_ENV).and_then(|raw| raw.parse::<u64>().ok()) {
        git.blame_max_bytes = bytes;
    }
    if let Some(lines) = text(lookup, BLAME_MAX_LINES_ENV).and_then(|raw| raw.parse::<u64>().ok()) {
        git.blame_max_lines = lines;
    }
    if let Some(bytes) = text(lookup, GIT_CACHE_MAX_BYTES_ENV).and_then(|raw| raw.parse::<u64>().ok()) {
        git.cache_max_bytes = bytes;
    }
    git.discover_parents = flag(lookup, DISCOVER_PARENTS_ENV)?.unwrap_or(false);
    git.history_index = flag(lookup, HISTORY_INDEX_ENV)?.unwrap_or(true);
    Ok(())
}

/// The package caches `[documents.dependencies]` may read, each from its tool's own variable and
/// else its tool's default under the home directory. A relative value is resolved once, here.
fn dependency_homes(lookup: &impl Fn(&str) -> Option<OsString>) -> DependencyHomes {
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
    #[cfg(windows)]
    let home = set("USERPROFILE").map(PathBuf::from);
    #[cfg(not(windows))]
    let home = set("HOME").map(PathBuf::from);
    let gopath = set(GOPATH_ENV).and_then(|value| std::env::split_paths(&value).next());
    DependencyHomes {
        cargo_home: set(CARGO_HOME_ENV)
            .map(absolute)
            .or_else(|| home.as_ref().map(|home| home.join(".cargo"))),
        go_mod_cache: set(GOMODCACHE_ENV)
            .map(absolute)
            .or_else(|| gopath.map(|path| absolute(path.into_os_string()).join("pkg").join("mod")))
            .or_else(|| home.as_ref().map(|home| home.join("go").join("pkg").join("mod"))),
        virtual_env: set(VIRTUAL_ENV_ENV).map(absolute),
    }
}

/// `BASEMIND_DATA_HOME`'s value as a data home. A relative value is resolved against the current
/// directory here, once: the comms daemon runs in the comms dir, so a child that resolved it again
/// would use another home. An empty value is the current directory, as it was when the relative
/// value was joined as is.
fn data_root_from(value: OsString) -> DataRoot {
    DataRoot::new(absolute(value))
}

/// `value` as a path, a relative one resolved against the current directory.
fn absolute(value: OsString) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        return path;
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => path,
    }
}

/// The variable and value to set so the model downloads stay offline, when `lookup` sets
/// `BASEMIND_OFFLINE` true, or to a value that is not a boolean, which `install_from_env` then
/// refuses. The models are fetched by the Hugging Face client, which reads only its own
/// `HF_HUB_OFFLINE`; set, a model missing from the local cache is an error naming its file.
pub fn model_hub_offline(lookup: impl Fn(&str) -> Option<OsString>) -> Option<(&'static str, &'static str)> {
    flag(&lookup, OFFLINE_ENV)
        .unwrap_or(Some(true))
        .unwrap_or(false)
        .then_some((HF_HUB_OFFLINE_ENV, "1"))
}

/// The variable and value to set so the tokenizer is cached under `BASEMIND_TOKENIZER_CACHE_DIR`.
/// xberg 1.5.4 takes no cache directory for the tokenizer and resolves it through the Hugging Face
/// client, which reads `HF_HUB_CACHE`; a model has its own directory when `BASEMIND_MODEL_CACHE_DIR`
/// is set, so only a model without one follows the tokenizer's.
pub fn tokenizer_hub_cache(lookup: impl Fn(&str) -> Option<OsString>) -> Option<(&'static str, PathBuf)> {
    lookup(TOKENIZER_CACHE_DIR_ENV)
        .filter(|value| !is_blank(value))
        .map(|value| (HF_HUB_CACHE_ENV, absolute(value)))
}

/// Apply [`model_hub_offline`] and [`tokenizer_hub_cache`] to this process's environment, which the
/// processes it starts inherit.
///
/// # Safety
///
/// Call it before the process starts a second thread: setting a variable races with any read of
/// the environment on another thread.
pub unsafe fn export_model_hub_offline() {
    if let Some((name, value)) = model_hub_offline(|name| std::env::var_os(name)) {
        // SAFETY: the caller guarantees no other thread exists yet.
        unsafe { std::env::set_var(name, value) };
    }
    if let Some((name, value)) = tokenizer_hub_cache(|name| std::env::var_os(name)) {
        // SAFETY: the caller guarantees no other thread exists yet.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Build this process's engine from its environment. A boolean variable set to a value that is not
/// one is an error; another variable with a value it cannot use, or one of a removed setting, is
/// warned about once per process.
pub fn install_from_env() -> Result<Engine, EngineError> {
    crate::components::wire::install();
    Engine::new(engine_config_from_env()?)
}

/// [`install_from_env`] without its warnings, for a command that runs on every prompt or tool
/// call (the status line, the hooks): a misset variable would print on each one. The warnings are
/// still spent, so a later install in the process does not print them either.
pub fn install_from_env_quietly() -> Result<Engine, EngineError> {
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), install_from_env)
}

/// Refuse to run an in-process entry point (`mcp::serve_in_memory`, a harness, a bench) whose
/// installed data home is not the one `BASEMIND_DATA_HOME` names. Without it, a caller that exported
/// the variable but never installed the engine writes into the platform default, the user's live
/// cache, while believing it is isolated.
pub fn ensure_env_data_home_installed() -> Result<(), String> {
    check_data_home_installed(std::env::var_os(DATA_HOME_ENV), &DataRoot::current())
}

fn check_data_home_installed(value: Option<OsString>, installed: &DataRoot) -> Result<(), String> {
    let Some(value) = value.filter(|value| !is_blank(value)) else {
        return Ok(());
    };
    let named = data_root_from(value);
    if installed.same_home(&named) {
        Ok(())
    } else {
        Err(format!(
            "{DATA_HOME_ENV} names {} but this process uses the data home {}; install the engine \
             first (basemind::cli::env_config::install_from_env)",
            named.path().display(),
            installed.path().display()
        ))
    }
}

#[path = "env_config_components.rs"]
mod env_config_components;
#[path = "env_config_models.rs"]
mod env_config_models;

#[cfg(test)]
#[path = "env_config_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "env_config_cap_tests.rs"]
mod cap_tests;
