use std::sync::Arc;

use super::{ComponentEmbedder, WorkspaceEmbedder};
use crate::embed_seam::Embedder;
use crate::scan_retrieval::RetrievalError;

/// A component that answers every text with a vector of `dim` ones and keeps what it was asked, so a
/// test reads the batch the engine sent.
struct FakeComponent {
    dim: usize,
    seen: std::sync::Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeComponent {
    fn new(dim: usize) -> Arc<Self> {
        Arc::new(Self {
            dim,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<(String, Vec<String>)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Embedder for FakeComponent {
    fn embed_batch(&self, model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        self.seen.lock().unwrap().push((
            model.to_string(),
            texts.iter().map(|text| (*text).to_string()).collect(),
        ));
        Ok(texts.iter().map(|_| vec![1.0; self.dim]).collect())
    }
}

fn component(preset: &str) -> (Arc<FakeComponent>, WorkspaceEmbedder) {
    let dim = usize::from(crate::embed_presets::preset_dimension(preset).expect("the preset exists"));
    let fake = FakeComponent::new(dim);
    let embedder = WorkspaceEmbedder::Component(
        ComponentEmbedder::new(fake.clone() as Arc<dyn Embedder>, preset).expect("the preset exists"),
    );
    (fake, embedder)
}

#[test]
fn a_component_embedder_takes_its_dimension_from_the_preset_table() {
    let declared = crate::embed_presets::preset_dimension("fast").expect("the fast preset exists");
    let (fake, embedder) = component("fast");
    assert_eq!(embedder.dim(), declared);
    assert_eq!(embedder.model(), "fast");
    let vector = embedder.embed("a note").expect("the component answers");
    assert_eq!(vector, vec![1.0; usize::from(declared)]);
    assert_eq!(fake.asked(), vec![("fast".to_string(), vec!["a note".to_string()])]);
}

#[test]
fn a_query_carries_the_presets_prefix_exactly_once() {
    let prefix = crate::embed_presets::query_prefix("fast");
    let (fake, embedder) = component("fast");
    embedder.embed_query("rivers").expect("the component answers");
    let asked = fake.asked();
    let sent = &asked[0].1[0];
    match prefix {
        Some(prefix) => assert_eq!(sent, &format!("{prefix}rivers")),
        None => assert_eq!(sent, "rivers"),
    }
}

#[test]
fn a_passage_is_embedded_without_a_query_prefix() {
    let (fake, embedder) = component("fast");
    embedder.embed("rivers").expect("the component answers");
    assert_eq!(fake.asked()[0].1, vec!["rivers".to_string()]);
}

#[test]
fn an_empty_text_and_an_empty_slot_in_a_batch_are_refused_before_the_component() {
    let (fake, embedder) = component("fast");
    let empty = embedder.embed("").unwrap_err();
    assert!(matches!(empty, RetrievalError::InvalidInput(_)), "{empty:?}");
    let batch = embedder.embed_batch(&["a", ""]).unwrap_err();
    assert!(matches!(batch, RetrievalError::InvalidInput(_)), "{batch:?}");
    assert!(fake.asked().is_empty(), "the component is never asked");
    assert!(embedder.embed_batch(&[]).unwrap().is_empty());
}

#[test]
fn a_component_answering_the_wrong_shape_is_a_retryable_failure() {
    let fake = FakeComponent::new(2);
    let embedder = WorkspaceEmbedder::Component(
        ComponentEmbedder::new(fake as Arc<dyn Embedder>, "fast").expect("the preset exists"),
    );
    // `fast` is wider than the two-length vectors this fake answers.
    let wrong = embedder.embed("a note").unwrap_err();
    assert!(matches!(wrong, RetrievalError::Embed(_)), "{wrong:?}");
    assert!(wrong.retryable());
}

#[test]
fn an_unknown_preset_is_unavailable_before_any_call() {
    let fake = FakeComponent::new(2);
    let refused = ComponentEmbedder::new(fake as Arc<dyn Embedder>, "no-such-preset");
    assert!(matches!(refused, Err(RetrievalError::ModelUnavailable(_))));
    assert!(!matches!(refused, Err(RetrievalError::Embed(_))));
}
