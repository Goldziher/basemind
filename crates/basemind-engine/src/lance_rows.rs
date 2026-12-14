//! The row and hit types the retrieval lanes share with a host's vector backend.
//!
//! They are plain data — no LanceDB type appears here — so a build without the in-core store (a
//! `memory` or `code-search` build with the `semantic` component, ADR-0064) still names the rows it
//! stages and the hits it reads. The store's own implementation stays in `crate::lance`.

use std::time::{SystemTime, UNIX_EPOCH};

/// How many live content hashes a code search asks for at a time when it filters chunk rows down to
/// the ones the file map still names. A bound, not a cap on the answer: a longer list is read in
/// more than one page.
#[cfg(feature = "code-search")]
pub const CODE_LIVE_PREFILTER: usize = 2_000;

/// One row in the `memory` table. It carries the note's vector and tags, never its text: a row
/// can outlive its note, and the text of a deleted note must not.
#[derive(Debug, Clone)]
pub struct MemoryRow {
    pub scope: String,
    pub key: String,
    pub tags: Vec<String>,
    /// Memory tier: `"group"` (shared) or `"individual"` (per-agent).
    pub visibility: String,
    /// Owner of an individual-tier row; empty string for the group tier.
    pub agent_id: String,
    pub embedding: Vec<f32>,
    /// Microseconds since unix epoch.
    pub created_at: i64,
    pub updated_at: i64,
}

/// A search hit from the `memory` table: which note, and which write of it. The note's text and
/// tags are read from the note itself.
#[derive(Debug, Clone)]
pub struct MemoryHit {
    pub key: String,
    /// The `updated_at` of the note this row was embedded from. A row whose stamp differs from the
    /// note's own was left behind by a newer write and must not be served.
    pub updated_at: i64,
    pub distance: f32,
}

/// One row in the `code_chunks` table.
#[cfg(feature = "code-search")]
#[derive(Debug, Clone)]
pub struct CodeRow {
    /// Hex hash of the source bytes the chunk was cut from: the key the row is replaced, selected
    /// and swept by.
    pub content_hash: String,
    pub chunk_id: String,
    pub symbol: String,
    pub kind: String,
    pub lang: String,
    pub line_start: u32,
    pub line_end: u32,
    pub byte_start: u32,
    pub byte_end: u32,
    pub text: String,
    pub embedding: Vec<f32>,
}

/// A search hit from the `code_chunks` table — a pointer, not a body.
#[cfg(feature = "code-search")]
#[derive(Debug, Clone)]
pub struct CodeChunkHit {
    pub chunk_id: String,
    pub symbol: String,
    pub kind: String,
    pub lang: String,
    pub line_start: u32,
    pub line_end: u32,
    pub byte_start: u32,
    pub byte_end: u32,
    /// L2 distance from the query vector (lower = closer).
    pub distance: f32,
}

/// Convenience: current time as microseconds since unix epoch, saturating on
/// the (effectively impossible) clock-before-epoch case.
pub fn now_micros() -> i64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(dur.as_micros()).unwrap_or(i64::MAX)
}

/// The rows of one memory namespace, by key: the `updated_at` each was embedded from, and the keys
/// that have more than one row (two processes upserting the same note at once).
#[derive(Debug, Default)]
pub struct MemoryStamps {
    pub stamps: ahash::AHashMap<String, i64>,
    pub duplicated: ahash::AHashSet<String>,
}
