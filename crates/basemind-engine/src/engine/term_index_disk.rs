//! The term index on disk: a cache of [`TermIndex`] next to the file map, so a process that opens an
//! unchanged index reads names back instead of decoding every outline to project them (the 2.4 s
//! floor of `code_symbols` on a large repository).
//!
//! The sidecar holds the projection of every file in path order and nothing else. Which file each
//! record belongs to is not stored: it is the file at that position of the map's own view, and the
//! header's stamp, a digest of every `(path, content hash, language, extract epoch)` of that view and
//! of [`TERM_INDEX_FORMAT`], says the view is the one the records were projected from. Any edit,
//! add, delete or extract-epoch refresh changes the stamp, so a stale sidecar is never read; a file
//! of another format, a truncated or bit-flipped one (a trailing digest covers the whole body) and
//! one whose records are not a projection ([`FileTerms::from_parts`]) are refused alike. Every
//! refusal means "rebuild from the outlines", which is what an index without a sidecar does.
//!
//! Layout, little-endian: magic, `u32` format, 32-byte stamp, `u64` file count, one record per file
//! (`u32` names length, names, `u32` symbol count, one `u32` name end per symbol, one kind code per
//! symbol, `u32` imports length, imports), and the 32-byte digest of everything before it.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::engine::l1_cache::FileIndexView;
use crate::engine::term_index::{FileTerms, Interning, TermIndex};
use crate::extract::SymbolKind;
use crate::version::TERM_INDEX_FORMAT;

const MAGIC: &[u8; 8] = b"BMTERMS\0";
pub(crate) const DIGEST_LEN: usize = 32;
const HEADER_LEN: usize = MAGIC.len() + size_of::<u32>() + DIGEST_LEN + size_of::<u64>();

/// Where [`TERM_INDEX_FORMAT`] 1 stores each kind. Written as an exhaustive match so a new
/// [`SymbolKind`] fails to compile here and gets a code (and a format bump) instead of a silent gap.
fn kind_code(kind: SymbolKind) -> u8 {
    match kind {
        SymbolKind::Function => 0,
        SymbolKind::Method => 1,
        SymbolKind::Struct => 2,
        SymbolKind::Enum => 3,
        SymbolKind::Class => 4,
        SymbolKind::Interface => 5,
        SymbolKind::Trait => 6,
        SymbolKind::Type => 7,
        SymbolKind::Const => 8,
        SymbolKind::Module => 9,
        SymbolKind::Macro => 10,
        SymbolKind::Impl => 11,
        SymbolKind::Namespace => 12,
        SymbolKind::Getter => 13,
        SymbolKind::Setter => 14,
        SymbolKind::Unknown => 15,
        SymbolKind::Field => 16,
        SymbolKind::Variable => 17,
        SymbolKind::EnumVariant => 18,
        SymbolKind::Constructor => 19,
        SymbolKind::Decorator => 20,
        SymbolKind::Heading => 21,
        SymbolKind::Route => 22,
    }
}

/// The kind stored as `code`; `None` for a code no [`kind_code`] writes.
fn kind_of(code: u8) -> Option<SymbolKind> {
    const KINDS: [SymbolKind; 23] = [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Struct,
        SymbolKind::Enum,
        SymbolKind::Class,
        SymbolKind::Interface,
        SymbolKind::Trait,
        SymbolKind::Type,
        SymbolKind::Const,
        SymbolKind::Module,
        SymbolKind::Macro,
        SymbolKind::Impl,
        SymbolKind::Namespace,
        SymbolKind::Getter,
        SymbolKind::Setter,
        SymbolKind::Unknown,
        SymbolKind::Field,
        SymbolKind::Variable,
        SymbolKind::EnumVariant,
        SymbolKind::Constructor,
        SymbolKind::Decorator,
        SymbolKind::Heading,
        SymbolKind::Route,
    ];
    KINDS.get(usize::from(code)).copied()
}

/// The digest naming the view the sidecar's records were projected from.
pub(crate) fn stamp(files: &FileIndexView) -> [u8; DIGEST_LEN] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&TERM_INDEX_FORMAT.to_le_bytes());
    let mut field = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    for (path, meta) in files.iter() {
        field(path.as_bytes());
        field(meta.hash_hex.as_bytes());
        field(meta.language.as_bytes());
        field(&meta.extract_epoch.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&(len as u32).to_le_bytes());
}

fn encode(stamp: &[u8; DIGEST_LEN], terms: &TermIndex) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + DIGEST_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&TERM_INDEX_FORMAT.to_le_bytes());
    out.extend_from_slice(stamp);
    out.extend_from_slice(&(terms.len() as u64).to_le_bytes());
    for (_, file) in terms.iter() {
        let (names, name_ends, kinds, imports) = file.parts();
        put_len(&mut out, names.len());
        out.extend_from_slice(names);
        put_len(&mut out, name_ends.len());
        for end in name_ends {
            out.extend_from_slice(&end.to_le_bytes());
        }
        out.extend(kinds.iter().map(|&kind| kind_code(kind)));
        put_len(&mut out, imports.len());
        out.extend_from_slice(imports);
    }
    let digest = blake3::hash(&out);
    out.extend_from_slice(digest.as_bytes());
    out
}

/// A forward-only reader that refuses to run past the end.
pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// A length-prefixed run of `unit` bytes per element.
    pub(crate) fn counted(&mut self, unit: usize) -> Option<(usize, &'a [u8])> {
        let count = self.u32()? as usize;
        Some((count, self.take(count.checked_mul(unit)?)?))
    }

    fn file(&mut self) -> Option<FileTerms> {
        let (_, names) = self.counted(1)?;
        let (_, ends) = self.counted(size_of::<u32>())?;
        let name_ends: Box<[u32]> = ends
            .as_chunks::<{ size_of::<u32>() }>()
            .0
            .iter()
            .map(|end| u32::from_le_bytes(*end))
            .collect();
        let kinds = self
            .take(name_ends.len())?
            .iter()
            .map(|&code| kind_of(code))
            .collect::<Option<Box<[SymbolKind]>>>()?;
        let (_, imports) = self.counted(1)?;
        FileTerms::from_parts(names.into(), name_ends, kinds, imports.into())
    }
}

/// The stamp a sidecar's leading bytes carry, when they are those of a sidecar of this format.
fn stamp_of(bytes: &[u8]) -> Option<[u8; DIGEST_LEN]> {
    let mut cursor = Cursor(bytes);
    if cursor.take(MAGIC.len())? != MAGIC || cursor.u32()? != TERM_INDEX_FORMAT {
        return None;
    }
    cursor.take(DIGEST_LEN)?.try_into().ok()
}

fn decode(bytes: &[u8], files: &FileIndexView, interning: &Interning<'_>) -> Option<TermIndex> {
    let (body, digest) = bytes.split_at_checked(bytes.len().checked_sub(DIGEST_LEN)?)?;
    if blake3::hash(body).as_bytes() != digest || stamp_of(body)? != stamp(files) {
        return None;
    }
    let mut cursor = Cursor(body.get(MAGIC.len() + size_of::<u32>() + DIGEST_LEN..)?);
    let count = u64::from_le_bytes(cursor.take(size_of::<u64>())?.try_into().ok()?);
    if count != files.len() as u64 {
        return None;
    }
    let mut projected = Vec::with_capacity(files.len());
    for (path, meta) in files.iter() {
        let terms = cursor.file()?;
        projected.push((
            path.clone(),
            interning.adopt(path, &meta.language, meta.extract_epoch, terms),
        ));
    }
    cursor.0.is_empty().then(|| TermIndex::from_files(projected))
}

/// The term index the sidecar at `path` holds for `files`, or `None` when there is no sidecar or
/// it is not exactly a projection of `files`.
pub(crate) fn load(path: &Path, files: &FileIndexView, interning: &Interning<'_>) -> Option<TermIndex> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "term index sidecar unreadable; rebuilding");
            return None;
        }
    };
    let loaded = decode(&bytes, files, interning);
    if loaded.is_none() {
        tracing::debug!(path = %path.display(), "term index sidecar is stale or damaged; rebuilding");
    }
    loaded
}

/// Whether the sidecar at `path` is the one [`write`] would produce for `files`: only its header
/// is read, so a rescan that changed nothing does not rewrite it.
pub(crate) fn is_current(path: &Path, files: &FileIndexView) -> bool {
    use std::io::Read;
    let mut header = vec![0u8; HEADER_LEN];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    read.is_ok() && stamp_of(&header).is_some_and(|written| written == stamp(files))
}

/// Monotonic per-process counter that makes temp-file names unique to a writer.
static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persist `terms` as the sidecar of `files` at `path`, atomically: a reader sees the old file or
/// the new one, never a torn one, and two processes writing at once leave one complete file. Does
/// nothing when `terms` does not cover every file of the view (an outline that did not load), since
/// the stamp would then vouch for a projection the next process, whose blob may load, would not
/// build.
pub(crate) fn write(path: &Path, files: &FileIndexView, terms: &TermIndex) -> std::io::Result<()> {
    if terms.len() != files.len() {
        return Ok(());
    }
    write_atomic(path, &encode(&stamp(files), terms))
}

/// Write `bytes` to `path` through a temp file of a name unique to this call and rename it over
/// `path`, so a reader sees the old file or the new one, never a torn one.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The writer's codes and the reader's table are one mapping, with no gap and no spare code.
    #[test]
    fn kind_codes_round_trip_and_stop_at_the_last_kind() {
        let mut code = 0u8;
        while let Some(kind) = kind_of(code) {
            assert_eq!(kind_code(kind), code, "{kind:?}");
            code += 1;
        }
        assert_eq!(code, 23, "the table holds every kind the writer codes");
        assert_eq!(kind_of(u8::MAX), None);
    }
}
