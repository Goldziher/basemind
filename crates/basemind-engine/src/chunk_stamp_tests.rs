use super::*;

#[cfg(feature = "code-search")]
fn peek(dim: u16, model: &str, chunks: usize, embeddings: usize) -> crate::chunk::CodeChunkBlobPeek {
    use serde::de::IgnoredAny;
    crate::chunk::CodeChunkBlobPeek {
        schema_ver: 1,
        embedding_dim: dim,
        embedding_model: model.to_string(),
        chunks: (0..chunks).map(|_| IgnoredAny).collect(),
        embeddings: (0..embeddings).map(|_| IgnoredAny).collect(),
        config_digest: "digest".to_string(),
        extract_epoch: 7,
    }
}

#[cfg(feature = "code-search")]
#[test]
fn a_stamp_survives_a_msgpack_round_trip() {
    let stamp = ChunkStamp::from_peek(&peek(4, "balanced", 3, 3));
    let bytes = rmp_serde::to_vec_named(&stamp).unwrap();
    let back: ChunkStamp = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(back, stamp);
}

#[cfg(feature = "code-search")]
#[test]
fn a_stamp_answers_the_config_and_epoch_question() {
    let stamp = ChunkStamp::from_peek(&peek(0, "", 3, 0));
    assert!(stamp.current("digest", 7));
    assert!(stamp.current("digest", 6));
    assert!(!stamp.current("digest", 8), "an older epoch is not current");
    assert!(!stamp.current("other", 7), "another config digest is not current");
}

#[cfg(feature = "code-search")]
#[test]
fn a_stamp_answers_the_embedding_question() {
    let embedded = ChunkStamp::from_peek(&peek(4, "balanced", 3, 3));
    assert!(embedded.embeds_with("balanced"));
    assert!(!embedded.embeds_with("quality"), "another model is not satisfied");

    let chunk_only = ChunkStamp::from_peek(&peek(0, "", 3, 0));
    assert!(!chunk_only.embeds_with("balanced"));
    assert!(!chunk_only.embeds_with(""), "no vectors never satisfy a model");

    let partial = ChunkStamp::from_peek(&peek(4, "balanced", 3, 2));
    assert!(
        !partial.embeds_with("balanced"),
        "fewer vectors than chunks is incomplete"
    );

    let empty = ChunkStamp::from_peek(&peek(0, "", 0, 0));
    assert!(empty.embeds_with("balanced"), "a sidecar with no chunks needs nothing");
}

#[test]
fn a_hash_is_stable_and_tells_strings_apart() {
    assert_eq!(short_hash("balanced"), short_hash("balanced"));
    assert_ne!(short_hash("balanced"), short_hash("quality"));
}
