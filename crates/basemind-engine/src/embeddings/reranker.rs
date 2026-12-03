//! The reranking seam: a [`Reranker`] scores candidate texts against a query, best first. The
//! engine's searches take one instead of calling xberg, so a host can supply another model, a
//! remote one, or none. No signature here names an xberg type.

use crate::scan_retrieval::RetrievalError;

/// Scores `docs` against `query` for a search's rerank stage.
pub trait Reranker: Send + Sync + std::fmt::Debug {
    /// `(index into docs, score)` for at most `top` of `docs`, best first. An index outside `docs`
    /// is a failure of the reranker, which the search reports as its rerank lane being unavailable.
    fn rerank(&self, query: &str, docs: &[&str], top: usize) -> Result<Vec<(usize, f32)>, RetrievalError>;
}

/// Skips the rerank stage: the search keeps its fused order and reports the stage as skipped.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReranker;

impl Reranker for NoReranker {
    fn rerank(&self, _query: &str, _docs: &[&str], _top: usize) -> Result<Vec<(usize, f32)>, RetrievalError> {
        Err(RetrievalError::ModelUnavailable(
            "the rerank stage was skipped: no reranker is configured".to_string(),
        ))
    }
}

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
    fn rerank(&self, query: &str, docs: &[&str], top: usize) -> Result<Vec<(usize, f32)>, RetrievalError> {
        if xberg::get_reranker_preset(&self.preset).is_none() {
            return Err(RetrievalError::ModelUnavailable(format!(
                "unknown reranker preset {:?}",
                self.preset
            )));
        }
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
            xberg::rerank(query.to_string(), documents, &config).map_err(anyhow::Error::from)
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
    fn no_reranker_reports_the_stage_as_skipped() {
        let error = NoReranker.rerank("query", &["a", "b"], 2).unwrap_err();
        assert!(error.to_string().contains("skipped"), "{error}");
    }

    #[test]
    fn an_unknown_preset_fails_before_any_model_loads() {
        let error = XbergReranker::new("no-such-reranker", None)
            .rerank("query", &["a"], 1)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "model unavailable: unknown reranker preset \"no-such-reranker\""
        );
    }
}
