//! A host-built [`Retrieval`]: a custom embedder is held without a `'static` borrow, and the scan
//! stamps the vectors it writes with the id that embedder reports.

use std::sync::Arc;

use super::{Embedder, EmbedderSpec, Retrieval, RetrievalError};
use crate::scanner_filter::Filters;

struct Fixed;

impl Embedder for Fixed {
    fn dim(&self, _spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Ok(3)
    }

    fn model_id(&self, spec: &EmbedderSpec<'_>) -> String {
        format!("remote/{}", spec.preset)
    }

    fn embed_batch(&self, _spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0]).collect())
    }
}

fn config_with_preset(preset: &str) -> crate::config::Config {
    let mut config = crate::config::default_for_root(std::path::Path::new("."));
    config.documents.embedding_preset = preset.to_string();
    config
}

#[test]
fn a_custom_embedder_names_the_model_the_scan_stamps() {
    let config = config_with_preset("my-model");
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed));

    let filters = Filters::build(&config, Vec::new(), retrieval).expect("filters");

    assert_eq!(filters.model_key, "remote/my-model");
}

#[test]
fn switching_the_embedder_switches_the_stamped_model() {
    let config = config_with_preset("my-model");

    let none = Filters::build(&config, Vec::new(), Retrieval::none()).expect("filters");
    let custom = Filters::build(&config, Vec::new(), Retrieval::none().embedder(Arc::new(Fixed))).expect("filters");

    assert_eq!(none.model_key, "my-model");
    assert_ne!(none.model_key, custom.model_key);
}

#[test]
fn a_retrieval_clone_shares_its_embedder() {
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed));
    let clone = retrieval.clone();

    assert!(Arc::ptr_eq(&retrieval.embedder, &clone.embedder));
}
