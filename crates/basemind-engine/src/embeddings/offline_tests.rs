//! An offline model policy refuses an uncached model before any download starts.

use super::*;

/// An offline policy over an empty cache refuses the embed with the model named and starts no
/// download: the refusal comes from the cache check, before any model client runs.
#[test]
fn an_offline_policy_refuses_an_uncached_model_without_a_download() {
    let cache = tempfile::tempdir().expect("tempdir");
    let preset = crate::models::list()
        .into_iter()
        .find(|entry| {
            entry.kind == crate::models::ModelKind::Embedding && static_tier::backend_for(&entry.name).is_none()
        })
        .expect("a downloadable preset");
    let embedder = SharedEmbedder::load(&preset.name, 1, 1).expect("known preset");
    let before = crate::config::engine::current();
    crate::config::engine::update(|config| {
        config.models.offline = true;
        config.models.cache_dir = Some(cache.path().to_path_buf());
    });

    let single = embedder.embed_query("hello");
    let batch = embedder.embed_batch(&["hello"]);
    crate::config::engine::update(|config| config.models = before.models.clone());

    for error in [single.expect_err("offline"), batch.expect_err("offline")] {
        assert!(matches!(error, RetrievalError::ModelUnavailable(_)), "{error:?}");
        assert!(!error.retryable());
        let text = error.to_string();
        assert!(text.contains(&preset.repo), "{text}");
        assert!(text.contains("basemind models prefetch"), "{text}");
    }
    assert_eq!(
        std::fs::read_dir(cache.path()).expect("cache").count(),
        0,
        "nothing is written to the cache, so nothing was downloaded"
    );
}
