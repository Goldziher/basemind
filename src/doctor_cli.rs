//! `basemind doctor` — a one-shot health check of this installation and workspace.
//!
//! Filesystem and process probes only: it never opens the index, never spawns the daemon and never
//! touches the network, so it is safe to run on a wedged machine. Exit code is 1 when any check
//! fails; warnings do not fail it.

use std::path::Path;

use anyhow::Result;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "FAIL",
        }
    }
}

struct Check {
    name: &'static str,
    level: Level,
    detail: String,
}

impl Check {
    fn new(name: &'static str, level: Level, detail: impl Into<String>) -> Self {
        Self {
            name,
            level,
            detail: detail.into(),
        }
    }
}

pub(crate) fn cmd_doctor(root: &Path, json_out: bool) -> Result<()> {
    let mut checks = vec![Check::new("version", Level::Ok, env!("CARGO_PKG_VERSION"))];
    checks.push(check_root(root));
    checks.push(check_config(root));
    checks.push(check_index(root));
    checks.push(check_grammars());
    checks.push(check_hook(root));
    checks.push(check_daemon());
    checks.push(check_watches(root));
    checks.push(check_cache_budget());
    checks.extend(check_external_indexes(root));

    let failed = checks.iter().any(|c| c.level == Level::Fail);
    if json_out {
        let rows: Vec<_> = checks
            .iter()
            .map(|c| json!({ "check": c.name, "status": c.level.label(), "detail": c.detail }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": !failed, "checks": rows }))?
        );
    } else {
        for c in &checks {
            println!("{:<5} {:<9} {}", c.level.label(), c.name, c.detail);
        }
    }
    if failed {
        anyhow::bail!("doctor found problems; see the FAIL rows above");
    }
    Ok(())
}

fn check_root(root: &Path) -> Check {
    match basemind::config::root_guard::workspace_root_verdict(root) {
        Ok(resolved) => Check::new("root", Level::Ok, resolved.display().to_string()),
        Err(refusal) => Check::new(
            "root",
            Level::Fail,
            basemind::config::root_guard::refusal_message(root, refusal),
        ),
    }
}

fn check_config(root: &Path) -> Check {
    match basemind::config::overrides::load_with_overrides(root, None, None) {
        Ok(_) => Check::new("config", Level::Ok, "basemind.toml loaded"),
        Err(basemind::config::ConfigError::NotFound(_)) => Check::new(
            "config",
            Level::Ok,
            "no basemind.toml; defaults apply (`basemind init` writes one)",
        ),
        Err(e) => Check::new("config", Level::Fail, e.to_string()),
    }
}

/// Whether the workspace's directories fit under the inotify watch limit. Linux only: macOS and
/// Windows watch the tree with one recursive watch.
#[cfg(target_os = "linux")]
fn check_watches(root: &Path) -> Check {
    let config = match basemind::config::overrides::load_with_overrides(root, None, None) {
        Ok(loaded) => loaded.config,
        Err(_) => basemind::config::default_for_root(root),
    };
    let demand = match basemind::watcher::watch_demand(root, &config) {
        Ok(demand) => demand,
        Err(e) => {
            return Check::new(
                "watches",
                Level::Warn,
                format!("cannot count the directories to watch: {e}"),
            );
        }
    };
    let limit = basemind::watch_health::max_user_watches();
    let current = limit.map_or_else(|| "unknown".to_string(), |limit| limit.to_string());
    if basemind::watch_health::demand_exceeds_limit(demand, limit) {
        return Check::new(
            "watches",
            Level::Warn,
            format!(
                "{demand} directories to watch exceed {sysctl} ({current}), so some edits would go unindexed \
                 until a rescan; raise it, e.g. `sudo sysctl -w {sysctl}={}`",
                basemind::watch_health::SUGGESTED_MAX_USER_WATCHES,
                sysctl = basemind::watch_health::MAX_USER_WATCHES_SYSCTL,
            ),
        );
    }
    Check::new(
        "watches",
        Level::Ok,
        format!(
            "{demand} directories to watch; {} is {current}",
            basemind::watch_health::MAX_USER_WATCHES_SYSCTL
        ),
    )
}

#[cfg(not(target_os = "linux"))]
fn check_watches(_root: &Path) -> Check {
    Check::new("watches", Level::Ok, "one recursive watch; no per-directory limit")
}

fn check_index(root: &Path) -> Check {
    let cache = basemind::store::workspace_cache_dir(root);
    let index = cache
        .join(basemind::store::VIEWS_DIR)
        .join(basemind::store::VIEW_WORKING)
        .join(basemind::store::INDEX_FILE);
    if !index.exists() {
        return Check::new("index", Level::Warn, "no index yet; run `basemind scan`");
    }
    let writer = match basemind::store::probe_writer_lock(&cache) {
        basemind::store::WriterProbe::Free => "no writer running".to_string(),
        basemind::store::WriterProbe::Held { holder: Some(meta) } => {
            format!("writer: `{}` (pid {})", meta.command, meta.pid)
        }
        basemind::store::WriterProbe::Held { holder: None } => "a writer holds the lock".to_string(),
    };
    match basemind::store::read_status_sidecar(&cache).and_then(|status| status.degraded_summary()) {
        Some(summary) => Check::new(
            "index",
            Level::Warn,
            format!("degraded: {summary}; run `basemind scan`; {writer}"),
        ),
        None => Check::new("index", Level::Ok, format!("{}; {writer}", index.display())),
    }
}

fn check_grammars() -> Check {
    let langs = basemind::lang::downloaded_languages();
    if langs.is_empty() {
        Check::new(
            "grammars",
            Level::Warn,
            "none downloaded yet; `basemind lang install` fetches them",
        )
    } else {
        Check::new("grammars", Level::Ok, format!("{} downloaded", langs.len()))
    }
}

fn check_hook(root: &Path) -> Check {
    match basemind::cli::hook::resolve_hooks_dir(root) {
        Ok(dir) if basemind::cli::hook::is_installed(&dir) => {
            Check::new("hook", Level::Ok, format!("pre-commit installed in {}", dir.display()))
        }
        Ok(dir) if basemind::cli::hook::is_edited(&dir) => Check::new(
            "hook",
            Level::Warn,
            "pre-commit hook was edited since `basemind hook install`; `basemind hook install --force` replaces it",
        ),
        Ok(_) => Check::new(
            "hook",
            Level::Ok,
            "pre-commit hook not installed (optional: `basemind hook install`)",
        ),
        Err(_) => Check::new("hook", Level::Ok, "not a git repository"),
    }
}

/// How long ago `modified` was, as `3d`, `5h`, `12m` or `now`; `unknown` without an mtime.
fn age_label(modified: Option<std::time::SystemTime>) -> String {
    let Some(elapsed) = modified.and_then(|time| time.elapsed().ok()) else {
        return "unknown age".to_string();
    };
    match elapsed.as_secs() {
        secs if secs >= 86_400 => format!("{}d old", secs / 86_400),
        secs if secs >= 3_600 => format!("{}h old", secs / 3_600),
        secs if secs >= 60 => format!("{}m old", secs / 60),
        _ => "just written".to_string(),
    }
}

/// The external-index section (#809): the artefacts on disk, the configured indexes with their
/// warnings, and per indexer family the binary, its version, the build inputs and the command that
/// would produce an index. It reads the file system and runs each found indexer once with its
/// version flag; it never runs a build and reads no index.
fn check_external_indexes(root: &Path) -> Vec<Check> {
    use basemind::intel::external_index::{discover, prepare, resolve_configured, toolchain};
    let config = match basemind::config::overrides::load_with_overrides(root, None, None) {
        Ok(loaded) => loaded.config,
        Err(_) => basemind::config::default_for_root(root),
    };
    let table = &config.code_intel.external_indexes;
    let artefacts = discover::discover(root);
    let found = if artefacts.is_empty() {
        "no artefacts found".to_string()
    } else {
        artefacts
            .iter()
            .map(|artefact| {
                format!(
                    "{} ({}, {})",
                    artefact.rel,
                    artefact.format.as_str(),
                    age_label(artefact.modified)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let state = if table.enabled { "enabled" } else { "off" };
    let mut checks = vec![Check::new("indexes", Level::Ok, format!("{state}; {found}"))];
    for index in resolve_configured(root, table) {
        if let Some(warning) = index.status.warning(&index.rel) {
            checks.push(Check::new("indexes", Level::Warn, warning));
        }
    }
    let path_dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let applicable: Vec<String> = toolchain::detect(root, &path_dirs, true)
        .iter()
        .filter(|report| report.applies())
        .map(toolchain::FamilyReport::summary)
        .collect();
    if applicable.is_empty() {
        checks.push(Check::new("indexers", Level::Ok, "no indexer build inputs found"));
    }
    checks.extend(
        prepare::setup_notes(root, &path_dirs)
            .into_iter()
            .map(|note| Check::new("indexers", Level::Warn, note)),
    );
    checks.extend(
        applicable
            .into_iter()
            .map(|line| Check::new("indexers", Level::Ok, line)),
    );
    checks
}

/// Surfaces a cache that is knowingly over budget because the budget pass refused to evict an
/// in-use workspace (see `basemind::store_gc_protect`). Reads only the persisted `gc-state.json`.
fn check_cache_budget() -> Check {
    use basemind::store_gc::{GcStatus, read_gc_state};
    match read_gc_state(&basemind::data_root::DataRoot::current()) {
        Some(state) if state.status == GcStatus::OverBudget => {
            let kept: Vec<String> = state
                .protected_workspaces
                .iter()
                .map(|ws| {
                    format!(
                        "{} ({} bytes, {:?})",
                        ws.root.as_deref().unwrap_or(&ws.key),
                        ws.bytes,
                        ws.reason
                    )
                })
                .collect();
            Check::new(
                "cache",
                Level::Warn,
                format!(
                    "over the {} byte budget; kept in-use workspaces: {}. Raise BASEMIND_CACHE_BUDGET_MB",
                    state.cache_budget_bytes.unwrap_or(0),
                    if kept.is_empty() {
                        "none recorded".to_owned()
                    } else {
                        kept.join(", ")
                    }
                ),
            )
        }
        Some(state) => Check::new("cache", Level::Ok, format!("last GC {:?}", state.status)),
        None => Check::new("cache", Level::Ok, "no GC recorded yet"),
    }
}

#[cfg(all(feature = "comms", any(unix, windows)))]
fn check_daemon() -> Check {
    use basemind::comms::singleton;
    match singleton::resolve_paths() {
        Ok(paths) if singleton::probe_alive(&paths.socket_path) => Check::new(
            "daemon",
            Level::Ok,
            format!("running ({})", paths.socket_path.display()),
        ),
        Ok(_) => Check::new(
            "daemon",
            Level::Ok,
            "not running (starts on demand via `basemind serve`)",
        ),
        Err(e) => Check::new("daemon", Level::Warn, format!("cannot resolve the comms dir: {e}")),
    }
}

#[cfg(not(all(feature = "comms", any(unix, windows))))]
fn check_daemon() -> Check {
    Check::new(
        "daemon",
        Level::Warn,
        "built without the `comms` feature; `serve` is unavailable",
    )
}
