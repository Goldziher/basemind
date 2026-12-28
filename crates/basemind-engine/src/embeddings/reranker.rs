//! The xberg cross-encoder behind [`Reranker`](crate::rerank_seam::Reranker): the in-core
//! implementation the seam falls back to, compiled only with the `intelligence` tier.

use crate::rerank_seam::{RerankControl, Reranker};
use crate::scan_retrieval::RetrievalError;

/// The cross-encoder preset of xberg, on the residency books like a request's embedding: in flight
/// it holds the engines, and one that ran stays resident until the idle release. A reranker that
/// failed to load is not tried again for a while, so an offline machine does not retry the
/// download on every search.
#[derive(Debug, Clone)]
pub struct XbergReranker {
    preset: String,
    acceleration: Option<xberg::AccelerationConfig>,
}

impl XbergReranker {
    /// A reranker running xberg's `preset` with `acceleration` (`None` takes xberg's platform default).
    #[must_use]
    pub fn new(preset: impl Into<String>, acceleration: Option<xberg::AccelerationConfig>) -> Self {
        Self {
            preset: preset.into(),
            acceleration,
        }
    }
}

impl Reranker for XbergReranker {
    fn rerank(
        &self,
        query: &str,
        docs: &[&str],
        top: usize,
        control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        control.check()?;
        if xberg::get_reranker_preset(&self.preset).is_none() {
            return Err(RetrievalError::ModelUnavailable(format!(
                "unknown reranker preset {:?}",
                self.preset
            )));
        }
        crate::model_cache::require_cached(
            &crate::config::engine::model_policy(),
            crate::models::ModelKind::Reranker,
            &self.preset,
        )
        .map_err(|error| RetrievalError::ModelUnavailable(error.to_string()))?;
        let config = xberg::core::config::RerankerConfig {
            model: xberg::core::config::RerankerModelType::Preset {
                name: self.preset.clone(),
            },
            top_k: Some(top),
            acceleration: self.acceleration.clone(),
            cache_dir: crate::config::engine::model_cache_dir(),
            ..Default::default()
        };
        let documents: Vec<String> = docs.iter().map(|doc| (*doc).to_string()).collect();
        super::rerank_tracked(&self.preset, || {
            xberg::rerank(query.to_string(), &documents, &config).map_err(anyhow::Error::from)
        })
        .map(|scored| scored.into_iter().map(|result| (result.index, result.score)).collect())
        .map_err(|error| {
            RetrievalError::Embed(format!("the reranker failed: {}", RetrievalError::boxed(&error)).into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_call_stops_before_any_model_loads() {
        let cancelled = || true;
        let error = XbergReranker::new("no-such-reranker", None)
            .rerank("query", &["a"], 1, &RerankControl::new(&cancelled))
            .unwrap_err();
        assert!(matches!(error, RetrievalError::Cancelled), "{error}");
    }

    #[test]
    fn an_unknown_preset_fails_before_any_model_loads() {
        let error = XbergReranker::new("no-such-reranker", None)
            .rerank("query", &["a"], 1, &RerankControl::none())
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "model unavailable: unknown reranker preset \"no-such-reranker\""
        );
    }
}
