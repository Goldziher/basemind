//! The embedder's component seam: an installed `semantic` helper answers a batch first, a failure
//! degrades exactly that batch, and a static-tier preset never reaches it (ADR-0063, #857).
//!
//! The in-process fallback is asserted through [`SharedEmbedder::through_component`] rather than a
//! whole embedding call, so no test here needs a model: the fallback's *choice* is what the seam
//! decides, and the model path is the engine's own, tested elsewhere.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::SharedEmbedder;
use crate::embed_seam::Embedder;

/// The dimension of the `fast` preset, which these tests name.
const FAST_DIM: u16 = 384;

/// The vectors every successful [`Fake`] call answers with: a constant, so an assertion that the
/// helper's answer was used cannot be satisfied by the real model.
const FAKE_VALUE: f32 = 0.25;

/// How a fake embedder behaves.
#[derive(Default)]
struct Fake {
    /// Every `(model, texts)` the seam asked for.
    seen: Mutex<Vec<(String, Vec<String>)>>,
    /// Calls made so far.
    calls: AtomicUsize,
    /// The first call fails, the rest succeed.
    fail_first: bool,
    /// Answer one vector per *two* texts, a shape the caller must refuse.
    short_answer: bool,
}

impl Fake {
    fn failing_first() -> Self {
        Self {
            fail_first: true,
            ..Self::default()
        }
    }

    fn answering_short() -> Self {
        Self {
            short_answer: true,
            ..Self::default()
        }
    }

    fn seen(&self) -> Vec<(String, Vec<String>)> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Embedder for Fake {
    fn embed_batch(&self, model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((model.to_owned(), texts.iter().map(|text| (*text).to_owned()).collect()));
        if self.fail_first && call == 0 {
            return Err("the fake could not load the model".to_owned());
        }
        let count = if self.short_answer {
            texts.len() / 2
        } else {
            texts.len()
        };
        Ok(vec![vec![FAKE_VALUE; usize::from(FAST_DIM)]; count])
    }
}

/// An embedder over the `fast` preset with `fake` behind the seam.
fn embedder_with(fake: Arc<Fake>) -> SharedEmbedder {
    SharedEmbedder::load("fast", 1, 1)
        .expect("the fast preset exists")
        .with_component(Some(fake))
}

#[test]
fn an_installed_embedder_answers_the_batch_first() {
    let fake = Arc::new(Fake::default());
    let embedder = embedder_with(Arc::clone(&fake));
    let vectors = embedder.embed_batch(&["one", "two"]).expect("the fake answers");
    assert_eq!(vectors, vec![vec![FAKE_VALUE; usize::from(FAST_DIM)]; 2]);
    assert_eq!(
        fake.seen(),
        vec![("fast".to_owned(), vec!["one".to_owned(), "two".to_owned()])],
        "the helper is asked for the model and the texts the batch named"
    );
}

/// A helper that fails one batch does not poison the embedder: `through_component` answers `None`
/// for that batch, which is what sends it down the in-process path, and the next batch is the
/// helper's again.
#[test]
fn a_helper_failure_degrades_that_batch_only() {
    let fake = Arc::new(Fake::failing_first());
    let embedder = embedder_with(Arc::clone(&fake));
    assert_eq!(
        embedder.through_component(&["one"]),
        None,
        "a failed helper leaves the batch to the in-process model"
    );
    assert_eq!(
        embedder.through_component(&["one"]),
        Some(vec![vec![FAKE_VALUE; usize::from(FAST_DIM)]]),
        "the next batch is the helper's again"
    );
    assert_eq!(fake.seen().len(), 2);
}

/// An answer with one vector for two texts is not the shape the caller promised, so it is refused
/// rather than paired with the wrong text.
#[test]
fn an_answer_of_the_wrong_shape_is_refused() {
    let fake = Arc::new(Fake::answering_short());
    let embedder = embedder_with(fake);
    assert_eq!(embedder.through_component(&["one", "two"]), None);
}

/// A single text — a query embed — is a batch of one, so an installed helper answers it too.
#[test]
fn a_query_embed_goes_through_the_component() {
    let fake = Arc::new(Fake::default());
    let embedder = embedder_with(Arc::clone(&fake));
    let vector = embedder.embed("who answers queries?").expect("the fake answers");
    assert_eq!(vector, vec![FAKE_VALUE; usize::from(FAST_DIM)]);
    assert_eq!(
        fake.seen(),
        vec![("fast".to_owned(), vec!["who answers queries?".to_owned()])]
    );
}

/// The static tier is computed in process — a hashing table, not an ONNX model — so the helper is
/// never asked for it and the in-process path answers unchanged.
#[test]
fn a_static_tier_preset_never_asks_the_component() {
    let fake = Arc::new(Fake::default());
    let embedder = SharedEmbedder::load(crate::embeddings::static_tier::STATIC_HASH_PRESET, 1, 1)
        .expect("the static preset exists")
        .with_component(Some(Arc::clone(&fake) as Arc<dyn Embedder>));
    let vectors = embedder
        .embed_batch(&["alpha", "beta"])
        .expect("the static tier answers");
    assert!(vectors.iter().all(|vector| vector.len() == 256));
    assert_ne!(vectors[0], vec![FAKE_VALUE; 256], "the static tier's own vector");
    assert!(fake.seen().is_empty(), "the helper was asked for a static-tier batch");
}

/// With no component installed the seam is absent and the in-process path is the only one.
#[test]
fn without_an_embedder_the_in_process_path_runs() {
    let embedder = SharedEmbedder::load(crate::embeddings::static_tier::STATIC_HASH_PRESET, 1, 1)
        .expect("the static preset exists");
    assert_eq!(embedder.through_component(&["alpha"]), None);
    let vectors = embedder.embed_batch(&["alpha"]).expect("the static tier answers");
    assert_eq!(vectors.len(), 1);
    assert_eq!(vectors[0].len(), 256);
}
