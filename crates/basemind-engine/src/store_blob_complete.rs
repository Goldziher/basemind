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

/// `header` plus the stored frame lengths, `None` when the sum does not fit `usize` (a `u32` field
/// read on a 32-bit target can): such a length is never the length of a blob.
fn envelope_len(header: usize, frames: &[usize]) -> Option<usize> {
    frames.iter().try_fold(header, |total, &frame| total.checked_add(frame))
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
        1 => u32_at(bytes, 12).is_some_and(|stored| SINGLE_HEADER_LEN.checked_add(stored) == Some(bytes.len())),
        // File map: a 24-byte header and two stored frames.
        2 => match (u32_at(bytes, 12), u32_at(bytes, 20)) {
            (Some(l1), Some(l2)) => {
                FILEMAP_HEADER_LEN.checked_add(l1).and_then(|end| end.checked_add(l2)) == Some(bytes.len())
            }
            _ => false,
        },
        3 | 4 => chunk_bytes_complete(prefix[5], bytes),
        // A kind this release does not know: let the decoder report it as corrupt.
        _ => true,
    }
}

/// The first four bytes of every zstd frame, little-endian `0xFD2FB528`.
#[cfg(feature = "code-search")]
pub(crate) const ZSTD_FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Whether a chunk envelope of the digest-less length (`legacy_end`) is whole: its compressed frame
/// starts right after the model name, so the frame magic is there. A digest-bearing blob cut by the
/// digest's length has the same length but holds the digest's text at that offset instead.
/// `total_len` is the file's length; a `head` that ends before the magic and before the file does
/// leaves the question to the full header parse.
#[cfg(feature = "code-search")]
pub(crate) fn digestless_chunk_whole(head: &[u8], frame_start: usize, total_len: usize) -> bool {
    match frame_start.checked_add(ZSTD_FRAME_MAGIC.len()).and_then(|end| head.get(frame_start..end)) {
        Some(magic) => magic == ZSTD_FRAME_MAGIC,
        None => head.len() < total_len,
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
    let Some(model_end) = header.checked_add(model_len) else {
        return false;
    };
    let Some(legacy_end) = model_end.checked_add(stored) else {
        return false;
    };
    (bytes.len() == legacy_end && digestless_chunk_whole(bytes, model_end, bytes.len()))
        || legacy_end.checked_add(crate::config::rules::DIGEST_LEN) == Some(bytes.len())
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
    let Some(model_end) = header.checked_add(model_len) else {
        return false;
    };
    let Some(legacy_end) = model_end.checked_add(stored) else {
        return false;
    };
    (total_len == legacy_end && digestless_chunk_whole(head, model_end, total_len))
        || legacy_end.checked_add(crate::config::rules::DIGEST_LEN) == Some(total_len)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_envelope_length_that_overflows_is_no_length() {
        assert_eq!(envelope_len(16, &[4]), Some(20));
        assert_eq!(envelope_len(24, &[1, 2]), Some(27));
        assert_eq!(envelope_len(24, &[usize::MAX, 1]), None);
        assert_eq!(envelope_len(usize::MAX, &[1]), None);
    }
}
