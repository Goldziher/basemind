//! A blob envelope the fuzzer steers field by field.
//!
//! Raw mutation of a `BMB1` blob rarely gets past the magic, the length checks and the zstd frame, so
//! the decoders behind them see little. This input names the envelope's parts and builds the bytes:
//! the payloads are compressed here, the lengths are honest unless the input overrides them, and the
//! blob may be cut short to model a writer that died mid-`put`.

use arbitrary::Arbitrary;

const MAGIC: &[u8; 4] = b"BMB1";
const ZSTD_CODEC: u8 = 1;
const ZSTD_LEVEL: i32 = 1;

/// Which blob layout to write.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum Layout {
    /// No envelope: the legacy raw payload.
    Raw,
    /// One compressed frame (`BlobKind::Single`).
    Single,
    /// Two compressed frames (`BlobKind::FileMap`).
    FileMap,
    /// A chunk envelope without the extract epoch (`BlobKind::Chunk`).
    Chunk,
    /// A chunk envelope with the extract epoch (`BlobKind::EpochChunk`).
    EpochChunk,
}

/// A steerable blob envelope.
#[derive(Debug, Clone, Arbitrary)]
pub struct EnvelopeInput {
    /// The layout to write.
    pub layout: Layout,
    /// The schema version in the prefix; `None` writes the one this build reads.
    pub schema_ver: Option<u16>,
    /// The codec byte; `None` writes zstd.
    pub codec: Option<u8>,
    /// The kind byte; `None` writes the one the layout names.
    pub kind: Option<u8>,
    /// The first (or only) payload, compressed on the way in.
    pub payload: Vec<u8>,
    /// The second payload of a file-map envelope.
    pub payload2: Vec<u8>,
    /// Write the payloads as they are instead of compressing them.
    pub store_raw: bool,
    /// Override the first uncompressed length.
    pub raw_len: Option<u32>,
    /// Override the first stored length.
    pub stored_len: Option<u32>,
    /// Override the second uncompressed length (file map).
    pub raw_len2: Option<u32>,
    /// Override the second stored length (file map).
    pub stored_len2: Option<u32>,
    /// The embedding model bytes of a chunk envelope.
    pub model: Vec<u8>,
    /// Override the model length of a chunk envelope.
    pub model_len: Option<u16>,
    /// Write the 16-byte config digest region of a chunk envelope.
    pub digest: Option<[u8; 16]>,
    /// The embedding dimension of a chunk envelope.
    pub embedding_dim: u16,
    /// The chunk and embedding counts of a chunk envelope.
    pub counts: (u32, u32),
    /// The extract epoch of an epoch chunk envelope.
    pub extract_epoch: u16,
    /// Keep only this many leading bytes (taken modulo the length plus one): a torn write.
    pub cut: Option<u32>,
}

fn compressed(bytes: &[u8], store_raw: bool) -> Vec<u8> {
    if store_raw {
        return bytes.to_vec();
    }
    zstd::bulk::compress(bytes, ZSTD_LEVEL).unwrap_or_default()
}

fn len32(bytes: &[u8]) -> u32 {
    u32::try_from(bytes.len()).unwrap_or(u32::MAX)
}

impl EnvelopeInput {
    /// The schema this build reads, so an honest envelope passes the version check.
    const CURRENT_SCHEMA: u16 = basemind_engine::extract::SCHEMA_VER;

    fn prefix(&self, default_kind: u8, out: &mut Vec<u8>) {
        out.extend_from_slice(MAGIC);
        out.push(self.codec.unwrap_or(ZSTD_CODEC));
        out.push(self.kind.unwrap_or(default_kind));
        out.extend_from_slice(&self.schema_ver.unwrap_or(Self::CURRENT_SCHEMA).to_le_bytes());
    }

    fn single(&self) -> Vec<u8> {
        let body = compressed(&self.payload, self.store_raw);
        let mut out = Vec::with_capacity(16 + body.len());
        self.prefix(1, &mut out);
        out.extend_from_slice(&self.raw_len.unwrap_or_else(|| len32(&self.payload)).to_le_bytes());
        out.extend_from_slice(&self.stored_len.unwrap_or_else(|| len32(&body)).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn file_map(&self) -> Vec<u8> {
        let first = compressed(&self.payload, self.store_raw);
        let second = if self.payload2.is_empty() {
            Vec::new()
        } else {
            compressed(&self.payload2, self.store_raw)
        };
        let mut out = Vec::with_capacity(24 + first.len() + second.len());
        self.prefix(2, &mut out);
        out.extend_from_slice(&self.raw_len.unwrap_or_else(|| len32(&self.payload)).to_le_bytes());
        out.extend_from_slice(&self.stored_len.unwrap_or_else(|| len32(&first)).to_le_bytes());
        out.extend_from_slice(&self.raw_len2.unwrap_or_else(|| len32(&self.payload2)).to_le_bytes());
        out.extend_from_slice(&self.stored_len2.unwrap_or_else(|| len32(&second)).to_le_bytes());
        out.extend_from_slice(&first);
        out.extend_from_slice(&second);
        out
    }

    fn chunk(&self, epoch: bool) -> Vec<u8> {
        let body = compressed(&self.payload, self.store_raw);
        let model_len = self
            .model_len
            .unwrap_or_else(|| u16::try_from(self.model.len()).unwrap_or(u16::MAX));
        let mut out = Vec::with_capacity(30 + self.model.len() + 16 + body.len());
        self.prefix(if epoch { 4 } else { 3 }, &mut out);
        out.extend_from_slice(&self.raw_len.unwrap_or_else(|| len32(&self.payload)).to_le_bytes());
        out.extend_from_slice(&self.stored_len.unwrap_or_else(|| len32(&body)).to_le_bytes());
        out.extend_from_slice(&self.embedding_dim.to_le_bytes());
        out.extend_from_slice(&model_len.to_le_bytes());
        out.extend_from_slice(&self.counts.0.to_le_bytes());
        out.extend_from_slice(&self.counts.1.to_le_bytes());
        if epoch {
            out.extend_from_slice(&self.extract_epoch.to_le_bytes());
        }
        out.extend_from_slice(&self.model);
        if let Some(digest) = self.digest {
            out.extend_from_slice(&digest);
        }
        out.extend_from_slice(&body);
        out
    }

    /// The blob bytes this input describes.
    pub fn build(&self) -> Vec<u8> {
        let mut bytes = match self.layout {
            Layout::Raw => self.payload.clone(),
            Layout::Single => self.single(),
            Layout::FileMap => self.file_map(),
            Layout::Chunk => self.chunk(false),
            Layout::EpochChunk => self.chunk(true),
        };
        if let Some(cut) = self.cut {
            let keep = usize::try_from(cut).unwrap_or(usize::MAX) % (bytes.len() + 1);
            bytes.truncate(keep);
        }
        bytes
    }
}
