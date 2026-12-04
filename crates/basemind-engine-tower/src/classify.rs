//! The retrieval failure a service error is.

use basemind_engine::scan_retrieval::RetrievalError;

/// The error type a service's own error converts into.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The [`RetrievalError`] a failure of the `what` service (`"embedding"`, `"rerank"`) is.
///
/// Every failure is a [`RetrievalError::Embed`], the variant a later call can clear
/// ([`RetrievalError::retryable`]); a timeout or a shed call says so in its message, so a log tells
/// the causes apart.
pub(crate) fn classify(what: &str, error: BoxError) -> RetrievalError {
    if error.is::<tower::timeout::error::Elapsed>() {
        return RetrievalError::Embed(format!("the {what} service timed out").into());
    }
    if error.is::<tower::load_shed::error::Overloaded>() {
        return RetrievalError::Embed(format!("the {what} service is overloaded").into());
    }
    RetrievalError::Embed(format!("the {what} service failed: {error}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_failure_is_a_retryable_embed_error_naming_the_cause() {
        let error = classify("rerank", "model gone".into());
        assert!(matches!(error, RetrievalError::Embed(_)), "{error}");
        assert!(error.retryable());
        assert!(
            error.to_string().contains("the rerank service failed: model gone"),
            "{error}"
        );
    }
}
