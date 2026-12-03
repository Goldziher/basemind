//! The identity stamped on every stored vector.

use std::sync::OnceLock;

use xberg::embeddings::EMBEDDING_PRESETS;

/// The identity of `preset`'s model, stamped on every stored vector and naming the vector stores:
/// the preset name, then a digest of what xberg loads for it (repository, file, sibling files,
/// pooling, dimension, backend, query prefix). An xberg release that points a preset name at
/// another model changes the digest, so vectors of the old model are re-embedded instead of being
/// mixed with the new one's. A static-tier preset (see [`super::static_tier`]) is keyed by its backend
/// identity and version, so a change to the vector table re-embeds the same way. An unknown preset is
/// its own name.
pub fn model_key(preset: &str) -> std::borrow::Cow<'static, str> {
    if let Some(key) = super::static_tier::tier_key(preset) {
        return std::borrow::Cow::Owned(key);
    }
    static KEYS: OnceLock<ahash::AHashMap<String, String>> = OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        EMBEDDING_PRESETS
            .iter()
            .map(|p| {
                let identity = format!(
                    "{}\0{}\0{:?}\0{}\0{}\0{:?}\0{:?}",
                    p.model_repo, p.model_file, p.additional_files, p.pooling, p.dimensions, p.backend, p.query_prefix
                );
                let digest = crate::hashing::hash_bytes(identity.as_bytes());
                let hex = crate::hashing::hex_buf(&digest);
                (
                    p.name.clone(),
                    format!("{}@{}", p.name, &crate::hashing::hex_str(&hex)[..12]),
                )
            })
            .collect()
    });
    match keys.get(preset) {
        Some(key) => std::borrow::Cow::Borrowed(key.as_str()),
        None => std::borrow::Cow::Owned(preset.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::model_key;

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
        let key = model_key(super::super::static_tier::STATIC_HASH_PRESET);
        assert!(key.starts_with("static-hash@"), "{key}");
        assert_eq!(key.len(), "static-hash@".len() + 12);
        assert_ne!(key, model_key("balanced"));
    }
}
