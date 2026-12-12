//! The `semantic` component and the core's own embedder put a text at the same coordinates.
//!
//! The promised case is a dynamically quantized preset: xberg runs such a model one text at a time
//! on both sides, so a text's vector cannot depend on the rest of its batch or on either end's
//! batch size. `fast` is the table's only dynamically quantized preset, and the assertion is on
//! `f32::to_bits`, so "the same vector" means the same bytes the vector store would hold.
//!
//! This lives here, not in the engine's own tests, because the helper now depends on the engine
//! (ADR-0065): an engine dev-dependency on this crate would make cargo unify the helper's
//! `code-search`/`documents` features into the engine's *default* test build, and the slim build
//! would stop being tested. Ignored because it needs the `fast` weights: the first run downloads
//! them, and a later run reads the cache. Run it with
//! `cargo test -p basemind-component-semantic --test core_parity -- --ignored`.

#![cfg(feature = "vector")]

use std::path::{Path, PathBuf};

use basemind_component_semantic::{COMPONENT, embed as component_embed};
use basemind_engine::embeddings::SharedEmbedder;

/// The two fixtures, shared with this crate's other tests rather than copied.
fn fixtures() -> (PathBuf, PathBuf) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    (dir.join("passage.txt"), dir.join("question.txt"))
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).expect("a fixture")
}

#[test]
#[ignore = "needs the `fast` preset weights (cached after the first run)"]
fn the_component_and_the_core_embed_the_same_bits() {
    let (passage, question) = fixtures();
    let (passage, question) = (text(&passage), text(&question));
    let texts = [passage.as_str(), question.as_str()];

    let component = component_embed("fast", &texts).expect("the component embeds");
    assert_eq!(component.model, "fast");
    assert_eq!(component.dimensions, 384);
    let core = SharedEmbedder::load("fast", 1, 8)
        .expect("the fast preset exists")
        .embed_batch(&texts)
        .expect("the core embeds");

    assert_eq!(component.vectors.len(), core.len());
    for (index, (helper, in_process)) in component.vectors.iter().zip(&core).enumerate() {
        let bits = |vector: &[f32]| vector.iter().map(|value| value.to_bits()).collect::<Vec<u32>>();
        assert_eq!(
            bits(helper),
            bits(in_process),
            "text {index}: `{COMPONENT}` and the core disagree on this vector's bytes"
        );
    }
}

/// The property the promise rests on: a dynamically quantized model embedded one text at a time
/// answers the same bits alone as in a batch, so neither side's batching can change a vector.
#[test]
#[ignore = "needs the `fast` preset weights (cached after the first run)"]
fn a_texts_vector_does_not_depend_on_its_batch() {
    let (passage, question) = fixtures();
    let (passage, question) = (text(&passage), text(&question));
    let alone = component_embed("fast", &[passage.as_str()]).expect("one text embeds");
    let together = component_embed("fast", &[passage.as_str(), question.as_str()]).expect("two texts embed");
    let bits = |vector: &[f32]| vector.iter().map(|value| value.to_bits()).collect::<Vec<u32>>();
    assert_eq!(bits(&alone.vectors[0]), bits(&together.vectors[0]));
}
