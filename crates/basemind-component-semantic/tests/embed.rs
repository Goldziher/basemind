//! The component's own answers: which presets it covers, what a batch of no texts earns, and what
//! it refuses before a model is touched. The model-backed parity check lives in the engine, beside
//! the in-process embedder it compares against, so the suite that runs in CI needs no weights.

use basemind_component_protocol::{
    BasemindComponent, EmbedBatch, EmbedBatchResult, PROTOCOL_VERSION, Request, Response, decode_describe,
    decode_response, encode_request,
};
use basemind_component_semantic::{COMPONENT, ENGINE, SemanticComponent, embed, preset};
#[cfg(feature = "vector")]
use basemind_component_semantic::{VECTOR_ENGINE, VECTOR_ENGINE_VERSION};

/// The fixture `name` under `tests/fixtures`, as text.
fn fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(path).expect("a fixture")
}

#[test]
fn should_cover_every_onnx_preset_and_refuse_the_static_tier() {
    let fast = preset("fast").expect("the fast preset is in the table");
    assert_eq!(fast.dimensions, 384);
    assert!(preset("balanced").is_ok());
    // `lightweight` runs on the pure-Rust static backend, which this build does not link.
    let refused = preset("lightweight").expect_err("a static preset is refused");
    assert!(refused.contains("static-tier"), "{refused}");
}

#[test]
fn an_unknown_preset_is_refused_with_the_names_it_knows() {
    let refused = preset("no-such-model").expect_err("an unknown preset is refused");
    assert!(
        refused.contains("unknown embedding preset `no-such-model`"),
        "{refused}"
    );
    assert!(refused.contains("balanced"), "{refused}");
    assert!(refused.contains("fast"), "{refused}");
}

#[test]
fn an_empty_batch_is_answered_with_the_model_dimension_and_no_vectors() {
    let embedded = embed("fast", &[]).expect("an empty batch is well formed");
    assert_eq!(embedded.model, "fast");
    assert_eq!(embedded.dimensions, 384);
    assert!(embedded.vectors.is_empty());
}

#[test]
fn an_empty_text_is_refused_by_its_position() {
    let refused = embed("fast", &["ok", ""]).expect_err("an empty text is refused");
    assert!(refused.contains("text 2"), "{refused}");
    assert!(refused.contains("empty"), "{refused}");
}

#[test]
fn the_descriptor_names_the_component_the_engine_and_its_capabilities() {
    let describe = decode_describe(&SemanticComponent::new().describe().expect("describe")).expect("decode");
    assert_eq!(describe.component, COMPONENT);
    assert_eq!(describe.protocol, PROTOCOL_VERSION);
    assert_eq!(
        describe.capabilities.len(),
        if cfg!(feature = "vector") { 4 } else { 3 }
    );
    assert_eq!(describe.capabilities[0].capability, "embed");
    assert_eq!(describe.capabilities[0].engine, ENGINE);
    assert!(describe.capabilities[0].languages.is_empty());
    #[cfg(feature = "vector")]
    {
        // The vector operations own the datasets (ADR-0065); the row names the store engine, not xberg.
        assert_eq!(describe.capabilities[1].capability, "vector");
        assert_eq!(describe.capabilities[1].engine, VECTOR_ENGINE);
        assert_eq!(describe.capabilities[1].engine_version, VECTOR_ENGINE_VERSION);
    }
    let names: Vec<&str> = describe
        .capabilities
        .iter()
        .map(|capability| capability.capability.as_str())
        .collect();
    assert!(names.contains(&"ner"), "{names:?}");
    assert!(names.contains(&"tokenize"), "{names:?}");
}

/// A batch travels through the component's `call`, and its empty form needs no model: the answer is
/// the model's dimension with no vectors.
#[test]
fn a_call_with_an_empty_batch_answers_without_loading_a_model() {
    let header = encode_request(&Request::Embed(EmbedBatch {
        config_id: 9,
        engine: ENGINE.to_string(),
        model: "fast".to_string(),
        texts: Vec::new(),
    }))
    .expect("encode");
    let answer = SemanticComponent::new().call(&header, &[]).expect("call");
    let Response::Embedded(EmbedBatchResult {
        model,
        dimensions,
        vectors,
        reads,
    }) = decode_response(&answer).expect("decode")
    else {
        panic!("an embedding answer");
    };
    assert_eq!(model, "fast");
    assert_eq!(dimensions, 384);
    assert!(vectors.is_empty());
    assert!(reads.is_empty(), "a semantic helper reads no path");
}

/// An embedding batch's texts travel in the header, so a body is a host mistake worth naming.
#[test]
fn a_body_beside_an_embedding_batch_is_refused() {
    let header = encode_request(&Request::Embed(EmbedBatch {
        config_id: 0,
        engine: ENGINE.to_string(),
        model: "fast".to_string(),
        texts: vec!["a".to_string()],
    }))
    .expect("encode");
    let refused = SemanticComponent::new()
        .call(&header, b"a")
        .expect_err("a body is refused");
    assert!(refused.to_string().contains("header"), "{refused}");
}

/// A model-backed answer: the fixtures embed to the preset's width, and the vectors differ from
/// one another, so the helper is not answering a constant. Needs the `fast` weights, which the
/// first run downloads; ignored so the CI conformance suite needs no network beyond its build.
#[test]
#[ignore = "needs the `fast` preset weights (cached after the first run)"]
fn the_fixtures_embed_to_the_preset_width_and_differ() {
    let passage = fixture("passage.txt");
    let question = fixture("question.txt");
    let embedded = embed("fast", &[&passage, &question]).expect("the fixtures embed");
    assert_eq!(embedded.dimensions, 384);
    assert_eq!(embedded.vectors.len(), 2);
    for vector in &embedded.vectors {
        assert_eq!(vector.len(), 384);
        assert!(vector.iter().all(|value| value.is_finite()));
        let norm: f32 = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "a normalized vector's norm is 1, got {norm}");
    }
    assert_ne!(embedded.vectors[0], embedded.vectors[1]);
    // The same text embeds to the same bits on a second call.
    let again = embed("fast", &[&passage]).expect("the passage embeds");
    let bits = |vector: &[f32]| vector.iter().map(|value| value.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&again.vectors[0]), bits(&embedded.vectors[0]));
}
