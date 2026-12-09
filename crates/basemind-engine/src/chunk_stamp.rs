//! A compact stamp of what a scan needs to know about a file's code-chunk sidecar, kept in the
//! file's [`FileEntry`](crate::store::FileEntry) row so an unchanged file is classified without
//! opening the sidecar.
//!
//! The stamp holds the sidecar's chunk config digest, extract epoch and embedding model as short
//! hashes, and whether its embeddings cover its chunks. It is written whenever a file is extracted
//! and backfilled once for a row that predates it; a row without one is answered by reading the
//! sidecar header, as before. Blob presence is still checked per file, from the presence cache.

use serde::{Deserialize, Serialize};

/// A short, stable hash of `text`: the first eight bytes of its BLAKE3 digest.
fn short_hash(text: &str) -> u64 {
    let digest = blake3::hash(text.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

/// What a code-chunk sidecar held when its stamp was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkStamp {
    /// Hash of the sidecar's `config_digest`.
    #[serde(rename = "c")]
    config: u64,
    /// The sidecar's extract epoch.
    #[serde(rename = "e")]
    extract_epoch: u16,
    /// Hash of the embedding model the vectors came from; `0` for a chunk-only sidecar.
    #[serde(rename = "m")]
    model: u64,
    /// The sidecar has no chunks, so it needs no embeddings.
    #[serde(rename = "n")]
    no_chunks: bool,
    /// Every chunk has an embedding.
    #[serde(rename = "f")]
    embedded: bool,
}

impl ChunkStamp {
    /// Stamp a sidecar from the header fields a peek reads.
    #[cfg(feature = "code-search")]
    pub fn from_peek(peek: &crate::chunk::CodeChunkBlobPeek) -> Self {
        let embedded = peek.embedding_dim > 0 && peek.embeddings.len() == peek.chunks.len();
        Self {
            config: short_hash(&peek.config_digest),
            extract_epoch: peek.extract_epoch,
            model: if peek.embedding_dim > 0 {
                short_hash(&peek.embedding_model)
            } else {
                0
            },
            no_chunks: peek.chunks.is_empty(),
            embedded,
        }
    }

    /// True when the sidecar was chunked under `config_digest` from an outline of at least
    /// `min_epoch`.
    pub fn current(&self, config_digest: &str, min_epoch: u16) -> bool {
        self.config == short_hash(config_digest) && self.extract_epoch >= min_epoch
    }

    /// True when the sidecar needs no embeddings or already holds them from `model_key`.
    pub fn embeds_with(&self, model_key: &str) -> bool {
        self.no_chunks || (self.embedded && self.model == short_hash(model_key))
    }
}

#[cfg(test)]
#[path = "chunk_stamp_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "chunk_stamp_fuzz_tests.rs"]
mod fuzz_tests;
