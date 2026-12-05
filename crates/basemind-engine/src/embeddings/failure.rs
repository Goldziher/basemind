//! The class of an embedding failure, for the retrieval seams.

use crate::scan_retrieval::RetrievalError;

/// `error` as a retrieval failure: a model that could not be loaded is unavailable (retrying the same
/// call does not help), anything else is one embedding call that failed (it can succeed later).
pub fn embed_failure(error: &anyhow::Error) -> RetrievalError {
    if super::load_failure::is_load_failure(error) {
        RetrievalError::ModelUnavailable(format!("{error:#}"))
    } else {
        RetrievalError::Embed(RetrievalError::boxed(error))
    }
}

/// The vector length of `preset`, or [`RetrievalError::ModelUnavailable`] when no such preset exists
/// (a configuration error that retrying cannot clear). Checked before a model is loaded, so the load
/// failures that follow are the model's own.
pub fn known_preset_dimension(preset: &str) -> Result<u16, RetrievalError> {
    super::preset_dimension(preset).map_err(|error| RetrievalError::ModelUnavailable(format!("{error:#}")))
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    /// A missing model and an embed timeout are told apart by variant and retry flag, with no
    /// string matching by the caller.
    #[test]
    fn a_missing_model_is_not_retryable_and_an_embed_timeout_is() {
        let missing = embed_failure(&crate::embeddings::load_failure_for_test(
            "Hugging Face offline mode is enabled and 'bge-base-en-v1.5/model.onnx' is not available in the local cache",
        ));
        assert!(matches!(missing, RetrievalError::ModelUnavailable(_)), "{missing:?}");
        assert!(!missing.retryable());

        let timeout = embed_failure(&anyhow!("embed: the model call timed out"));
        assert!(matches!(timeout, RetrievalError::Embed(_)), "{timeout:?}");
        assert!(timeout.retryable());
    }

    #[test]
    fn an_unknown_preset_is_unavailable_and_a_known_one_has_its_dimension() {
        let unknown = known_preset_dimension("no-such-preset").unwrap_err();
        assert!(matches!(unknown, RetrievalError::ModelUnavailable(_)), "{unknown:?}");
        assert!(!unknown.retryable());
        assert!(known_preset_dimension("fast").is_ok_and(|dim| dim > 0));
    }

    #[test]
    fn the_whole_cause_chain_survives_in_the_message() {
        let error = anyhow!("disk full").context("embed batch");
        assert_eq!(
            embed_failure(&error).to_string(),
            "embedding failed: embed batch: disk full"
        );
    }

    #[test]
    fn only_embedding_and_cancellation_are_retryable() {
        let cause = || -> Box<dyn std::error::Error + Send + Sync> { "cause".into() };
        assert!(!RetrievalError::ModelUnavailable("offline".to_string()).retryable());
        assert!(!RetrievalError::ModelLoad(cause()).retryable());
        assert!(!RetrievalError::Store(cause()).retryable());
        assert!(RetrievalError::Embed(cause()).retryable());
        assert!(RetrievalError::Cancelled.retryable());
    }
}
