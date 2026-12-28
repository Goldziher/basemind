use super::{known_preset_dimension, model_key, preset_dimension, query_prefix};

#[test]
fn a_preset_is_identified_by_its_model_not_only_its_name() {
    let balanced = model_key("balanced");
    assert!(balanced.starts_with("balanced@"), "{balanced}");
    assert_eq!(balanced.len(), "balanced@".len() + 12);
    assert_eq!(balanced, model_key("balanced"), "stable within a build");
    assert_ne!(
        balanced.trim_start_matches("balanced@"),
        model_key("multilingual").trim_start_matches("multilingual@"),
        "two models of one dimension have different digests"
    );
    assert_eq!(model_key("not-a-preset"), "not-a-preset");
}

#[test]
fn the_static_tier_is_keyed_by_its_backend_not_only_its_name() {
    let key = model_key(crate::static_tier::STATIC_HASH_PRESET);
    assert!(key.starts_with("static-hash@"), "{key}");
    assert_eq!(key.len(), "static-hash@".len() + 12);
    assert_ne!(key, model_key("balanced"));
}

#[test]
fn a_known_preset_reports_its_dimension_without_loading_a_model() {
    let fast = preset_dimension("fast").expect("the fast preset exists");
    let declared = xberg::embeddings::EMBEDDING_PRESETS
        .iter()
        .find(|preset| preset.name == "fast")
        .map(|preset| preset.dimensions)
        .expect("the fast preset is in the table");
    assert_eq!(usize::from(fast), declared);
    assert_eq!(known_preset_dimension("fast").unwrap(), fast);
    assert_eq!(
        preset_dimension(crate::static_tier::STATIC_HASH_PRESET).unwrap(),
        crate::static_tier::HASHING_DIM
    );
}

#[test]
fn a_query_prefix_comes_from_the_preset_table() {
    // Every preset either declares a query prefix or does not; the call must not panic or load a
    // model, and a prefixed preset returns one.
    let prefixes: Vec<String> = xberg::embeddings::EMBEDDING_PRESETS
        .iter()
        .filter_map(|preset| query_prefix(&preset.name))
        .collect();
    for prefix in &prefixes {
        assert!(!prefix.is_empty(), "an empty prefix is never returned");
    }
    assert_eq!(query_prefix("multilingual").as_deref(), Some("query: "));
    assert_eq!(query_prefix("not-a-preset"), None);
}
