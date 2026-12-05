//! Blob (de)framing + the blob write ([`write_blob_bytes`]) for the content-addressed extraction store, and
//! the [`Store`] accessors layered over them.
//!
//! New blobs carry a plain `BMB1 | codec | kind | schema` prefix followed by zstd-1 payloads.
//! Combined filemaps compress L1 and L2 as separate frames, preserving the outline-only read
//! path's ability to decode L1 without decompressing L2. Single-map doc / resolution / chunk
//! blobs use one compressed frame; chunk embedding metadata stays in the plain header so the
//! unchanged-file fast path never decompresses chunk text. Readers still accept legacy raw
//! msgpack and `[l1_len][l1][l2]` filemap blobs left by older releases.
//!
//! The per-tier `Store::{blob_path,read,write}_*` methods moved here from `store.rs` (which was
//! over the 1000-line module cap): they are the blob store's read/write surface — one tier per
//! blob suffix (`.fm` / `.doc` / `.rref` / `.chunk`) — and change for the same reason the framing
//! does. They stay inherent methods on [`Store`], so every call site is unaffected by the move.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::extract::SCHEMA_VER;
use crate::extract::{FileMapL1, FileMapL2};
use crate::hashing::{self, Hash};
use crate::store::{Store, StoreError, check_schema};
#[cfg(feature = "code-search")]
use crate::store_blob_codec::read_u16;
use crate::store_blob_codec::{
    BlobKind, CompressedPayload, checked_u32_len, compress_payload, corrupt_blob, decompress_payload, encode_prefix,
    envelope_prefix, read_u32,
};
use crate::store_blob_layout::{blob_path, locate_blob, with_located};

const SINGLE_HEADER_LEN: usize = 16;
const FILEMAP_HEADER_LEN: usize = 24;
/// Fixed header of a [`BlobKind::Chunk`] envelope, which predates the extract epoch.
#[cfg(feature = "code-search")]
const CHUNK_HEADER_LEN: usize = 28;
/// Fixed header of a [`BlobKind::EpochChunk`] envelope: the legacy 28 bytes, then the extract epoch.
#[cfg(feature = "code-search")]
const EPOCH_CHUNK_HEADER_LEN: usize = CHUNK_HEADER_LEN + 2;
#[cfg(feature = "code-search")]
const MAX_PEEK_ITEMS: usize = 10_000_000;

struct FileMapEnvelope<'a> {
    l1: CompressedPayload<'a>,
    l2: CompressedPayload<'a>,
}

#[cfg(feature = "code-search")]
struct ChunkEnvelopePeek {
    schema_ver: u16,
    embedding_dim: u16,
    embedding_model: String,
    config_digest: String,
    chunk_count: usize,
    embedding_count: usize,
    extract_epoch: u16,
}

#[cfg(feature = "documents")]
#[derive(serde::Deserialize)]
struct BlobSchemaPeek {
    schema_ver: u16,
}

/// Filename suffix of the combined-filemap blob.
const FM_SUFFIX: &str = ".fm.msgpack";
/// Filename suffix of the document blob.
#[cfg(feature = "documents")]
const DOC_SUFFIX: &str = ".doc.msgpack";
/// Filename suffix of the resolution blob.
const RREF_SUFFIX: &str = ".rref.msgpack";
/// Filename suffix of the code-chunk sidecar.
#[cfg(feature = "code-search")]
const CHUNK_SUFFIX: &str = ".chunk.msgpack";

/// The suffixes of the blobs a reused file keeps alive: its file map, resolution facts and, with
/// code search, its chunk sidecar.
#[cfg(feature = "code-search")]
pub(crate) const REUSED_BLOB_SUFFIXES: &[&str] = &[FM_SUFFIX, RREF_SUFFIX, CHUNK_SUFFIX];
/// The suffixes of the blobs a reused file keeps alive: its file map and resolution facts.
#[cfg(not(feature = "code-search"))]
pub(crate) const REUSED_BLOB_SUFFIXES: &[&str] = &[FM_SUFFIX, RREF_SUFFIX];

/// Read a file's bytes, mapping a missing file to `Ok(None)`. One `read` syscall instead of
/// the `exists()` + `read` TOCTOU pair the blob readers used before.
pub(crate) fn read_if_exists(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(StoreError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Read the blob `<hash_hex><suffix>` of `blobs_dir`, returning the path it was read from. The path
/// in this binary's layout is opened directly, so a blob in place costs the one open; only when it
/// is absent there does [`locate_blob`] look for (and move into place) a blob of the other layout.
fn read_blob_located(blobs_dir: &Path, hash_hex: &str, suffix: &str) -> Result<Option<(PathBuf, Vec<u8>)>, StoreError> {
    let placed = blob_path(blobs_dir, hash_hex, suffix);
    if let Some(bytes) = read_if_exists(&placed)? {
        return Ok(Some((placed, bytes)));
    }
    let located = locate_blob(blobs_dir, hash_hex, suffix);
    Ok(read_if_exists(&located)?.map(|bytes| (located, bytes)))
}

/// Read one file's L1 outline straight out of the global blob directory.
///
/// Blobs are content-addressed, so `blobs_dir` + the hash is the whole identity of the read — no
/// index, no view, and no [`Store`] (hence no store lock). That is what lets the MCP read stack's
/// L1 cache (`crate::engine::l1_cache`) serve a miss from a `&self` method on a shared, lock-free
/// handle instead of having to reach back through the async `RwLock<Store>` every reader holds.
pub fn read_l1_blob_in(blobs_dir: &Path, hash_hex: &str) -> Result<Option<FileMapL1>, StoreError> {
    let Some((path, bytes)) = read_blob_located(blobs_dir, hash_hex, FM_SUFFIX)? else {
        return Ok(None);
    };
    let map = parse_filemap_l1(&path, &bytes)?;
    check_schema(map.schema_ver)?;
    Ok(Some(map))
}

/// Read one file's L2 calls straight out of the global blob directory — the [`Store`]-free twin of
/// [`read_l1_blob_in`]. `Ok(None)` when the blob is absent or carries no L2 tier.
pub fn read_l2_blob_in(blobs_dir: &Path, hash_hex: &str) -> Result<Option<FileMapL2>, StoreError> {
    let Some((path, bytes)) = read_blob_located(blobs_dir, hash_hex, FM_SUFFIX)? else {
        return Ok(None);
    };
    match parse_filemap_l2(&path, &bytes)? {
        Some(map) => {
            check_schema(map.schema_ver)?;
            Ok(Some(map))
        }
        None => Ok(None),
    }
}

/// Split a legacy combined-filemap frame `[l1_len: u32 LE][l1][l2]` into byte slices.
fn frame_slices(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let header: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
    let l1_len = u32::from_le_bytes(header) as usize;
    let rest = bytes.get(4..)?;
    let l1 = rest.get(..l1_len)?;
    let l2 = &rest[l1_len..];
    Some((l1, l2))
}

fn filemap_envelope<'a>(path: &Path, bytes: &'a [u8]) -> Result<FileMapEnvelope<'a>, StoreError> {
    let prefix = envelope_prefix(path, bytes)?.ok_or_else(|| corrupt_blob(path))?;
    if prefix.kind != BlobKind::FileMap {
        return Err(corrupt_blob(path));
    }
    let l1_raw_len = read_u32(path, bytes, 8)?;
    let l1_stored_len = read_u32(path, bytes, 12)?;
    let l2_raw_len = read_u32(path, bytes, 16)?;
    let l2_stored_len = read_u32(path, bytes, 20)?;
    let l1_end = FILEMAP_HEADER_LEN
        .checked_add(l1_stored_len)
        .ok_or_else(|| corrupt_blob(path))?;
    let l2_end = l1_end.checked_add(l2_stored_len).ok_or_else(|| corrupt_blob(path))?;
    if l2_end != bytes.len() {
        return Err(corrupt_blob(path));
    }
    Ok(FileMapEnvelope {
        l1: CompressedPayload {
            uncompressed_len: l1_raw_len,
            bytes: &bytes[FILEMAP_HEADER_LEN..l1_end],
        },
        l2: CompressedPayload {
            uncompressed_len: l2_raw_len,
            bytes: &bytes[l1_end..l2_end],
        },
    })
}

/// Serialize both extraction tiers into separately-compressed frames. `l2 = None` yields an
/// empty L2 frame so L1-only reads never decompress trailing call data.
pub(crate) fn frame_filemap(l1: &FileMapL1, l2: Option<&FileMapL2>) -> Result<Vec<u8>, StoreError> {
    let l1_bytes = rmp_serde::to_vec_named(l1)?;
    let l2_bytes = match l2 {
        Some(map) => rmp_serde::to_vec_named(map)?,
        None => Vec::new(),
    };
    let l1_compressed = compress_payload(&l1_bytes)?;
    let l2_compressed = if l2_bytes.is_empty() {
        Vec::new()
    } else {
        compress_payload(&l2_bytes)?
    };
    let mut out = Vec::with_capacity(FILEMAP_HEADER_LEN + l1_compressed.len() + l2_compressed.len());
    encode_prefix(BlobKind::FileMap, l1.schema_ver, &mut out);
    out.extend_from_slice(&checked_u32_len(l1_bytes.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(l1_compressed.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(l2_bytes.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(l2_compressed.len())?.to_le_bytes());
    out.extend_from_slice(&l1_compressed);
    out.extend_from_slice(&l2_compressed);
    Ok(out)
}

/// Decode the L1 outline, leaving the separately-compressed L2 frame untouched.
pub(crate) fn parse_filemap_l1(path: &Path, bytes: &[u8]) -> Result<FileMapL1, StoreError> {
    let l1 = match envelope_prefix(path, bytes)? {
        Some(_) => Cow::Owned(decompress_payload(path, filemap_envelope(path, bytes)?.l1)?),
        None => Cow::Borrowed(frame_slices(bytes).ok_or_else(|| corrupt_blob(path))?.0),
    };
    Ok(rmp_serde::from_slice(&l1)?)
}

/// Decode the L2 calls; `Ok(None)` when the file carries no call tier.
pub(crate) fn parse_filemap_l2(path: &Path, bytes: &[u8]) -> Result<Option<FileMapL2>, StoreError> {
    let l2 = match envelope_prefix(path, bytes)? {
        Some(_) => {
            let envelope = filemap_envelope(path, bytes)?;
            if envelope.l2.uncompressed_len == 0 && envelope.l2.bytes.is_empty() {
                return Ok(None);
            }
            Cow::Owned(decompress_payload(path, envelope.l2)?)
        }
        None => Cow::Borrowed(frame_slices(bytes).ok_or_else(|| corrupt_blob(path))?.1),
    };
    if l2.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rmp_serde::from_slice(&l2)?))
    }
}

fn encode_single_blob(bytes: &[u8], schema_ver: u16) -> Result<Vec<u8>, StoreError> {
    let compressed = compress_payload(bytes)?;
    let mut out = Vec::with_capacity(SINGLE_HEADER_LEN + compressed.len());
    encode_prefix(BlobKind::Single, schema_ver, &mut out);
    out.extend_from_slice(&checked_u32_len(bytes.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(compressed.len())?.to_le_bytes());
    out.extend_from_slice(&compressed);
    Ok(out)
}

fn single_payload<'a>(path: &Path, bytes: &'a [u8], expected: BlobKind) -> Result<CompressedPayload<'a>, StoreError> {
    let prefix = envelope_prefix(path, bytes)?.ok_or_else(|| corrupt_blob(path))?;
    if prefix.kind != expected {
        return Err(corrupt_blob(path));
    }
    let uncompressed_len = read_u32(path, bytes, 8)?;
    let stored_len = read_u32(path, bytes, 12)?;
    let payload_end = SINGLE_HEADER_LEN
        .checked_add(stored_len)
        .ok_or_else(|| corrupt_blob(path))?;
    if payload_end != bytes.len() {
        return Err(corrupt_blob(path));
    }
    Ok(CompressedPayload {
        uncompressed_len,
        bytes: &bytes[SINGLE_HEADER_LEN..payload_end],
    })
}

fn decode_single_or_legacy<'a>(path: &Path, bytes: &'a [u8], expected: BlobKind) -> Result<Cow<'a, [u8]>, StoreError> {
    match envelope_prefix(path, bytes)? {
        Some(_) => Ok(Cow::Owned(decompress_payload(
            path,
            single_payload(path, bytes, expected)?,
        )?)),
        None => Ok(Cow::Borrowed(bytes)),
    }
}

#[cfg(feature = "documents")]
fn is_current_single_blob(blobs_dir: &Path, hash_hex: &str) -> bool {
    let Ok(Some((path, bytes))) = read_blob_located(blobs_dir, hash_hex, DOC_SUFFIX) else {
        return false;
    };
    let path = path.as_path();
    let Ok(Some(prefix)) = envelope_prefix(path, &bytes) else {
        return false;
    };
    if prefix.kind != BlobKind::Single || prefix.schema_ver != SCHEMA_VER {
        return false;
    }
    let Ok(decoded) = decode_single_or_legacy(path, &bytes, BlobKind::Single) else {
        return false;
    };
    rmp_serde::from_slice::<BlobSchemaPeek>(&decoded).is_ok_and(|peek| peek.schema_ver == SCHEMA_VER)
}

fn is_current_filemap_blob(blobs_dir: &Path, hash_hex: &str) -> bool {
    let Ok(Some((path, bytes))) = read_blob_located(blobs_dir, hash_hex, FM_SUFFIX) else {
        return false;
    };
    let path = path.as_path();
    let Ok(Some(prefix)) = envelope_prefix(path, &bytes) else {
        return false;
    };
    if prefix.kind != BlobKind::FileMap || prefix.schema_ver != SCHEMA_VER {
        return false;
    }
    let Ok(l1) = parse_filemap_l1(path, &bytes) else {
        return false;
    };
    if l1.schema_ver != SCHEMA_VER || l1.extract_epoch < crate::extract::EXTRACT_EPOCH {
        return false;
    }
    match parse_filemap_l2(path, &bytes) {
        Ok(Some(l2)) => l2.schema_ver == SCHEMA_VER,
        Ok(None) => true,
        Err(_) => false,
    }
}

#[cfg(feature = "code-search")]
fn encode_chunk_blob(blob: &crate::chunk::CodeChunkBlob) -> Result<Vec<u8>, StoreError> {
    let bytes = rmp_serde::to_vec_named(blob)?;
    let compressed = compress_payload(&bytes)?;
    let model = blob.embedding_model.as_bytes();
    let model_len = u16::try_from(model.len()).map_err(|_| StoreError::BlobTooLarge)?;
    let digest = chunk_digest_region(&blob.config_digest);
    let mut out = Vec::with_capacity(EPOCH_CHUNK_HEADER_LEN + model.len() + digest.len() + compressed.len());
    encode_prefix(BlobKind::EpochChunk, blob.schema_ver, &mut out);
    out.extend_from_slice(&checked_u32_len(bytes.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(compressed.len())?.to_le_bytes());
    out.extend_from_slice(&blob.embedding_dim.to_le_bytes());
    out.extend_from_slice(&model_len.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(blob.chunks.len())?.to_le_bytes());
    out.extend_from_slice(&checked_u32_len(blob.embeddings.len())?.to_le_bytes());
    out.extend_from_slice(&blob.extract_epoch.to_le_bytes());
    out.extend_from_slice(model);
    out.extend_from_slice(digest);
    out.extend_from_slice(&compressed);
    Ok(out)
}

/// The optional config-digest region that follows the model name in a chunk envelope: exactly
/// [`crate::config::rules::DIGEST_LEN`] bytes, or absent (legacy blobs, or a digest of another
/// length, which is treated as none). The payload length pins down which form a blob uses.
#[cfg(feature = "code-search")]
fn chunk_digest_region(digest: &str) -> &[u8] {
    if digest.len() == crate::config::rules::DIGEST_LEN {
        digest.as_bytes()
    } else {
        &[]
    }
}

/// Length of the fixed header of a chunk envelope of `kind`; `None` for a kind that is not a chunk
/// envelope. The kind byte, not the blob length, says whether the epoch field is there.
#[cfg(feature = "code-search")]
fn chunk_header_len(kind: BlobKind) -> Option<usize> {
    match kind {
        BlobKind::Chunk => Some(CHUNK_HEADER_LEN),
        BlobKind::EpochChunk => Some(EPOCH_CHUNK_HEADER_LEN),
        BlobKind::Single | BlobKind::FileMap => None,
    }
}

/// Parsed fixed + variable header of a chunk envelope, plus where the compressed payload starts.
#[cfg(feature = "code-search")]
struct ChunkHeader {
    peek: ChunkEnvelopePeek,
    uncompressed_len: usize,
    payload_start: usize,
    payload_end: usize,
}

/// Parse a chunk envelope's header. `bytes` need only cover the header (up to `payload_start`);
/// `total_len` is the blob's full length, which pins down whether the optional digest region exists
/// (the payload length is self-describing: legacy blobs end exactly at `model_end + stored_len`).
#[cfg(feature = "code-search")]
fn chunk_header(path: &Path, bytes: &[u8], total_len: usize) -> Result<ChunkHeader, StoreError> {
    let prefix = envelope_prefix(path, bytes)?.ok_or_else(|| corrupt_blob(path))?;
    let header_len = chunk_header_len(prefix.kind).ok_or_else(|| corrupt_blob(path))?;
    let uncompressed_len = read_u32(path, bytes, 8)?;
    let stored_len = read_u32(path, bytes, 12)?;
    let embedding_dim = read_u16(path, bytes, 16)?;
    let model_len = read_u16(path, bytes, 18)? as usize;
    let chunk_count = read_u32(path, bytes, 20)?;
    let embedding_count = read_u32(path, bytes, 24)?;
    if chunk_count > MAX_PEEK_ITEMS || embedding_count > MAX_PEEK_ITEMS {
        return Err(corrupt_blob(path));
    }
    // An envelope written before the epoch was stamped reads as epoch 0: stale, never an error.
    let extract_epoch = if prefix.kind == BlobKind::EpochChunk {
        read_u16(path, bytes, CHUNK_HEADER_LEN)?
    } else {
        0
    };
    let model_end = header_len.checked_add(model_len).ok_or_else(|| corrupt_blob(path))?;
    let legacy_end = model_end.checked_add(stored_len).ok_or_else(|| corrupt_blob(path))?;
    let digest_len = if legacy_end == total_len {
        0
    } else {
        crate::config::rules::DIGEST_LEN
    };
    let digest_end = model_end + digest_len;
    let payload_end = digest_end.checked_add(stored_len).ok_or_else(|| corrupt_blob(path))?;
    if payload_end != total_len {
        return Err(corrupt_blob(path));
    }
    let embedding_model = std::str::from_utf8(bytes.get(header_len..model_end).ok_or_else(|| corrupt_blob(path))?)
        .map_err(|_| corrupt_blob(path))?
        .to_string();
    let config_digest = std::str::from_utf8(bytes.get(model_end..digest_end).ok_or_else(|| corrupt_blob(path))?)
        .map_err(|_| corrupt_blob(path))?
        .to_string();
    Ok(ChunkHeader {
        peek: ChunkEnvelopePeek {
            schema_ver: prefix.schema_ver,
            embedding_dim,
            embedding_model,
            config_digest,
            chunk_count,
            embedding_count,
            extract_epoch,
        },
        uncompressed_len,
        payload_start: digest_end,
        payload_end,
    })
}

#[cfg(feature = "code-search")]
fn chunk_payload<'a>(path: &Path, bytes: &'a [u8]) -> Result<CompressedPayload<'a>, StoreError> {
    let header = chunk_header(path, bytes, bytes.len())?;
    Ok(CompressedPayload {
        uncompressed_len: header.uncompressed_len,
        bytes: &bytes[header.payload_start..header.payload_end],
    })
}

/// Bytes the first read of a chunk sidecar's header asks for: the 30-byte header, a model name and
/// the digest fit in it, so the common sidecar is peeked with one read.
#[cfg(feature = "code-search")]
const CHUNK_PEEK_READ_LEN: usize = 512;

#[cfg(all(feature = "code-search", test))]
thread_local! {
    /// `read` calls a thread made to peek chunk sidecars, so a test can prove how many a peek costs.
    static CHUNK_PEEK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "code-search")]
fn read_counted(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    #[cfg(test)]
    CHUNK_PEEK_READS.with(|reads| reads.set(reads.get() + 1));
    file.read_exact(buf)
}

/// Read only a chunk sidecar's header from disk: the fixed header (28 or 30 bytes by kind), then the
/// model name and digest region it describes, never the compressed payload. `Ok(None)` when the file
/// is missing. Blobs that are not envelopes (legacy raw msgpack) are returned whole, since they have
/// no header to stop at.
#[cfg(feature = "code-search")]
fn read_chunk_header_prefix(path: &Path) -> Result<Option<(Vec<u8>, usize, bool)>, StoreError> {
    use std::io::Read;
    let io_err = |source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(e)),
    };
    let total_len = usize::try_from(file.metadata().map_err(io_err)?.len()).map_err(|_| corrupt_blob(path))?;
    // One read takes the header, the model name and the digest for any realistic model name; a
    // longer one costs a second.
    let mut head = vec![0u8; CHUNK_PEEK_READ_LEN.min(total_len)];
    read_counted(&mut file, &mut head).map_err(io_err)?;
    let Some(prefix) = envelope_prefix(path, &head)? else {
        // Legacy raw blob: no envelope, so read the rest and decode it whole.
        file.read_to_end(&mut head).map_err(io_err)?;
        return Ok(Some((head, total_len, false)));
    };
    let header_len = chunk_header_len(prefix.kind).ok_or_else(|| corrupt_blob(path))?;
    let model_len = read_u16(path, &head, 18)? as usize;
    let want = (header_len + model_len + crate::config::rules::DIGEST_LEN).min(total_len);
    let have = head.len();
    if want > have {
        head.resize(want, 0);
        read_counted(&mut file, &mut head[have..]).map_err(io_err)?;
    } else {
        head.truncate(want);
    }
    Ok(Some((head, total_len, true)))
}

#[cfg(feature = "code-search")]
fn decode_chunk_or_legacy<'a>(path: &Path, bytes: &'a [u8]) -> Result<Cow<'a, [u8]>, StoreError> {
    match envelope_prefix(path, bytes)? {
        Some(_) => Ok(Cow::Owned(decompress_payload(path, chunk_payload(path, bytes)?)?)),
        None => Ok(Cow::Borrowed(bytes)),
    }
}

#[cfg(feature = "code-search")]
fn public_chunk_peek(header: ChunkEnvelopePeek) -> crate::chunk::CodeChunkBlobPeek {
    crate::chunk::CodeChunkBlobPeek {
        schema_ver: header.schema_ver,
        embedding_dim: header.embedding_dim,
        embedding_model: header.embedding_model,
        config_digest: header.config_digest,
        extract_epoch: header.extract_epoch,
        chunks: (0..header.chunk_count).map(|_| serde::de::IgnoredAny).collect(),
        embeddings: (0..header.embedding_count).map(|_| serde::de::IgnoredAny).collect(),
    }
}

thread_local! {
    /// Per-thread `"<pid>.<thread-id>.tmp"` suffix for blob tmp files. The process id and
    /// thread id never change for the lifetime of a worker thread, so we build the string
    /// once and reuse it across every blob write on that thread.
    static TMP_SUFFIX: String = format!(
        "{}.{:?}.tmp",
        std::process::id(),
        std::thread::current().id()
    );
}

/// Atomic write: stream `bytes` to a per-thread-unique tmp file, then POSIX-rename it over
/// `path`. The rename is atomic and safely clobbers any file that raced in, so a reader sees the
/// old file or the whole new one, never a prefix. It is the write of every file whose name does
/// not pin its content (the cache layout's sidecars, markers and admission files), and the
/// replacement path of [`write_blob_bytes`].
pub(crate) fn write_bytes_atomic(path: PathBuf, bytes: &[u8]) -> Result<(), StoreError> {
    use std::fs::OpenOptions;
    use std::io::Write;

    let tmp = TMP_SUFFIX.with(|suffix| path.with_extension(format!("msgpack.{suffix}")));
    {
        let open = || OpenOptions::new().create(true).write(true).truncate(true).open(&tmp);
        let mut f = open()
            .or_else(|error| match (error.kind(), tmp.parent()) {
                // The blob's bucket directory is created by its first writer.
                (std::io::ErrorKind::NotFound, Some(bucket)) => std::fs::create_dir_all(bucket).and_then(|()| open()),
                _ => Err(error),
            })
            .map_err(|source| StoreError::Io {
                path: tmp.clone(),
                source,
            })?;
        f.write_all(bytes).map_err(|source| StoreError::Io {
            path: tmp.clone(),
            source,
        })?;
    }
    if let Err(source) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(StoreError::Io { path, source });
    }
    Ok(())
}

/// Write the content-addressed blob `bytes` at `path` without the tmp-and-rename of
/// [`write_bytes_atomic`], which profiled at over 6% of a cold scan.
///
/// An absent blob is created with `create_new` directly at its final name and written there. A
/// crash or kill mid-write leaves a strict prefix at that name, and no reader accepts one as a
/// blob: every envelope states the length of its payload frames (`BMB1` headers, checked against
/// the file length by `filemap_envelope`, `single_payload` and `chunk_header`), a prefix too short
/// for the magic or the lengths is `CorruptBlob`, and `is_current_filemap_blob` /
/// `is_current_single_blob` reject it, so the verification pass after an unclean shutdown
/// (`scan_evidence::blobs_need_verifying`) finds it and rewrites it. A failed write removes the
/// partial file it created, so a full disk does not leave one behind.
///
/// A blob name is the hash of the source file, not of the blob bytes, so a blob can be rewritten
/// with different bytes (an L2 tier added, a vectorless document upgraded, a stale or torn file
/// repaired). A name that is already taken therefore takes the replacement path: identical bytes
/// are left alone (no write, same inode), anything else goes through [`write_bytes_atomic`], so
/// the replacement is never a torn overwrite of a good blob. Concurrent writers of one name all
/// succeed: one creates it, the others find it taken and either match it or replace it whole.
///
/// What the rename bought and this gives up: a reader in another process that opens the blob while
/// its creator is still writing sees a prefix and reports it corrupt for that read (its caller
/// treats that as damage and goes on without the blob); the blob is whole once the write returns.
pub(crate) fn write_blob_bytes(path: PathBuf, bytes: &[u8]) -> Result<(), StoreError> {
    use std::io::Write;

    let io_error = |path: &Path, source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = match create_new_blob_file(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return replace_blob(path, bytes),
        Err(source) => return Err(io_error(&path, source)),
    };
    if let Err(source) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(io_error(&path, source));
    }
    Ok(())
}

/// Create `path`, failing when it exists, making its bucket directory when that is missing.
fn create_new_blob_file(path: &Path) -> std::io::Result<std::fs::File> {
    let open = || std::fs::OpenOptions::new().write(true).create_new(true).open(path);
    open().or_else(|error| match (error.kind(), path.parent()) {
        // The blob's bucket directory is created by its first writer.
        (std::io::ErrorKind::NotFound, Some(bucket)) => std::fs::create_dir_all(bucket).and_then(|()| open()),
        _ => Err(error),
    })
}

/// The blob name is taken: keep identical bytes, else replace the file whole by rename.
fn replace_blob(path: PathBuf, bytes: &[u8]) -> Result<(), StoreError> {
    if std::fs::read(&path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    write_bytes_atomic(path, bytes)
}

/// Compressed single-map blob encoding (doc tier + resolution tier). Its writers always (re)write,
/// even when a same-schema blob already exists: a vectorless `Deferred` document blob
/// (`embedding_dim: 0`) can later be upgraded to an embedded `Inline` blob for the same content
/// hash, and a resolution blob from an older resolver epoch is replaced, so a schema-only skip would
/// preserve stale state.
fn encode_single_map<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, StoreError> {
    let bytes = rmp_serde::to_vec_named(value)?;
    encode_single_blob(&bytes, SCHEMA_VER)
}

/// [`write_blob_bytes`] for the blob at `path`, latching a write failure on `index_db` and noting a
/// written blob in `presence`.
fn write_tracked(
    index_db: Option<&crate::index::IndexDb>,
    presence: &crate::store_blob_presence::BlobPresence,
    path: PathBuf,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let noted = path.clone();
    #[cfg(test)]
    let written = if index_db.is_some_and(|db| db.fault.take_injected_blob_full()) {
        Err(StoreError::Io {
            path,
            source: std::io::Error::from(std::io::ErrorKind::StorageFull),
        })
    } else {
        write_blob_bytes(path, bytes)
    };
    #[cfg(not(test))]
    let written = write_blob_bytes(path, bytes);
    if let (Err(error), Some(db)) = (&written, index_db) {
        db.record_write_error(error);
    }
    if written.is_ok() {
        presence.note_written(&noted);
    }
    written
}

/// The resolution facts stored for `hash_hex` under `blobs_dir`, as [`Store::read_resolved_by_hex`].
fn read_resolved_blob(
    blobs_dir: &Path,
    hash_hex: &str,
) -> Result<Option<crate::intel::model::FileResolvedRefs>, StoreError> {
    let Some((path, bytes)) = read_blob_located(blobs_dir, hash_hex, RREF_SUFFIX)? else {
        return Ok(None);
    };
    let decoded = decode_single_or_legacy(&path, &bytes, BlobKind::Single)?;
    let refs: crate::intel::model::FileResolvedRefs = rmp_serde::from_slice(&decoded)?;
    check_schema(refs.schema_ver)?;
    if refs.resolve_epoch < crate::intel::model::RESOLVE_EPOCH {
        return Ok(None);
    }
    Ok(Some(refs))
}

/// A detached, `Send` handle on the resolution blobs of one [`Store`]: what a thread that may not
/// borrow the store (the scan's resolve warm-up) needs to read and write them. It reads and writes
/// exactly what [`Store::read_resolved_by_hex`] and [`Store::write_resolved_hex`] do, including
/// latching a failed write on the index handle.
#[derive(Clone)]
pub(crate) struct ResolvedBlobHandle {
    blobs_dir: PathBuf,
    presence: std::sync::Arc<crate::store_blob_presence::BlobPresence>,
    index_db: Option<crate::index::IndexDb>,
}

impl ResolvedBlobHandle {
    /// See [`Store::read_resolved_by_hex`].
    pub(crate) fn read(&self, hash_hex: &str) -> Result<Option<crate::intel::model::FileResolvedRefs>, StoreError> {
        read_resolved_blob(&self.blobs_dir, hash_hex)
    }

    /// See [`Store::write_resolved_hex`].
    pub(crate) fn write(&self, hash_hex: &str, refs: &crate::intel::model::FileResolvedRefs) -> Result<(), StoreError> {
        write_tracked(
            self.index_db.as_ref(),
            &self.presence,
            blob_path(&self.blobs_dir, hash_hex, RREF_SUFFIX),
            &encode_single_map(refs)?,
        )
    }
}

impl Store {
    /// A detached handle on this store's resolution blobs.
    pub(crate) fn resolved_blob_handle(&self) -> ResolvedBlobHandle {
        ResolvedBlobHandle {
            blobs_dir: self.blobs_dir.clone(),
            presence: self.blob_presence.clone(),
            index_db: self.index_db.clone(),
        }
    }
}

/// The blob store's read/write surface: one accessor group per content-addressed tier, all keyed
/// by the source file's content hash under [`Store::blobs_dir`].
impl Store {
    /// [`write_blob_bytes`] for a blob, latching a full disk on the index handle
    /// ([`crate::index::IndexDb::record_write_error`]): a scan that cannot write its blobs cannot
    /// persist its work, and must stop and read partial as it does when an index commit hits a full
    /// disk.
    fn write_blob(&self, path: PathBuf, bytes: &[u8]) -> Result<(), StoreError> {
        write_tracked(self.index_db.as_ref(), &self.blob_presence, path, bytes)
    }

    /// Run `op` on the blob `<hash_hex><suffix>`: its path in this binary's layout first, the other
    /// layout only when that finds nothing (see [`with_located`]). Never stats before `op`.
    pub(crate) fn with_blob<T>(
        &self,
        hash_hex: &str,
        suffix: &str,
        op: impl FnMut(&Path) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        with_located(&self.blobs_dir, hash_hex, suffix, op)
    }

    /// Whether the combined-filemap blob for `hash_hex` is in place, answered from the presence
    /// cache ([`crate::store_blob_presence`]) without a filesystem call when the blob is listed.
    pub fn filemap_blob_present(&self, hash_hex: &str) -> bool {
        self.blob_presence.contains(hash_hex, FM_SUFFIX)
    }

    /// [`Self::filemap_blob_present`] for a document blob.
    #[cfg(feature = "documents")]
    pub fn doc_blob_present(&self, hash_hex: &str) -> bool {
        self.blob_presence.contains(hash_hex, DOC_SUFFIX)
    }

    /// [`Self::filemap_blob_present`] for the code-chunk sidecar.
    #[cfg(feature = "code-search")]
    pub fn chunk_blob_present(&self, hash_hex: &str) -> bool {
        self.blob_presence.contains(hash_hex, CHUNK_SUFFIX)
    }

    pub fn blob_path_fm(&self, hash: &Hash) -> PathBuf {
        let buf = hashing::hex_buf(hash);
        self.blob_path_fm_hex(hashing::hex_str(&buf))
    }

    /// Build the combined-filemap blob path from an already-hex-encoded hash. One blob per
    /// source file holds both the L1 outline and (when extracted) the L2 calls, framed as
    /// `[l1_len: u32 LE][l1 msgpack][l2 msgpack | empty]`. Skips the encode round-trip when
    /// the caller starts from a `FileEntry::hash_hex`.
    pub fn blob_path_fm_hex(&self, hash_hex: &str) -> PathBuf {
        locate_blob(&self.blobs_dir, hash_hex, FM_SUFFIX)
    }

    /// Whether the combined-filemap blob for `hash_hex` decodes as a current one. Reads and decodes
    /// the blob, so it is for the pass after an unclean shutdown, where existing proves nothing
    /// (see [`crate::scan_evidence::blobs_need_verifying`]); every other pass asks only `exists()`.
    pub fn filemap_blob_is_intact(&self, hash_hex: &str) -> bool {
        is_current_filemap_blob(&self.blobs_dir, hash_hex)
    }

    /// [`Self::filemap_blob_is_intact`] for a document blob.
    #[cfg(feature = "documents")]
    pub fn doc_blob_is_intact(&self, hash_hex: &str) -> bool {
        is_current_single_blob(&self.blobs_dir, hash_hex)
    }

    #[cfg(feature = "documents")]
    pub fn blob_path_doc(&self, hash: &Hash) -> PathBuf {
        let buf = hashing::hex_buf(hash);
        self.blob_path_doc_hex(hashing::hex_str(&buf))
    }

    #[cfg(feature = "documents")]
    pub fn blob_path_doc_hex(&self, hash_hex: &str) -> PathBuf {
        locate_blob(&self.blobs_dir, hash_hex, DOC_SUFFIX)
    }

    /// Read the L1 outline from the combined-filemap blob. Deserializes only the L1 slice of
    /// the frame — the trailing L2 bytes are read off disk but never decoded, so the common
    /// outline-only read path (`MapCache` build, `search_symbols`) pays no L2 decode cost.
    pub fn read_l1_by_hex(&self, hash_hex: &str) -> Result<Option<FileMapL1>, StoreError> {
        read_l1_blob_in(&self.blobs_dir, hash_hex)
    }

    /// Read the L2 calls from the combined-filemap blob. Returns `Ok(None)` both when the blob
    /// is absent and when it carries no L2 tier (the file was scanned with `eager_l2 = false`
    /// or L2 extraction failed) — callers escalate via `query::file_outline_l2`.
    pub fn read_l2_by_hex(&self, hash_hex: &str) -> Result<Option<FileMapL2>, StoreError> {
        read_l2_blob_in(&self.blobs_dir, hash_hex)
    }

    /// Whether the combined-filemap blob carries an L2 tier, read from its header without
    /// decompressing or decoding the tier. `false` when the blob is absent or unreadable.
    pub fn has_l2_by_hex(&self, hash_hex: &str) -> bool {
        let Ok(Some((path, bytes))) = read_blob_located(&self.blobs_dir, hash_hex, FM_SUFFIX) else {
            return false;
        };
        match envelope_prefix(&path, &bytes) {
            Ok(Some(_)) => filemap_envelope(&path, &bytes)
                .is_ok_and(|envelope| envelope.l2.uncompressed_len != 0 || !envelope.l2.bytes.is_empty()),
            Ok(None) => frame_slices(&bytes).is_some_and(|(_, l2)| !l2.is_empty()),
            Err(_) => false,
        }
    }

    /// Write the combined-filemap blob for a file. Holds both tiers in one content-addressed blob,
    /// with independently compressed L1 and L2 frames, so the default eager-L2 scan does one
    /// `create_new` + `write` per file (see [`write_blob_bytes`]) without making L1-only reads decompress L2.
    /// `l2 = None` writes an empty L2 frame.
    pub fn write_filemap_hex(&self, hash_hex: &str, l1: &FileMapL1, l2: Option<&FileMapL2>) -> Result<(), StoreError> {
        if is_current_filemap_blob(&self.blobs_dir, hash_hex) {
            return Ok(());
        }
        self.overwrite_filemap_hex(hash_hex, l1, l2)
    }

    /// [`Self::write_filemap_hex`] without the "already current" skip. Needed when identical bytes are
    /// re-extracted under a different grammar (`[languages]` remap): the existing blob is
    /// schema-current but describes the wrong language.
    pub fn overwrite_filemap_hex(
        &self,
        hash_hex: &str,
        l1: &FileMapL1,
        l2: Option<&FileMapL2>,
    ) -> Result<(), StoreError> {
        let bytes = frame_filemap(l1, l2)?;
        self.write_blob(blob_path(&self.blobs_dir, hash_hex, FM_SUFFIX), &bytes)
    }

    /// Write a document blob. Always overwrites (issue #44): this call is only reached after
    /// `cached_doc_is_reusable` rejected the existing blob — e.g. a vectorless `Deferred` blob being
    /// upgraded by an embedded `Inline` re-extraction of the SAME content hash — so the old
    /// schema-only skip could only ever preserve a blob the caller had just decided was inadequate,
    /// leaving it vectorless forever and re-embedding on every entry-less encounter. A `Deferred`
    /// pass cannot downgrade an embedded blob this way, because `cached_doc_is_reusable` accepts any
    /// readable blob when embedding is off (the reuse branch returns before this write).
    ///
    /// Generic over the document type, which the retrieval layer owns (`extract::doc::DocBlobs`).
    #[cfg(feature = "documents")]
    pub fn write_doc_blob<T: serde::Serialize>(&self, hash: &Hash, map: &T) -> Result<(), StoreError> {
        let buf = hashing::hex_buf(hash);
        let placed = blob_path(&self.blobs_dir, hashing::hex_str(&buf), DOC_SUFFIX);
        self.write_blob(placed, &encode_single_map(map)?)
    }

    /// Read the document blob of `hash_hex` as `T`, refusing a blob whose schema version
    /// (`schema_ver` of the decoded value) is not this build's.
    #[cfg(feature = "documents")]
    pub(crate) fn read_doc_blob_by_hex<T: serde::de::DeserializeOwned>(
        &self,
        hash_hex: &str,
        schema_ver: impl FnOnce(&T) -> u16,
    ) -> Result<Option<T>, StoreError> {
        let Some((path, bytes)) = read_blob_located(&self.blobs_dir, hash_hex, DOC_SUFFIX)? else {
            return Ok(None);
        };
        let decoded = decode_single_or_legacy(&path, &bytes, BlobKind::Single)?;
        let map: T = rmp_serde::from_slice(&decoded)?;
        check_schema(schema_ver(&map))?;
        Ok(Some(map))
    }

    /// Refresh a REUSED document blob's mtime to now (best-effort).
    ///
    /// The blob GC keeps an *unreferenced* blob only while its mtime is within `BLOB_GC_GRACE`
    /// (`src/store_gc.rs`). A long-lived document whose content never changes is reused, never
    /// rewritten, so its blob mtime stays frozen at first-write and eventually ages past the grace —
    /// and then a `NoCache` rename's transient entry-less window (issue #44: the remove half drops the
    /// `DocEntry` before the create half re-references the same hash) lets the sweep reap the blob,
    /// forcing a full re-extract + re-embed on the next encounter. Bumping mtime on every reuse keeps
    /// an actively-scanned doc's blob "young", so the grace actually covers those rename windows.
    /// Best-effort: a failure (blob already gone, read-only fs) only forgoes the protection for this
    /// cycle — it never fails the scan.
    #[cfg(feature = "documents")]
    pub fn touch_doc_blob(&self, hash_hex: &str) {
        if let Err(error) = with_located(&self.blobs_dir, hash_hex, DOC_SUFFIX, |path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(std::time::SystemTime::now()))
        }) {
            tracing::debug!(%error, hash = hash_hex, "touch_doc_blob: refreshing mtime failed");
        }
    }

    /// Path of a file's resolution blob (`<hash>.rref.msgpack`) — the per-file code-intelligence
    /// facts (intra-file resolved edges + import/export list). A sibling of the `.fm`/`.doc`
    /// blobs, content-addressed by source hash and stored as compressed single-map msgpack.
    pub fn blob_path_rref_hex(&self, hash_hex: &str) -> PathBuf {
        locate_blob(&self.blobs_dir, hash_hex, RREF_SUFFIX)
    }

    /// Write a file's resolution facts. Always overwrites: the resolve pass writes only after a
    /// cache miss, and a miss includes a current-schema blob from an older
    /// [`crate::intel::model::RESOLVE_EPOCH`], which a schema-only skip would keep forever.
    pub fn write_resolved_hex(
        &self,
        hash_hex: &str,
        refs: &crate::intel::model::FileResolvedRefs,
    ) -> Result<(), StoreError> {
        self.write_blob(
            blob_path(&self.blobs_dir, hash_hex, RREF_SUFFIX),
            &encode_single_map(refs)?,
        )
    }

    /// Read a file's resolution facts. `Ok(None)` when the file has no resolution blob (never
    /// analyzed, or produced no facts) or its blob predates [`crate::intel::model::RESOLVE_EPOCH`].
    /// A schema mismatch surfaces as an error so the second pass recomputes rather than trusting a
    /// stale blob.
    pub fn read_resolved_by_hex(
        &self,
        hash_hex: &str,
    ) -> Result<Option<crate::intel::model::FileResolvedRefs>, StoreError> {
        read_resolved_blob(&self.blobs_dir, hash_hex)
    }

    /// Path of a file's code-chunk sidecar (`<hash>.chunk.msgpack`) — the per-file chunk list +
    /// embeddings that back the semantic code-search tier. A sibling of the `.fm`/`.doc`/`.rref`
    /// blobs, content-addressed by source hash. The msgpack payload is compressed; its embedding
    /// state remains in the plain envelope header for the unchanged-file fast path.
    #[cfg(feature = "code-search")]
    pub fn blob_path_chunk_hex(&self, hash_hex: &str) -> PathBuf {
        locate_blob(&self.blobs_dir, hash_hex, CHUNK_SUFFIX)
    }

    /// Write a file's code-chunk sidecar. Always overwrites: unlike the other content-addressed
    /// blobs, a chunk sidecar's embedding payload varies for the SAME content hash — a `Deferred`
    /// pass writes it chunk-only (`embedding_dim: 0`) and a later `Inline` pass upgrades it in place.
    /// A schema-only skip would keep the unembedded blob. Re-embedding of a genuinely-unchanged file
    /// is prevented upstream by `embed_state_satisfied`, not here.
    #[cfg(feature = "code-search")]
    pub fn write_chunks_hex(&self, hash_hex: &str, blob: &crate::chunk::CodeChunkBlob) -> Result<(), StoreError> {
        let encoded = encode_chunk_blob(blob)?;
        self.write_blob(blob_path(&self.blobs_dir, hash_hex, CHUNK_SUFFIX), &encoded)
    }

    /// Read a file's code-chunk sidecar. `Ok(None)` when the file has no chunk blob (never
    /// chunked, or produced no chunks). A schema mismatch surfaces as an error so the scanner
    /// re-chunks rather than trusting a stale blob.
    #[cfg(feature = "code-search")]
    pub fn read_chunks_by_hex(&self, hash_hex: &str) -> Result<Option<crate::chunk::CodeChunkBlob>, StoreError> {
        let Some((path, bytes)) = read_blob_located(&self.blobs_dir, hash_hex, CHUNK_SUFFIX)? else {
            return Ok(None);
        };
        let decoded = decode_chunk_or_legacy(&path, &bytes)?;
        let blob: crate::chunk::CodeChunkBlob = rmp_serde::from_slice(&decoded)?;
        check_schema(blob.schema_ver)?;
        Ok(Some(blob))
    }

    /// Read a file's code chunks without their embeddings. Same contract as
    /// [`read_chunks_by_hex`](Self::read_chunks_by_hex); backs `code_search` hit hydration.
    #[cfg(feature = "code-search")]
    pub fn read_chunk_texts_by_hex(&self, hash_hex: &str) -> Result<Option<crate::chunk::CodeChunkTexts>, StoreError> {
        let Some((path, bytes)) = read_blob_located(&self.blobs_dir, hash_hex, CHUNK_SUFFIX)? else {
            return Ok(None);
        };
        let decoded = decode_chunk_or_legacy(&path, &bytes)?;
        let blob: crate::chunk::CodeChunkTexts = rmp_serde::from_slice(&decoded)?;
        check_schema(blob.schema_ver)?;
        Ok(Some(blob))
    }

    /// Cheaply read a chunk sidecar's embedding state without decoding the chunk text. Same contract
    /// as [`read_chunks_by_hex`](Self::read_chunks_by_hex) — `Ok(None)` when the file has no chunk
    /// blob, a schema mismatch surfaces as an error — but reads only the plain envelope header (counts,
    /// embedding dim/model, extract epoch, config digest) from disk, never the compressed
    /// chunk/embedding payload. Legacy raw blobs use the prior partial-msgpack decode. Backs the
    /// `embed_state_satisfied` unchanged-file fast path.
    #[cfg(feature = "code-search")]
    pub fn peek_chunk_state(&self, hash_hex: &str) -> Result<Option<crate::chunk::CodeChunkBlobPeek>, StoreError> {
        let placed = blob_path(&self.blobs_dir, hash_hex, CHUNK_SUFFIX);
        let (path, header) = match read_chunk_header_prefix(&placed)? {
            Some(header) => (placed, header),
            None => {
                let located = self.blob_path_chunk_hex(hash_hex);
                match read_chunk_header_prefix(&located)? {
                    Some(header) => (located, header),
                    None => return Ok(None),
                }
            }
        };
        let (bytes, total_len, enveloped) = header;
        let peek = if enveloped {
            public_chunk_peek(chunk_header(&path, &bytes, total_len)?.peek)
        } else {
            rmp_serde::from_slice(&bytes)?
        };
        check_schema(peek.schema_ver)?;
        Ok(Some(peek))
    }
}

#[cfg(test)]
#[path = "store_blob_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "store_blob_write_tests.rs"]
mod write_tests;
