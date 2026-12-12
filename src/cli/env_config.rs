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
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::daemon_lock::MAX_LIVE_DAEMONS;
    use crate::store_gc_budget::CacheBudget;

    fn try_config_of(vars: &[(&str, &str)]) -> Result<EngineConfig, EngineError> {
        try_config_with(vars, &UserSettings::default())
    }

    fn try_config_with(vars: &[(&str, &str)], settings: &UserSettings) -> Result<EngineConfig, EngineError> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        engine_config_from(|name| vars.get(name).cloned(), settings)
    }

    fn config_of(vars: &[(&str, &str)]) -> EngineConfig {
        try_config_of(vars).expect("a valid environment")
    }

    fn config_with(vars: &[(&str, &str)], settings: &UserSettings) -> EngineConfig {
        try_config_with(vars, settings).expect("a valid environment")
    }

    /// Every boolean variable the environment configures, comms ones included.
    fn boolean_variables() -> Vec<&'static str> {
        let engine = [
            ALLOW_REPO_CREDENTIALS_ENV,
            ALLOW_ANY_ROOT_ENV,
            ALLOW_FOLLOW_SYMLINKS_ENV,
            GRAMMAR_OFFLINE_ENV,
            OFFLINE_ENV,
            GREP_BLOOM_ENV,
            DISCOVER_PARENTS_ENV,
            HISTORY_INDEX_ENV,
        ];
        #[cfg(all(feature = "comms", any(unix, windows)))]
        let comms = [
            crate::comms::http_auth::ALLOW_HTTP_ENV,
            crate::comms::http_auth::ALLOW_HTTP_REMOTE_ENV,
            crate::comms::singleton::NO_AUTOSPAWN_ENV,
            super::super::embed_worker::EMBED_BACKGROUND_ENV,
        ];
        #[cfg(not(all(feature = "comms", any(unix, windows))))]
        let comms: [&'static str; 0] = [];
        engine.into_iter().chain(comms).collect()
    }

    #[test]
    fn a_boolean_variable_set_to_a_non_boolean_is_an_error_naming_it() {
        for name in boolean_variables() {
            for value in ["maybe", "2", "enabled", "y"] {
                let refused = try_config_of(&[(name, value)]);
                assert_eq!(
                    refused.map_err(|error| error.to_string()),
                    Err(format!(
                        "{name}={value:?} is not a boolean: use 1, true, yes, on or 0, false, no, off"
                    )),
                    "{name}={value:?}"
                );
            }
            for value in ["1", "true", "YES", "on", "0", "false", "No", "OFF", "", " "] {
                assert!(try_config_of(&[(name, value)]).is_ok(), "{name}={value:?} is accepted");
            }
        }
    }

    #[test]
    fn the_data_home_variable_sets_an_absolute_data_root() {
        // An absolute path is spelled differently on Windows. ~keep
        #[cfg(unix)]
        assert_eq!(
            config_of(&[(DATA_HOME_ENV, "/srv/basemind")]).data_root,
            DataRoot::new("/srv/basemind")
        );
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            config_of(&[(DATA_HOME_ENV, "bm/data")]).data_root,
            DataRoot::new(cwd.join("bm/data")),
            "a relative value is resolved against the current directory once"
        );
        for blank in ["", "  "] {
            assert_eq!(
                config_of(&[(DATA_HOME_ENV, blank)]).data_root,
                DataRoot::platform_default(),
                "a blank value counts as unset: {blank:?}"
            );
        }
        assert_eq!(config_of(&[]).data_root, DataRoot::platform_default());
    }

    #[test]
    fn an_entry_point_refuses_a_data_home_it_did_not_install() {
        let home = tempfile::tempdir().expect("tempdir");
        let installed = DataRoot::new(home.path());
        assert_eq!(check_data_home_installed(None, &installed), Ok(()));
        for blank in ["", "  "] {
            assert_eq!(check_data_home_installed(Some(blank.into()), &installed), Ok(()));
        }
        assert_eq!(
            check_data_home_installed(Some(home.path().as_os_str().to_owned()), &installed),
            Ok(())
        );
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let refused = check_data_home_installed(Some(elsewhere.path().as_os_str().to_owned()), &installed);
        assert!(refused.is_err_and(|message| message.contains("install_from_env")));
    }

    #[test]
    fn each_trust_variable_grants_only_on_a_grant_word() {
        for name in [
            ALLOW_REPO_CREDENTIALS_ENV,
            ALLOW_ANY_ROOT_ENV,
            ALLOW_FOLLOW_SYMLINKS_ENV,
        ] {
            let read = |config: &EngineConfig| match name {
                ALLOW_REPO_CREDENTIALS_ENV => config.trust.allow_repo_credentials,
                ALLOW_ANY_ROOT_ENV => config.trust.allow_any_root,
                _ => config.trust.allow_follow_symlinks,
            };
            for word in ["1", "true", " TRUE ", "yes", "on", "On"] {
                assert!(read(&config_of(&[(name, word)])), "{name}={word:?} grants");
            }
            for word in ["0", "false", "no", "off", "OFF", ""] {
                assert!(!read(&config_of(&[(name, word)])), "{name}={word:?} does not grant");
            }
            assert!(!read(&config_of(&[])), "{name} unset does not grant");
        }
    }

    #[test]
    fn the_parse_timeout_variable_takes_whole_milliseconds() {
        let timeout = |vars: &[(&str, &str)]| config_of(vars).parse_timeout;
        assert_eq!(timeout(&[]), crate::lang::DEFAULT_PARSE_TIMEOUT);
        assert_eq!(timeout(&[(PARSE_TIMEOUT_MS_ENV, "250")]), Duration::from_millis(250));
        assert_eq!(
            timeout(&[(PARSE_TIMEOUT_MS_ENV, " 250")]),
            crate::lang::DEFAULT_PARSE_TIMEOUT
        );
        assert_eq!(
            timeout(&[(PARSE_TIMEOUT_MS_ENV, "soon")]),
            crate::lang::DEFAULT_PARSE_TIMEOUT
        );
    }

    #[test]
    fn the_grammar_offline_variable_is_a_boolean_off_by_default() {
        let offline = |vars: &[(&str, &str)]| config_of(vars).grammars.offline;
        assert!(!offline(&[]));
        assert!(!offline(&[(GRAMMAR_OFFLINE_ENV, "")]));
        for word in ["0", "false", "FALSE", "no", "off"] {
            assert!(!offline(&[(GRAMMAR_OFFLINE_ENV, word)]), "{word:?} is not offline");
        }
        for word in ["1", "true", "yes", "on"] {
            assert!(offline(&[(GRAMMAR_OFFLINE_ENV, word)]), "{word:?} is offline");
        }
    }

    #[test]
    fn either_offline_variable_keeps_grammars_offline() {
        let offline = |vars: &[(&str, &str)]| config_of(vars).grammars.offline;
        for word in ["1", "true", " YES ", "on"] {
            assert!(offline(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?} is offline");
        }
        for word in ["", "0", "false", "No", "off"] {
            assert!(!offline(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?} is online");
        }
        assert!(
            offline(&[(OFFLINE_ENV, "1"), (GRAMMAR_OFFLINE_ENV, "false")]),
            "BASEMIND_OFFLINE wins over the grammar variable"
        );
    }

    #[test]
    fn the_offline_variable_turns_the_model_hub_offline() {
        let export = |vars: &[(&str, &str)]| {
            let vars: HashMap<String, OsString> = vars
                .iter()
                .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
                .collect();
            model_hub_offline(move |name| vars.get(name).cloned())
        };
        assert_eq!(export(&[(OFFLINE_ENV, "1")]), Some((HF_HUB_OFFLINE_ENV, "1")));
        assert_eq!(export(&[(OFFLINE_ENV, " ON ")]), Some((HF_HUB_OFFLINE_ENV, "1")));
        assert_eq!(
            export(&[(OFFLINE_ENV, "true"), (HF_HUB_OFFLINE_ENV, "0")]),
            Some((HF_HUB_OFFLINE_ENV, "1")),
            "BASEMIND_OFFLINE wins over the hub's own switch"
        );
        assert_eq!(
            export(&[(OFFLINE_ENV, "maybe")]),
            Some((HF_HUB_OFFLINE_ENV, "1")),
            "a non-boolean fails closed until install_from_env refuses it"
        );
        assert_eq!(export(&[]), None);
        assert_eq!(export(&[(OFFLINE_ENV, "off")]), None);
    }

    #[test]
    fn the_grammar_cache_variable_moves_the_grammar_cache() {
        assert_eq!(config_of(&[]).grammars.cache_dir, None, "under the data home");
        assert_eq!(config_of(&[(GRAMMAR_CACHE_DIR_ENV, " ")]).grammars.cache_dir, None);
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            config_of(&[(GRAMMAR_CACHE_DIR_ENV, "grammars")]).grammars.cache_dir,
            Some(cwd.join("grammars"))
        );
    }

    #[test]
    fn the_model_cache_variable_moves_the_model_cache() {
        assert_eq!(config_of(&[]).models.cache_dir, None, "the Hugging Face default");
        assert_eq!(config_of(&[(MODEL_CACHE_DIR_ENV, " ")]).models.cache_dir, None);
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            config_of(&[(MODEL_CACHE_DIR_ENV, "models")]).models.cache_dir,
            Some(cwd.join("models"))
        );
        let absolute = cwd.join("srv").join("models");
        assert_eq!(
            config_of(&[(MODEL_CACHE_DIR_ENV, absolute.to_str().expect("utf-8 path"))])
                .models
                .cache_dir,
            Some(absolute)
        );
    }

    #[test]
    fn the_tokenizer_cache_variable_names_the_hub_cache() {
        let lookup = |value: Option<&'static str>| {
            move |name: &str| {
                (name == TOKENIZER_CACHE_DIR_ENV)
                    .then(|| value.map(OsString::from))
                    .flatten()
            }
        };
        assert_eq!(tokenizer_hub_cache(lookup(None)), None);
        assert_eq!(tokenizer_hub_cache(lookup(Some(" "))), None);
        let dir = std::env::current_dir().expect("cwd").join("srv").join("tokenizers");
        let value: &'static str = Box::leak(dir.to_str().expect("utf-8 path").to_owned().into_boxed_str());
        assert_eq!(tokenizer_hub_cache(lookup(Some(value))), Some((HF_HUB_CACHE_ENV, dir)));
    }

    #[test]
    fn the_cache_and_disk_variables_reach_the_gc_policy() {
        let config = config_of(&[
            (CACHE_BUDGET_ENV, "512"),
            (CACHE_GRACE_ENV, "30"),
            (BLOB_GC_GRACE_ENV, "0"),
            (PRUNE_AFTER_DAYS_ENV, "3"),
            (MIN_FREE_ENV, "64"),
            (MAX_LIVE_DAEMONS_ENV, "3"),
        ]);
        assert_eq!(config.gc.budget, Some(CacheBudget::Fixed(512 << 20)));
        assert_eq!(config.gc.grace, Duration::from_secs(30 * 60));
        assert_eq!(config.gc.blob_grace, Duration::ZERO);
        assert_eq!(config.gc.superseded_hold, Duration::from_secs(3 * 24 * 60 * 60));
        assert_eq!(config.min_free_bytes, 64 << 20);
        assert_eq!(config.max_live_daemons, 3);

        let defaults = config_of(&[]);
        assert_eq!(defaults, EngineConfig::default());
        assert_eq!(config_of(&[(CACHE_BUDGET_ENV, "0")]).gc.budget, None);
        assert_eq!(defaults.gc.budget, Some(CacheBudget::DiskAware));
        assert_eq!(
            config_of(&[(MAX_LIVE_DAEMONS_ENV, "0")]).max_live_daemons,
            MAX_LIVE_DAEMONS
        );
    }

    #[test]
    fn the_tessdata_directory_comes_from_the_variable_over_the_user_settings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (from_settings, from_env) = (tmp.path().join("from_settings"), tmp.path().join("from_env"));
        let env_value = from_env.to_str().expect("utf-8 path");
        let mut settings = UserSettings::default();
        settings.ocr.tessdata_dir = Some(from_settings.clone());
        let dir = |vars: &[(&str, &str)], settings: &UserSettings| config_with(vars, settings).ocr.tessdata_dir;
        assert_eq!(dir(&[], &UserSettings::default()), None, "xberg resolves and downloads");
        assert_eq!(dir(&[], &settings), Some(from_settings.clone()));
        assert_eq!(
            dir(&[(TESSDATA_DIR_ENV, env_value)], &settings),
            Some(from_env),
            "the variable wins over the file"
        );
        assert_eq!(
            dir(&[(TESSDATA_DIR_ENV, " ")], &settings),
            Some(from_settings),
            "a blank variable counts as unset"
        );
    }

    #[test]
    fn the_user_settings_set_the_budget_and_the_variable_wins() {
        let settings = |budget_mb: u64| {
            let mut settings = UserSettings::default();
            settings.cache.budget_mb = Some(budget_mb);
            settings
        };
        let budget = |vars: &[(&str, &str)], settings: &UserSettings| config_with(vars, settings).gc.budget;
        assert_eq!(budget(&[], &settings(8192)), Some(CacheBudget::Fixed(8192 << 20)));
        assert_eq!(budget(&[], &settings(0)), None, "0 disables enforcement");
        assert_eq!(
            budget(&[(CACHE_BUDGET_ENV, "512")], &settings(8192)),
            Some(CacheBudget::Fixed(512 << 20)),
            "the variable wins over the file"
        );
        assert_eq!(budget(&[(CACHE_BUDGET_ENV, "0")], &settings(8192)), None);
        assert_eq!(
            budget(&[], &UserSettings::default()),
            Some(CacheBudget::DiskAware),
            "neither: the disk-aware default"
        );
    }

    #[test]
    fn a_blank_budget_variable_counts_as_unset() {
        let mut settings = UserSettings::default();
        settings.cache.budget_mb = Some(8192);
        for blank in ["", "  "] {
            let vars = [(CACHE_BUDGET_ENV, blank)];
            assert_eq!(
                config_with(&vars, &UserSettings::default()).gc.budget,
                Some(CacheBudget::DiskAware)
            );
            assert_eq!(
                config_with(&vars, &settings).gc.budget,
                Some(CacheBudget::Fixed(8192 << 20))
            );
        }
    }

    #[test]
    fn document_extraction_runs_on_a_thread_unless_the_operator_says_otherwise() {
        let policy = config_of(&[]).doc_isolation;
        assert_eq!(policy.mode, DocIsolation::Thread);
        assert_eq!(policy.workers, crate::config::engine::DEFAULT_DOC_WORKERS);
        assert_eq!(policy.program, None);
        assert_eq!(
            policy.worker_memory_mb,
            crate::config::engine::DEFAULT_DOC_WORKER_MEMORY_MB
        );
        assert_eq!(
            policy.worker_cpu_secs,
            crate::config::engine::DEFAULT_DOC_WORKER_CPU_SECS
        );
    }

    #[test]
    fn the_worker_limit_variables_win_over_the_user_settings() {
        let mut settings = UserSettings::default();
        settings.documents.worker_memory_mb = Some(1024);
        settings.documents.worker_cpu_secs = Some(60);
        let from_settings = config_with(&[], &settings).doc_isolation;
        assert_eq!(
            (from_settings.worker_memory_mb, from_settings.worker_cpu_secs),
            (1024, 60)
        );

        let overridden = config_with(
            &[
                (DOCUMENT_WORKER_MEMORY_MB_ENV, "2048"),
                (DOCUMENT_WORKER_CPU_SECS_ENV, "120"),
            ],
            &settings,
        )
        .doc_isolation;
        assert_eq!((overridden.worker_memory_mb, overridden.worker_cpu_secs), (2048, 120));

        let disabled = config_with(
            &[
                (DOCUMENT_WORKER_MEMORY_MB_ENV, "0"),
                (DOCUMENT_WORKER_CPU_SECS_ENV, "0"),
            ],
            &settings,
        )
        .doc_isolation;
        assert_eq!((disabled.worker_memory_mb, disabled.worker_cpu_secs), (0, 0));
    }

    #[test]
    fn a_misspelt_worker_limit_is_an_error_naming_the_variable() {
        for (name, value) in [
            (DOCUMENT_WORKER_MEMORY_MB_ENV, "big"),
            (DOCUMENT_WORKER_MEMORY_MB_ENV, "-1"),
            (DOCUMENT_WORKER_CPU_SECS_ENV, "many"),
        ] {
            let refused = try_config_of(&[(name, value)]);
            assert!(
                refused.is_err_and(|error| error.to_string().contains(name)),
                "{name}={value} must be refused by name"
            );
        }
    }

    #[test]
    fn the_isolation_variables_win_over_the_user_settings() {
        let mut settings = UserSettings::default();
        settings.documents.isolate = Some(DocIsolation::Process);
        settings.documents.workers = Some(2);
        let from_settings = config_with(&[], &settings).doc_isolation;
        assert_eq!((from_settings.mode, from_settings.workers), (DocIsolation::Process, 2));

        let overridden = config_with(
            &[(DOCUMENTS_ISOLATE_ENV, " Thread "), (DOCUMENT_WORKERS_ENV, "6")],
            &settings,
        )
        .doc_isolation;
        assert_eq!((overridden.mode, overridden.workers), (DocIsolation::Thread, 6));

        let blank = config_with(&[(DOCUMENTS_ISOLATE_ENV, " ")], &settings).doc_isolation;
        assert_eq!(blank.mode, DocIsolation::Process, "a blank variable counts as unset");
    }

    #[test]
    fn a_misspelt_isolation_setting_is_an_error_not_the_weaker_mode() {
        for (name, value) in [
            (DOCUMENTS_ISOLATE_ENV, "sandbox"),
            (DOCUMENTS_ISOLATE_ENV, "1"),
            (DOCUMENT_WORKERS_ENV, "0"),
            (DOCUMENT_WORKERS_ENV, "many"),
        ] {
            let refused = try_config_of(&[(name, value)]);
            assert!(
                refused.is_err_and(|error| error.to_string().contains(name)),
                "{name}={value} must be refused by name"
            );
        }
    }

    #[test]
    fn the_git_index_and_grep_variables_reach_the_config() {
        let config = config_of(&[
            (GIT_DELTA_CACHE_BYTES_ENV, " 0 "),
            (BLAME_MAX_BYTES_ENV, "4096"),
            (BLAME_MAX_LINES_ENV, "10"),
            (GIT_CACHE_MAX_BYTES_ENV, "0"),
            (DISCOVER_PARENTS_ENV, "1"),
            (HISTORY_INDEX_ENV, "0"),
            (INDEX_CACHE_BYTES_ENV, "1048576"),
            (GREP_BLOOM_ENV, "0"),
        ]);
        assert_eq!(config.git.delta_cache_bytes, 0);
        assert_eq!(config.git.blame_max_bytes, 4096);
        assert_eq!(config.git.blame_max_lines, 10);
        assert_eq!(config.git.cache_max_bytes, 0);
        assert!(config.git.discover_parents);
        assert!(!config.git.history_index);
        assert_eq!(config.index_cache_bytes, Some(1 << 20));
        assert!(!config.grep_bloom);
        assert!(!config_of(&[(RESOLVE_WARM_ENV, "off")]).resolve_warm);
        assert!(config_of(&[(RESOLVE_WARM_ENV, "on")]).resolve_warm);
        assert!(config_of(&[]).resolve_warm);

        let defaults = config_of(&[
            (DISCOVER_PARENTS_ENV, "0"),
            (HISTORY_INDEX_ENV, ""),
            (GREP_BLOOM_ENV, "1"),
        ]);
        assert!(!defaults.git.discover_parents);
        assert!(defaults.git.history_index, "a blank value counts as unset");
        assert!(defaults.grep_bloom);
        assert_eq!(
            config_of(&[(BLAME_MAX_BYTES_ENV, " 4096")]).git.blame_max_bytes,
            1 << 20
        );
    }

    #[test]
    fn the_daemon_cap_variables_reach_the_daemon_caps() {
        use crate::config::daemon::{MAX_FOOTPRINT_MB_ENV, MAX_SCAN_THREADS_ENV, MIN_DEBOUNCE_MS_ENV};
        let caps = config_of(&[
            (MAX_SCAN_THREADS_ENV, " 12 "),
            (MAX_FOOTPRINT_MB_ENV, "0"),
            (MIN_DEBOUNCE_MS_ENV, "500"),
        ])
        .daemon_caps;
        let defaults = DaemonCaps::default();
        assert_eq!(caps.scan_threads, 12);
        assert_eq!(caps.footprint_mb, defaults.footprint_mb, "zero keeps the default");
        assert_eq!(caps.min_debounce_ms, 500);
        assert_eq!(caps.embed_threads, defaults.embed_threads);
    }

    #[test]
    fn the_admission_variables_reach_the_admission_limits() {
        use crate::config::daemon::{HEAVY_CONCURRENCY_ENV, MEDIUM_CONCURRENCY_ENV, QUEUE_WAIT_MS_ENV};
        let limits = config_of(&[
            (HEAVY_CONCURRENCY_ENV, "5"),
            (MEDIUM_CONCURRENCY_ENV, "9"),
            (QUEUE_WAIT_MS_ENV, "750"),
        ])
        .admission;
        assert_eq!(limits.heavy_concurrency, 5);
        assert_eq!(limits.medium_concurrency, 9);
        assert_eq!(limits.queue_wait, Duration::from_millis(750));
        assert_eq!(config_of(&[]).admission, AdmissionLimits::default());
    }

    #[test]
    fn the_dependency_roots_variable_grants_every_workspace_or_a_list() {
        assert_eq!(config_of(&[]).trust.dependency_roots, ExtraRootsGrant::Denied);
        assert_eq!(
            config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "true")])
                .trust
                .dependency_roots,
            ExtraRootsGrant::Every
        );
        assert_eq!(
            config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "off")]).trust.dependency_roots,
            ExtraRootsGrant::Denied,
            "a false word grants no workspace"
        );
        // An absolute path is spelled differently on Windows. ~keep
        #[cfg(unix)]
        assert_eq!(
            config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "/work/a")])
                .trust
                .dependency_roots,
            ExtraRootsGrant::Workspaces(vec!["/work/a".into()])
        );
    }

    // The home variable and absolute paths are spelled differently on Windows. ~keep
    #[cfg(unix)]
    #[test]
    fn the_package_cache_variables_reach_the_dependency_homes() {
        let homes = config_of(&[("HOME", "/home/op")]).dependency_homes;
        assert_eq!(homes.cargo_home, Some("/home/op/.cargo".into()));
        assert_eq!(homes.go_mod_cache, Some("/home/op/go/pkg/mod".into()));
        assert_eq!(homes.virtual_env, None);

        let homes = config_of(&[
            ("HOME", "/home/op"),
            (CARGO_HOME_ENV, "/opt/cargo"),
            (GOPATH_ENV, "/opt/go:/srv/go"),
            (VIRTUAL_ENV_ENV, "/srv/venv"),
        ])
        .dependency_homes;
        assert_eq!(homes.cargo_home, Some("/opt/cargo".into()));
        assert_eq!(
            homes.go_mod_cache,
            Some("/opt/go/pkg/mod".into()),
            "the first GOPATH entry"
        );
        assert_eq!(homes.virtual_env, Some("/srv/venv".into()));

        let homes = config_of(&[(GOMODCACHE_ENV, "/cache/mod"), (GOPATH_ENV, "/opt/go")]).dependency_homes;
        assert_eq!(
            homes.go_mod_cache,
            Some("/cache/mod".into()),
            "GOMODCACHE wins over GOPATH"
        );
        assert_eq!(homes.cargo_home, None, "no home and no CARGO_HOME: no cargo cache");
    }

    #[test]
    fn the_extra_roots_variable_grants_every_workspace_or_a_list() {
        assert_eq!(config_of(&[]).trust.extra_roots, ExtraRootsGrant::Denied);
        assert_eq!(
            config_of(&[(ALLOW_EXTRA_ROOTS_ENV, "yes")]).trust.extra_roots,
            ExtraRootsGrant::Every
        );
        // An absolute path is spelled differently on Windows. ~keep
        #[cfg(unix)]
        assert_eq!(
            config_of(&[(ALLOW_EXTRA_ROOTS_ENV, "/work/a:relative:/work/b")])
                .trust
                .extra_roots,
            ExtraRootsGrant::Workspaces(vec!["/work/a".into(), "/work/b".into()])
        );
    }
}

#[cfg(test)]
#[path = "env_config_cap_tests.rs"]
mod cap_tests;
