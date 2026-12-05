//! A model that could not be loaded (offline, a failed download, no ONNX runtime) is not tried
//! again by every call for a while: each attempt can take as long as the download timeout.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;

/// A model that could not be loaded. It is raised where the failure is first recognised, so
/// [`super::embed_failure`] tells it from one input failing by type, not by its text. It
/// displays as the whole cause chain of the failure it stands for.
#[derive(Debug)]
pub(crate) struct LoadFailure(pub(super) String);

impl std::fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoadFailure {}

/// Whether `error` is a model that could not be loaded, as raised by [`Memo::recent`] or
/// [`Memo::remember`].
pub(crate) fn is_load_failure(error: &anyhow::Error) -> bool {
    error.downcast_ref::<LoadFailure>().is_some()
}

/// How long a load failure is answered from memory before the model is tried again.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(60);

/// The last load failure of one kind of model: its name, when, and why.
pub(super) struct Memo(Mutex<Option<(String, Instant, String)>>);

/// The embedding model's.
static EMBEDDER: Memo = Memo(Mutex::new(None));

/// The cross-encoder reranker's, kept apart so neither model's failure holds back the other.
#[cfg(any(feature = "documents", feature = "code-search"))]
pub(super) static RERANKER: Memo = Memo(Mutex::new(None));

/// The remembered failure of the embedding `model`, while it is recent.
pub(super) fn recent(model: &str) -> Result<()> {
    EMBEDDER.recent(model)
}

/// [`Memo::remember`] for the embedding model.
pub(super) fn remember<T>(model: &str, result: Result<T>) -> Result<T> {
    EMBEDDER.remember(model, result)
}

impl Memo {
    /// A memo that remembers nothing.
    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// The remembered failure of `model`, while it is recent.
    pub(super) fn recent(&self, model: &str) -> Result<()> {
        let failed = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match failed.as_ref() {
            Some((name, at, reason)) if name == model && at.elapsed() < RETRY_AFTER => {
                Err(anyhow::Error::new(LoadFailure(format!(
                    "{reason} (a load failure less than {} s ago; not retried yet)",
                    RETRY_AFTER.as_secs()
                ))))
            }
            _ => Ok(()),
        }
    }

    /// Pass `result` through, remembering it when it failed to load `model`, forgetting any
    /// earlier failure when it succeeded.
    pub(super) fn remember<T>(&self, model: &str, result: Result<T>) -> Result<T> {
        let mut failed = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(value) => {
                *failed = None;
                Ok(value)
            }
            Err(error) if looks_like_load_failure(&format!("{error:#}")) => {
                let reason = format!("{error:#}");
                *failed = Some((model.to_string(), Instant::now(), reason.clone()));
                Err(anyhow::Error::new(LoadFailure(reason)))
            }
            Err(error) => Err(error),
        }
    }
}

/// Whether an embedding error is the model failing to load rather than one input failing.
pub(super) fn looks_like_load_failure(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "download",
        "huggingface",
        "onnx",
        "missing dependency",
        "no such file",
        "network",
        "connect",
        "offline mode",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}
