//! The tree-sitter-language-pack grammar cache: where it lives, the one-shot bootstrap of the
//! override languages, extra preloads, and cache listing and cleaning.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::lang::{LangError, LangId, OVERRIDE_LANGUAGES};

/// Whether grammars may not be downloaded ([`crate::config::engine::GrammarPolicy::offline`]).
pub fn grammars_offline() -> bool {
    crate::config::engine::with(|config| config.grammars.offline)
}

/// Why the grammars `missing` were not downloaded into the grammar cache `cache_dir`: offline mode is on.
fn offline_refusal(missing: &[&str], cache_dir: Option<&std::path::Path>) -> String {
    let cache_dir = cache_dir.map_or_else(|| "the grammar cache".to_string(), |dir| dir.display().to_string());
    format!(
        "offline mode: missing grammars {missing:?} and BASEMIND_OFFLINE or BASEMIND_GRAMMAR_OFFLINE is \
         set; copy a grammar cache that holds them into {cache_dir}"
    )
}

/// Refuse to let the language pack download the grammar `lang` while offline mode is on: it fetches
/// a grammar it does not have on first use, so [`crate::lang::language`] asks here first.
pub(crate) fn refuse_offline_download(lang: &str) -> Result<(), LangError> {
    offline_gate(
        grammars_offline(),
        || pack().has_parser(lang),
        || offline_refusal(&[lang], grammar_cache_dir().as_deref()),
    )
    .map_err(LangError::Download)?;
    if !grammars_offline() && !pack().has_parser(lang) {
        crate::grammar_pins::enforce_bundle_pin()?;
    }
    Ok(())
}

/// `refusal` when `offline` and the grammar is not `installed`; `installed` is asked only offline.
fn offline_gate(
    offline: bool,
    installed: impl FnOnce() -> bool,
    refusal: impl FnOnce() -> String,
) -> Result<(), String> {
    if offline && !installed() {
        Err(refusal())
    } else {
        Ok(())
    }
}

/// The process's language pack, built once on its grammar cache: the configured
/// [`crate::config::engine::GrammarPolicy::cache_dir`], else
/// [`crate::data_root::DataRoot::grammars_dir`]. Every entry into the pack that can load or
/// download a grammar goes through it.
pub(crate) fn pack() -> &'static tree_sitter_language_pack::Pack {
    static PACK: OnceLock<tree_sitter_language_pack::Pack> = OnceLock::new();
    PACK.get_or_init(|| {
        let dir = crate::config::engine::with(|config| {
            config
                .grammars
                .cache_dir
                .clone()
                .unwrap_or_else(|| config.data_root.grammars_dir())
        });
        let config = tree_sitter_language_pack::PackConfig {
            cache_dir: Some(dir.clone()),
            ..Default::default()
        };
        tree_sitter_language_pack::Pack::with_config(config).unwrap_or_else(|error| {
            tracing::warn!(dir = %dir.display(), %error, "grammar cache directory not applied");
            tree_sitter_language_pack::Pack::new()
        })
    })
}

/// Build the language pack on this process's grammar cache before its first use.
pub(crate) fn configure_grammar_dir() {
    let _ = pack();
}

/// How long one grammar may be retried while a concurrent download or load of it settles.
const ACQUIRE_DEADLINE: Duration = Duration::from_secs(120);
/// First pause between two attempts; it doubles up to [`ACQUIRE_MAX_BACKOFF`].
const ACQUIRE_INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const ACQUIRE_MAX_BACKOFF: Duration = Duration::from_secs(2);
/// After a grammar exhausted [`ACQUIRE_DEADLINE`], later requests for it fail at once for this long, so
/// an unreachable download host costs one deadline per grammar and not one per file.
const ACQUIRE_GIVE_UP_MEMORY: Duration = Duration::from_secs(60);

/// Grammars that exhausted [`ACQUIRE_DEADLINE`], and when.
static GAVE_UP: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);

/// Whether the pack failed `error` for a reason another process's download may resolve: a held or
/// timed-out cache lock, a library still being written, a failed or interrupted fetch. An unknown
/// grammar, a bad configuration or a checksum mismatch will not change on retry.
fn is_transient(error: &tree_sitter_language_pack::Error) -> bool {
    use tree_sitter_language_pack::Error as PackError;
    matches!(
        error,
        PackError::Download { .. }
            | PackError::CacheLock(_)
            | PackError::AcquisitionTimeout { .. }
            | PackError::Io(_)
            | PackError::DynamicLoad(_)
            | PackError::NullLanguagePointer(_)
            | PackError::CacheMiss(_)
    )
}

/// Run `attempt` until it succeeds, fails with an error `transient` rejects, or `deadline` passes,
/// pausing `pause` (doubling, capped at `max_pause`) between tries through `sleep`.
fn retry_transient<T, E>(
    deadline: Duration,
    mut pause: Duration,
    max_pause: Duration,
    mut sleep: impl FnMut(Duration),
    transient: impl Fn(&E) -> bool,
    mut attempt: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut waited = Duration::ZERO;
    loop {
        match attempt() {
            Err(error) if transient(&error) && waited < deadline => {
                let step = pause.min(deadline - waited);
                sleep(step);
                waited += step;
                pause = (pause * 2).min(max_pause);
            }
            outcome => return outcome,
        }
    }
}

/// The tree-sitter language for `lang`, loading or downloading its grammar on first use.
///
/// Another process (a parallel scan, a daemon, a test binary) may be downloading the same grammar
/// into the shared cache; the pack's cross-process lock makes this one wait, but the wait can end in
/// a transient failure (a lock or fetch timeout, a library not yet visible). Such a failure is
/// retried for [`ACQUIRE_DEADLINE`] instead of surfacing, since the caller would otherwise drop the
/// file from the index. A grammar that stays unavailable is remembered for [`ACQUIRE_GIVE_UP_MEMORY`].
pub(crate) fn acquire_language(lang: &str) -> Result<tree_sitter::Language, LangError> {
    let remembered = GAVE_UP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(lang)
        .is_some_and(|at| at.elapsed() < ACQUIRE_GIVE_UP_MEMORY);
    if remembered {
        return Err(LangError::Download(format!(
            "grammar {lang} is unavailable: another process is still downloading it or the download failed"
        )));
    }
    let outcome = retry_transient(
        ACQUIRE_DEADLINE,
        ACQUIRE_INITIAL_BACKOFF,
        ACQUIRE_MAX_BACKOFF,
        std::thread::sleep,
        is_transient,
        || pack().language(lang),
    );
    outcome.map_err(|error| {
        if is_transient(&error) {
            GAVE_UP
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(lang.to_string(), Instant::now());
        }
        LangError::Pack(format!("{error}"))
    })
}

/// Result of the one-shot grammar bootstrap.
#[derive(Debug, Clone)]
pub struct BootstrapSummary {
    /// Languages that were already on disk before this run.
    pub already_cached: Vec<String>,
    /// Languages we just downloaded.
    pub downloaded: Vec<String>,
    /// tslp cache directory (where grammar `.so/.dylib`s live).
    pub cache_dir: Option<PathBuf>,
}

impl BootstrapSummary {
    pub fn did_download(&self) -> bool {
        !self.downloaded.is_empty()
    }
}

/// OnceLock holding the bootstrap outcome. `Arc` so callers can inspect without re-running.
static GRAMMAR_BOOTSTRAP: OnceLock<Result<Arc<BootstrapSummary>, Arc<LangError>>> = OnceLock::new();

/// Ensure all `OVERRIDE_LANGUAGES` grammars are present in the tslp cache, downloading any
/// missing ones. Idempotent across the process — runs at most once.
///
/// Only the override-supported set is pre-warmed; dynamic-path languages are pulled on first
/// use of a file with that extension. Keeps cold-start small while still guaranteeing the
/// common cases parse instantly.
///
/// Uses tslp's `prefetch` (1.12.0+): one pass that downloads + loads the missing grammars and
/// probes real on-disk loadability. This replaces the old `DownloadManager::ensure_languages`
/// workaround for the pre-1.12 `download()` bug, where in-memory registry membership
/// short-circuited the actual download (returned Ok with no disk side-effect).
pub fn ensure_grammars() -> Result<Arc<BootstrapSummary>, Arc<LangError>> {
    configure_grammar_dir();
    GRAMMAR_BOOTSTRAP
        .get_or_init(|| {
            let cache_dir_str = pack()
                .cache_dir()
                .map_err(|e| Arc::new(LangError::Pack(format!("resolve cache dir: {e}"))))?;
            let cache_dir = PathBuf::from(&cache_dir_str);

            let installed = pack().downloaded_languages();
            let mut already_cached: Vec<String> = Vec::new();
            let mut missing: Vec<&'static str> = Vec::new();
            for &name in OVERRIDE_LANGUAGES {
                if installed.iter().any(|n| n == name) {
                    already_cached.push(name.to_string());
                } else {
                    missing.push(name);
                }
            }
            if !missing.is_empty() {
                if grammars_offline() {
                    return Err(Arc::new(LangError::Download(offline_refusal(
                        &missing,
                        Some(cache_dir.as_path()),
                    ))));
                }
                crate::grammar_pins::enforce_bundle_pin().map_err(Arc::new)?;
                pack()
                    .prefetch(missing.iter().map(|name| (*name).to_string()).collect())
                    .map_err(|e| Arc::new(LangError::Download(format!("{e}"))))?;
            }
            Ok(Arc::new(BootstrapSummary {
                already_cached,
                downloaded: missing.into_iter().map(str::to_string).collect(),
                cache_dir: Some(cache_dir),
            }))
        })
        .clone()
}

/// Fetch `names` (configured via `[languages.<name>] preload = true`) that are not yet in the tslp
/// cache. The shipped `OVERRIDE_LANGUAGES` are [`ensure_grammars`]'s job and are skipped here.
/// Returns the names that were downloaded.
pub fn ensure_extra_grammars(names: &[LangId]) -> Result<Vec<String>, LangError> {
    configure_grammar_dir();
    let installed = pack().downloaded_languages();
    let mut missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !OVERRIDE_LANGUAGES.contains(n) && !installed.iter().any(|i| i == n))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if grammars_offline() {
        return Err(LangError::Download(offline_refusal(
            &missing,
            grammar_cache_dir().as_deref(),
        )));
    }
    crate::grammar_pins::enforce_bundle_pin()?;
    pack()
        .prefetch(missing.iter().map(|name| (*name).to_string()).collect())
        .map_err(|e| LangError::Download(format!("{e}")))?;
    Ok(missing.into_iter().map(str::to_string).collect())
}

/// Languages currently downloaded in the tslp cache (does not hit the network).
pub fn downloaded_languages() -> Vec<String> {
    configure_grammar_dir();
    pack().downloaded_languages()
}

/// Path to the tslp cache directory, if it can be resolved.
pub fn grammar_cache_dir() -> Option<PathBuf> {
    configure_grammar_dir();
    pack().cache_dir().ok().map(PathBuf::from)
}

/// Clear the tslp grammar cache. Forces re-download on next use.
pub fn clean_grammar_cache() -> Result<(), LangError> {
    configure_grammar_dir();
    pack().clean_cache().map_err(|e| LangError::Pack(format!("{e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offline_refusal_names_the_missing_grammars_both_switches_and_the_cache() {
        let expected = |cache: &str| {
            format!(
                "offline mode: missing grammars [\"rust\", \"python\"] and BASEMIND_OFFLINE or \
                 BASEMIND_GRAMMAR_OFFLINE is set; copy a grammar cache that holds them into {cache}"
            )
        };
        let dir = std::path::Path::new("grammars");
        assert_eq!(offline_refusal(&["rust", "python"], Some(dir)), expected("grammars"));
        assert_eq!(
            offline_refusal(&["rust", "python"], None),
            expected("the grammar cache")
        );
    }

    #[test]
    fn offline_a_grammar_that_is_not_installed_is_refused_and_online_nothing_is_asked() {
        let refusal = || "refused".to_string();
        assert_eq!(offline_gate(true, || false, refusal), Err("refused".to_string()));
        assert_eq!(offline_gate(true, || true, refusal), Ok(()));
        assert_eq!(
            offline_gate(false, || panic!("online, the cache is not probed"), refusal),
            Ok(())
        );
    }

    #[test]
    fn a_transient_failure_is_retried_until_it_clears_and_the_pauses_double_to_the_cap() {
        let mut pauses = Vec::new();
        let mut calls = 0;
        let outcome = retry_transient(
            Duration::from_secs(60),
            Duration::from_millis(100),
            Duration::from_millis(300),
            |pause| pauses.push(pause),
            |error: &&str| *error == "busy",
            || {
                calls += 1;
                if calls < 5 { Err("busy") } else { Ok(calls) }
            },
        );
        assert_eq!(outcome, Ok(5));
        let ms = |n| Duration::from_millis(n);
        assert_eq!(pauses, vec![ms(100), ms(200), ms(300), ms(300)]);
    }

    #[test]
    fn a_permanent_failure_is_not_retried() {
        let mut calls = 0;
        let outcome: Result<(), &str> = retry_transient(
            Duration::from_secs(60),
            Duration::from_millis(1),
            Duration::from_millis(1),
            |_| panic!("a permanent failure must not wait"),
            |error: &&str| *error == "busy",
            || {
                calls += 1;
                Err("unknown")
            },
        );
        assert_eq!((outcome, calls), (Err("unknown"), 1));
    }

    #[test]
    fn a_transient_failure_that_never_clears_stops_at_the_deadline() {
        let mut slept = Duration::ZERO;
        let outcome: Result<(), &str> = retry_transient(
            Duration::from_millis(450),
            Duration::from_millis(100),
            Duration::from_millis(200),
            |pause| slept += pause,
            |_| true,
            || Err("busy"),
        );
        assert_eq!((outcome, slept), (Err("busy"), Duration::from_millis(450)));
    }

    #[test]
    fn only_failures_another_process_can_resolve_are_transient() {
        use tree_sitter_language_pack::Error as PackError;
        assert!(is_transient(&PackError::download("timed out")));
        assert!(is_transient(&PackError::CacheLock("held".into())));
        assert!(is_transient(&PackError::DynamicLoad("truncated".into())));
        assert!(!is_transient(&PackError::LanguageNotFound("nope".into())));
        assert!(!is_transient(&PackError::Config("bad".into())));
    }
}
