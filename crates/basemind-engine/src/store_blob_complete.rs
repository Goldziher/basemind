//! Whole-blob detection: whether the bytes at a blob's name are a whole blob or the prefix a writer
//! that died mid-`put` left behind.
//!
//! The filesystem [`crate::store_blob_backend::FsBlobStore`] writes a new blob directly at its final
//! name (the scanner's hot path cannot afford a staged temp file and rename), so a crash leaves a
//! strict prefix there. Every envelope states the length of its frames, which makes a prefix
//! recognisable; [`blob_bytes_complete`] gates `get` on it, and the decoder's own checks cover the
//! legacy raw payloads that state no length.

use std::path::Path;

use crate::store::StoreError;
#[cfg(feature = "code-search")]
use crate::store_blob::{CHUNK_HEADER_LEN, EPOCH_CHUNK_HEADER_LEN};
use crate::store_blob::{FILEMAP_HEADER_LEN, SINGLE_HEADER_LEN};

fn u32_at(bytes: &[u8], offset: usize) -> Option<usize> {
    bytes
        .get(offset..offset + 4)
        .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
        .map(|raw| u32::from_le_bytes(raw) as usize)
}

#[cfg(feature = "code-search")]
fn u16_at(bytes: &[u8], offset: usize) -> Option<usize> {
    bytes
        .get(offset..offset + 2)
        .and_then(|raw| <[u8; 2]>::try_from(raw).ok())
        .map(|raw| u16::from_le_bytes(raw) as usize)
}

/// Whether `bytes` is a whole blob rather than the prefix a writer that died mid-`put` left at the
/// blob's name. Every envelope states the length of its frames, so a prefix is recognisable: it is
/// shorter than its own header says it must be. A blob that does not start with the envelope magic
/// is a legacy raw payload, which states no length and is taken as whole.
pub(crate) fn blob_bytes_complete(bytes: &[u8]) -> bool {
    const MAGIC: &[u8; 4] = b"BMB1";
    if !bytes.starts_with(MAGIC) {
        // A whole legacy payload states no length; a prefix of an envelope that died before its
        // magic was even written is still a prefix.
        return !MAGIC.starts_with(bytes);
    }
    let Some(prefix) = bytes.get(..8) else {
        return false;
    };
    match prefix[5] {
        // Single: a 16-byte header and one stored frame.
        1 => u32_at(bytes, 12).is_some_and(|stored| bytes.len() == SINGLE_HEADER_LEN + stored),
        // File map: a 24-byte header and two stored frames.
        2 => match (u32_at(bytes, 12), u32_at(bytes, 20)) {
            (Some(l1), Some(l2)) => bytes.len() == FILEMAP_HEADER_LEN + l1 + l2,
            _ => false,
        },
        3 | 4 => chunk_bytes_complete(prefix[5], bytes),
        // A kind this release does not know: let the decoder report it as corrupt.
        _ => true,
    }
}

/// [`blob_bytes_complete`] for a chunk envelope; its optional config-digest region is inferred from
/// the length, exactly as the chunk header parser infers it.
#[cfg(feature = "code-search")]
fn chunk_bytes_complete(kind: u8, bytes: &[u8]) -> bool {
    let header = if kind == 4 {
        EPOCH_CHUNK_HEADER_LEN
    } else {
        CHUNK_HEADER_LEN
    };
    let (Some(stored), Some(model_len)) = (u32_at(bytes, 12), u16_at(bytes, 18)) else {
        return false;
    };
    let Some(legacy_end) = header.checked_add(model_len).and_then(|end| end.checked_add(stored)) else {
        return false;
    };
    bytes.len() == legacy_end || legacy_end.checked_add(crate::config::rules::DIGEST_LEN) == Some(bytes.len())
}

/// Whether a chunk envelope's leading bytes describe a blob of `total_len`: the prefix a header read
/// returns cannot be measured against its own length, only against the file's. `head` must hold the
/// envelope prefix and the fields `chunk_bytes_complete` reads (32 bytes).
#[cfg(feature = "code-search")]
pub(crate) fn chunk_prefix_complete(head: &[u8], total_len: usize) -> bool {
    let Some(&kind) = head.get(5) else {
        return false;
    };
    let header = if kind == 4 {
        EPOCH_CHUNK_HEADER_LEN
    } else {
        CHUNK_HEADER_LEN
    };
    let (Some(stored), Some(model_len)) = (u32_at(head, 12), u16_at(head, 18)) else {
        return false;
    };
    let Some(legacy_end) = header.checked_add(model_len).and_then(|end| end.checked_add(stored)) else {
        return false;
    };
    total_len == legacy_end || legacy_end.checked_add(crate::config::rules::DIGEST_LEN) == Some(total_len)
}

/// A build without the chunk writer has no chunk envelope to describe; leave the bytes to the
/// decoder.
#[cfg(not(feature = "code-search"))]
fn chunk_bytes_complete(_kind: u8, _bytes: &[u8]) -> bool {
    true
}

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
