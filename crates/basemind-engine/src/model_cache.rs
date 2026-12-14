//! Whether a Hugging Face model is already in the local cache, so an offline policy
//! ([`ModelPolicy::offline`]) refuses a missing one with an error that names it, without a
//! network connection, instead of leaving the download to the model client's environment switch.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::engine::ModelPolicy;
use crate::models::{ModelEntry, ModelError, ModelKind};

/// The `models prefetch` flags that fetch `entry`.
fn prefetch_flag(entry: &ModelEntry) -> String {
    match entry.kind {
        ModelKind::Embedding => format!("--embedding {}", entry.name),
        ModelKind::Reranker => format!("--reranker {}", entry.name),
        ModelKind::Tokenizer => "--tokenizer".to_string(),
        ModelKind::Ocr => format!("--ocr {}", entry.name),
    }
}

/// The refusal for `entry`, naming it, its repository, the cache searched and the prefetch command.
pub(crate) fn offline_error(policy: &ModelPolicy, entry: &ModelEntry) -> ModelError {
    ModelError::Offline {
        kind: crate::models::kind_label(entry.kind),
        name: entry.name.clone(),
        repo: entry.repo.clone(),
        cache: hub_dir(policy.cache_dir.as_deref()).display().to_string(),
        flag: prefetch_flag(entry),
    }
}

/// Refuse a Hugging Face model of `kind` named `name` that is not in the cache, when `policy` is
/// offline. The check reads the cache directory only: it makes no network connection, so a
/// download never starts. A model already cached, an online policy and a preset this build does not
/// list all pass; the loader then reports the unknown preset itself.
///
/// # Errors
///
/// [`ModelError::Offline`], naming the model, its repository, the cache and the prefetch command.
pub fn require_cached(policy: &ModelPolicy, kind: ModelKind, name: &str) -> Result<(), ModelError> {
    if !policy.offline {
        return Ok(());
    }
    let Some(entry) = crate::models::list()
        .into_iter()
        .find(|entry| entry.kind == kind && entry.name == name)
    else {
        return Ok(());
    };
    if is_cached(&hub_dir(policy.cache_dir.as_deref()), &entry.repo) {
        return Ok(());
    }
    Err(offline_error(policy, &entry))
}

/// The Hugging Face hub cache directory: `explicit` when set, else the client's own resolution.
pub fn hub_dir(explicit: Option<&Path>) -> PathBuf {
    hub_dir_from(explicit, |name| std::env::var_os(name))
}

/// [`hub_dir`] reading the environment through `lookup`: `HF_HUB_CACHE`, `HUGGINGFACE_HUB_CACHE`,
/// `HF_HOME/hub`, `XDG_CACHE_HOME/huggingface/hub`, then `~/.cache/huggingface/hub`.
fn hub_dir_from(explicit: Option<&Path>, lookup: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("HF_HUB_CACHE")
        .or_else(|| set("HUGGINGFACE_HUB_CACHE"))
        .or_else(|| set("HF_HOME").map(|home| home.join("hub")))
        .or_else(|| set("XDG_CACHE_HOME").map(|cache| cache.join("huggingface").join("hub")))
        .or_else(|| {
            set("HOME")
                .or_else(|| set("USERPROFILE"))
                .map(|home| home.join(".cache").join("huggingface").join("hub"))
        })
        .unwrap_or_else(|| PathBuf::from(".cache").join("huggingface").join("hub"))
}

/// Whether `hub` holds a snapshot of `repo` with at least one file.
fn is_cached(hub: &Path, repo: &str) -> bool {
    let snapshots = hub
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots");
    std::fs::read_dir(snapshots)
        .into_iter()
        .flatten()
        .flatten()
        .any(|revision| std::fs::read_dir(revision.path()).is_ok_and(|mut files| files.next().is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "intelligence")]
    use crate::models::list;

    fn policy(offline: bool, cache: &Path) -> ModelPolicy {
        ModelPolicy {
            offline,
            cache_dir: Some(cache.to_path_buf()),
        }
    }

    fn entry(kind: ModelKind, name: &str, repo: &str) -> ModelEntry {
        ModelEntry {
            kind,
            name: name.to_string(),
            repo: repo.to_string(),
            description: String::new(),
        }
    }

    fn snapshot(hub: &Path, repo: &str, file: &str) {
        let dir = hub
            .join(format!("models--{}", repo.replace('/', "--")))
            .join("snapshots")
            .join("rev");
        std::fs::create_dir_all(&dir).expect("snapshot dir");
        std::fs::write(dir.join(file), b"weights").expect("snapshot file");
    }

    #[test]
    fn the_hub_cache_follows_the_clients_precedence() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        let explicit = Path::new("/explicit");
        assert_eq!(
            hub_dir_from(Some(explicit), vars(&[("HF_HUB_CACHE", "/hub")])),
            explicit
        );
        assert_eq!(
            hub_dir_from(None, vars(&[("HF_HUB_CACHE", "/hub"), ("HF_HOME", "/home")])),
            Path::new("/hub")
        );
        assert_eq!(hub_dir_from(None, vars(&[("HF_HOME", "/hf")])), Path::new("/hf/hub"));
        assert_eq!(
            hub_dir_from(None, vars(&[("XDG_CACHE_HOME", "/xdg")])),
            Path::new("/xdg/huggingface/hub")
        );
        assert_eq!(
            hub_dir_from(None, vars(&[("HOME", "/u")])),
            Path::new("/u/.cache/huggingface/hub")
        );
        assert_eq!(
            hub_dir_from(None, vars(&[("HF_HUB_CACHE", "")])),
            Path::new(".cache/huggingface/hub"),
            "blank counts as unset"
        );
    }

    #[test]
    fn a_snapshot_with_a_file_counts_as_cached_and_an_empty_one_does_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!is_cached(dir.path(), "org/repo"), "no directory");
        std::fs::create_dir_all(dir.path().join("models--org--repo/snapshots/rev")).expect("empty snapshot");
        assert!(!is_cached(dir.path(), "org/repo"), "an empty snapshot");
        snapshot(dir.path(), "org/repo", "model.onnx");
        assert!(is_cached(dir.path(), "org/repo"));
        assert!(!is_cached(dir.path(), "org/other"));
    }

    #[cfg(feature = "intelligence")]
    #[test]
    fn offline_refuses_an_uncached_embedding_naming_the_model_and_the_prefetch_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let preset = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Embedding)
            .expect("a preset");

        let error = require_cached(&policy(true, dir.path()), ModelKind::Embedding, &preset.name)
            .expect_err("empty cache, offline")
            .to_string();

        assert!(error.contains(&preset.name), "{error}");
        assert!(error.contains(&preset.repo), "{error}");
        assert!(error.contains(&dir.path().display().to_string()), "{error}");
        assert!(
            error.contains(&format!("basemind models prefetch --embedding {}", preset.name)),
            "{error}"
        );
    }

    #[cfg(feature = "intelligence")]
    #[test]
    fn offline_accepts_a_cached_model_and_online_never_looks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let preset = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Embedding)
            .expect("a preset");

        assert!(require_cached(&policy(false, dir.path()), ModelKind::Embedding, &preset.name).is_ok());
        snapshot(dir.path(), &preset.repo, "model.onnx");
        assert!(require_cached(&policy(true, dir.path()), ModelKind::Embedding, &preset.name).is_ok());
    }

    #[test]
    fn offline_lets_an_unlisted_preset_through_to_the_loader() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(require_cached(&policy(true, dir.path()), ModelKind::Embedding, "no-such-preset").is_ok());
    }

    #[test]
    fn the_prefetch_flag_matches_the_model_kind() {
        assert_eq!(prefetch_flag(&entry(ModelKind::Reranker, "r", "o/r")), "--reranker r");
        assert_eq!(prefetch_flag(&entry(ModelKind::Tokenizer, "t", "o/t")), "--tokenizer");
        assert_eq!(prefetch_flag(&entry(ModelKind::Ocr, "eng", "o/e")), "--ocr eng");
    }
}
