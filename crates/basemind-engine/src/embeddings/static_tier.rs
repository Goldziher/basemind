//! The static embedding tier: a vector backend that needs no model file and no network.
//!
//! A tier is selected by naming its preset in `[documents] embedding_preset`; the default stays
//! the ONNX `balanced` preset, so the tier is off until configured. A backend is identified by an
//! id and a version; both go into the model key stamped on every stored vector, so switching tier
//! or changing a backend's table re-embeds the index instead of mixing vector spaces.

use std::sync::Arc;

use crate::scan_retrieval::RetrievalError;

/// The preset name that selects [`HashingBackend`].
pub const STATIC_HASH_PRESET: &str = "static-hash";

/// Vector length of [`HashingBackend`].
pub const HASHING_DIM: u16 = 256;

/// Bytes per hashed feature: a bucket index and a sign.
const FEATURE_BYTES: usize = 8;

/// A source of text vectors that runs in process without a model session: a static vector table,
/// a distilled static model, or a hashing scheme.
pub trait StaticVectorBackend: Send + Sync {
    /// Stable name of the backend; part of the model key.
    fn id(&self) -> &str;

    /// Version of the backend's table or algorithm; part of the model key, so bumping it re-embeds.
    fn version(&self) -> u32;

    /// Vector length.
    fn dim(&self) -> u16;

    /// The unit-length vector of `text`.
    fn embed(&self, text: &str) -> Vec<f32>;
}

/// Feature hashing of lowercase word tokens and their character trigrams into a fixed-size signed
/// vector, then L2-normalised. Deterministic across runs and platforms; texts that share words or
/// word stems land close together.
#[derive(Debug, Default, Clone, Copy)]
pub struct HashingBackend;

impl HashingBackend {
    const ID: &'static str = "hashing";
    const VERSION: u32 = 1;

    fn add_feature(vector: &mut [f32], feature: &str, weight: f32) {
        let digest = crate::hashing::hash_bytes(feature.as_bytes());
        let (index_bytes, sign_bytes) = digest.split_at(FEATURE_BYTES);
        let index = u64::from_le_bytes(index_bytes.try_into().expect("8 bytes"));
        let sign = if sign_bytes[0] & 1 == 0 { 1.0 } else { -1.0 };
        let bucket = usize::try_from(index % u64::from(HASHING_DIM)).expect("bucket below the dimension");
        vector[bucket] += sign * weight;
    }
}

impl StaticVectorBackend for HashingBackend {
    fn id(&self) -> &str {
        Self::ID
    }

    fn version(&self) -> u32 {
        Self::VERSION
    }

    fn dim(&self) -> u16 {
        HASHING_DIM
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let mut vector = vec![0.0_f32; usize::from(HASHING_DIM)];
        for token in text.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()) {
            let token = token.to_lowercase();
            Self::add_feature(&mut vector, &token, 1.0);
            let chars: Vec<char> = token.chars().collect();
            for gram in chars.windows(3) {
                Self::add_feature(&mut vector, &gram.iter().collect::<String>(), 0.5);
            }
        }
        let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            vector.iter_mut().for_each(|x| *x /= norm);
        }
        vector
    }
}

/// The backend `preset` selects, or `None` when `preset` is not a static tier.
pub fn backend_for(preset: &str) -> Option<Arc<dyn StaticVectorBackend>> {
    match preset {
        STATIC_HASH_PRESET => Some(Arc::new(HashingBackend)),
        _ => None,
    }
}

/// The model key of a static-tier preset: `<preset>@<12 hex of backend id, version, dimension>`.
pub fn tier_key(preset: &str) -> Option<String> {
    let backend = backend_for(preset)?;
    let identity = format!("{}\0{}\0{}", backend.id(), backend.version(), backend.dim());
    let digest = crate::hashing::hash_bytes(identity.as_bytes());
    let hex = crate::hashing::hex_buf(&digest);
    Some(format!("{preset}@{}", &crate::hashing::hex_str(&hex)[..12]))
}

/// Embed `texts` with `backend`, refusing an empty text as the model path does.
///
/// # Errors
///
/// [`RetrievalError::InvalidInput`] when a text is empty.
pub fn embed_batch(backend: &dyn StaticVectorBackend, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
    texts
        .iter()
        .map(|text| {
            if text.is_empty() {
                return Err(RetrievalError::InvalidInput("the text to embed is empty".into()));
            }
            Ok(backend.embed(text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dot(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn a_vector_has_the_backend_dimension_and_unit_length() {
        let vector = HashingBackend.embed("open the cache directory");
        assert_eq!(vector.len(), usize::from(HASHING_DIM));
        let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "{norm}");
    }

    #[test]
    fn the_same_text_gives_the_same_vector() {
        assert_eq!(
            HashingBackend.embed("Parse Config"),
            HashingBackend.embed("parse config")
        );
    }

    #[test]
    fn a_text_with_no_tokens_is_the_zero_vector() {
        assert!(HashingBackend.embed("--- ...").iter().all(|x| *x == 0.0));
    }

    #[test]
    fn related_texts_score_above_unrelated_ones() {
        let query = HashingBackend.embed("parse the configuration file");
        let related = HashingBackend.embed("fn parse_config reads the configuration file");
        let unrelated = HashingBackend.embed("render a triangle mesh on the gpu");
        assert!(dot(&query, &related) > dot(&query, &unrelated));
    }

    #[test]
    fn only_a_static_preset_selects_a_backend() {
        assert!(backend_for(STATIC_HASH_PRESET).is_some());
        assert!(backend_for("balanced").is_none());
        assert!(tier_key("balanced").is_none());
    }

    #[test]
    fn the_tier_key_is_stable_and_names_the_preset() {
        let key = tier_key(STATIC_HASH_PRESET).expect("a static preset has a key");
        assert_eq!(Some(key.clone()), tier_key(STATIC_HASH_PRESET));
        assert!(key.starts_with("static-hash@"), "{key}");
    }

    #[test]
    fn a_batch_refuses_an_empty_text() {
        assert!(embed_batch(&HashingBackend, &["a", ""]).is_err());
        assert_eq!(embed_batch(&HashingBackend, &["a", "b"]).expect("embeds").len(), 2);
    }
}
