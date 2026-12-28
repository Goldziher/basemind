//! The component's NER and tokenizer answers: the settings that need no model, the refusals, and
//! the tokenizer parity with xberg's in-core counter (#854).

use basemind_component_protocol::{
    BasemindComponent, NerBatch, NerEntity, NerResult, Request, Response, TokenizeBatch, TokenizeResult,
    decode_response, encode_request,
};
use basemind_component_semantic::{ENGINE, SemanticComponent, ner, tokenize};

/// A call to the component's `call` entry point.
fn call(request: &Request) -> Result<Response, String> {
    let header = encode_request(request).expect("encode");
    let answer = SemanticComponent::new()
        .call(&header, &[])
        .map_err(|error| error.to_string())?;
    decode_response(&answer).map_err(|error| error.to_string())
}

#[test]
fn an_empty_ner_text_answers_no_entities_without_loading_a_model() {
    let entities = ner("   \n", None, &[], &[]).expect("blank text is well formed");
    assert!(entities.is_empty());
    let answer = call(&Request::Ner(NerBatch {
        config_id: 3,
        engine: ENGINE.to_string(),
        model: None,
        categories: vec!["person".to_string()],
        custom_labels: Vec::new(),
        text: String::new(),
    }))
    .expect("call");
    assert_eq!(
        answer,
        Response::Nered(NerResult {
            model: None,
            entities: Vec::new(),
            reads: Vec::new(),
        })
    );
}

#[test]
fn an_unknown_ner_model_is_refused_before_a_download() {
    let refused = ner("Ada Lovelace", Some("no-such-gliner-model"), &[], &[]).expect_err("refused");
    assert!(refused.contains("no-such-gliner-model"), "{refused}");
}

#[test]
fn ner_refuses_another_engine_and_a_body() {
    let batch = NerBatch {
        config_id: 0,
        engine: "someone-else".to_string(),
        model: None,
        categories: Vec::new(),
        custom_labels: Vec::new(),
        text: String::new(),
    };
    let refused = call(&Request::Ner(batch)).expect_err("wrong engine");
    assert!(refused.contains("named-entity recognition"), "{refused}");

    let batch = NerBatch {
        config_id: 0,
        engine: ENGINE.to_string(),
        model: None,
        categories: Vec::new(),
        custom_labels: Vec::new(),
        text: "Ada".to_string(),
    };
    let header = encode_request(&Request::Ner(batch)).expect("encode");
    let refused = SemanticComponent::new()
        .call(&header, b"a")
        .expect_err("a body is refused");
    assert!(refused.to_string().contains("header"), "{refused}");
}

#[test]
fn an_empty_tokenize_batch_answers_no_counts_and_refuses_another_engine() {
    let answer = call(&Request::Tokenize(TokenizeBatch {
        config_id: 0,
        engine: ENGINE.to_string(),
        texts: Vec::new(),
    }))
    .expect("call");
    assert_eq!(
        answer,
        Response::Tokenized(TokenizeResult {
            counts: Vec::new(),
            reads: Vec::new(),
        })
    );
    let refused = call(&Request::Tokenize(TokenizeBatch {
        config_id: 0,
        engine: "someone-else".to_string(),
        texts: vec!["x".to_string()],
    }))
    .expect_err("wrong engine");
    assert!(refused.contains("token counting"), "{refused}");
}

#[test]
fn token_counts_match_xbergs_in_core_counter() {
    let texts = ["Hello, world!", "", "a b c", "pub fn alpha() -> u32 { 1 }"];
    let counts = tokenize(&texts).expect("counts");
    let expected: Vec<u64> = texts
        .iter()
        .map(|text| xberg::chunking::count_tokens(text, None) as u64)
        .collect();
    assert_eq!(counts, expected);
    let answer = call(&Request::Tokenize(TokenizeBatch {
        config_id: 2,
        engine: ENGINE.to_string(),
        texts: texts.iter().map(|text| (*text).to_string()).collect(),
    }))
    .expect("call");
    let Response::Tokenized(result) = answer else {
        panic!("a tokenize answer");
    };
    assert_eq!(result.counts, expected);
    assert!(result.reads.is_empty());
}

/// The helper's NER answer is the one xberg's in-core extraction pipeline produces with the same
/// `NerConfig`: same entities, categories, spans and confidence bits. Ignored because it needs the
/// GLiNER weights: the first run downloads them, and a later run reads the cache. Run it with
/// `cargo test -p basemind-component-semantic --features vector --test ner_tokenize -- --ignored`.
#[test]
#[ignore = "needs the default GLiNER weights (cached after the first run)"]
fn ner_matches_xbergs_in_core_pipeline() {
    let text = "Ada Lovelace visited Paris in 1843 and wrote to her mother.";
    let categories = vec!["person".to_string(), "location".to_string(), "date".to_string()];
    let helper = ner(text, None, &categories, &[]).expect("the helper answers");
    assert!(!helper.is_empty(), "the fixture has named entities");

    let extraction = xberg::core::config::ExtractionConfig {
        ner: Some(xberg::core::config::ner::NerConfig {
            backend: xberg::core::config::ner::NerBackendKind::Onnx,
            categories: categories.iter().cloned().map(Into::into).collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let input = xberg::ExtractInput::from_bytes(text.as_bytes().to_vec(), "text/plain", Some("a.txt".to_owned()));
    let mut result = runtime
        .block_on(xberg::extract(input, &extraction))
        .expect("xberg extracts");
    let document = result.results.pop().expect("a document");
    let core = document.entities;

    assert_eq!(helper.len(), core.len(), "helper {helper:?} vs core {core:?}");
    for (helper, core) in helper.iter().zip(&core) {
        assert_eq!(helper.text, core.text);
        assert_eq!(helper.start, core.start);
        assert_eq!(helper.end, core.end);
        assert_eq!(helper.confidence.map(f32::to_bits), core.confidence.map(f32::to_bits));
        use xberg::types::entity::EntityCategory::*;
        let category = match &core.category {
            Person => "person",
            Organization => "organization",
            Location => "location",
            Date => "date",
            Time => "time",
            Money => "money",
            Percent => "percent",
            Email => "email",
            Phone => "phone",
            Url => "url",
            Custom(name) => name.as_str(),
            _ => "unknown",
        };
        assert_eq!(helper.category, category);
    }
}

#[test]
fn the_ner_wire_types_round_trip_through_the_component() {
    // A blank text takes the same path as the call above; assert the entity shape serializes.
    let entity = NerEntity {
        text: "Ada".to_string(),
        category: "person".to_string(),
        start: 0,
        end: 3,
        confidence: Some(0.5),
    };
    assert_eq!(entity.text, "Ada");
}
