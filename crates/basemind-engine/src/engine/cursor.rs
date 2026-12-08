//! Opaque pagination cursors for MCP list/search tools.
//!
//! Two backends, one wire shape:
//!
//! * **Fjall-backed** cursors hold the raw last-seen key bytes. On resume the helper
//!   range-scans from just after that key so the next page picks up immediately after the
//!   previous one. The symbol and call rows are keyed by content (ADR-0028), so an edit moves
//!   the edited file's hits in that order: the `references` / `callers` cursor also carries
//!   the generation of the view it was cut from, and is refused as stale once that changes.
//! * **In-memory** cursors hold a `{ offset, snapshot_id }` pair. `snapshot_id` is whatever
//!   the calling tool uses to detect that its view changed between pages — the map-reading
//!   tools use the `cache_generation` AtomicU32, the tools whose list never comes from the boot
//!   placeholder map use `index_generation`, the git-iterator tools derive it from the
//!   first 4 bytes of the HEAD sha. On resume the helper checks the decoded `snapshot_id`
//!   against the current one; on mismatch the response carries `cursor_invalidated = true`
//!   and the caller must restart pagination from the top.
//!
//! Blame tools reuse the in-memory encoder with `snapshot_id = 0` because blame is
//! deterministic per `(suspect_sha, path)` — the `offset` field carries the last returned
//! hunk's `end_line` and there is no invalidation flag.
//!
//! Both encodings are wrapped in a base64url-without-padding `String` so the wire shape
//! is always a single opaque field on the response — clients never look inside.

use crate::engine::error::EngineError;
use serde::{Deserialize, Serialize};

/// Opaque resume token. Pass `cursor` from the previous response's `next_cursor`
/// to fetch the next page.
///
/// Stability guarantee depends on the source:
/// * Fjall-backed tools (`find_references`, `find_callers`, `memory_list`): cursors hold
///   the last key listed. A `references` / `callers` cursor is refused as stale once a file of
///   the view changes content, since that moves the file's hits in the key order.
/// * In-memory tools (`search_symbols`, `list_files`): cursors are valid only
///   for the same in-RAM snapshot. If the cache is swapped (rescan), the
///   response carries `cursor_invalidated = true` and the caller must restart.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
// Inlined, not $ref'd into $defs: a $ref (often with a sibling `description`) is rejected by
// the Anthropic input_schema subset, which silently drops the ENTIRE tool registry (GH #50). ~keep
#[schemars(inline)]
#[serde(transparent)]
pub struct Cursor(pub String);

impl Cursor {
    /// Encode the raw last-seen key bytes from a Fjall scan as an opaque cursor.
    pub(crate) fn encode_fjall(last_key: &[u8]) -> Self {
        Cursor(base64url_encode(last_key))
    }

    /// Decode a Fjall cursor back into the raw key bytes.
    pub(crate) fn decode_fjall(&self) -> Result<Vec<u8>, EngineError> {
        base64url_decode(&self.0).map_err(|e| EngineError::invalid_argument(format!("invalid cursor: {e}")))
    }

    /// Encode an in-memory (offset, snapshot_id) cursor. `pub(crate)` so the
    /// integration-test scaffolding in `lib.rs::testing` can forge cursors with arbitrary
    /// `snapshot_id` values to exercise the `cursor_invalidated` path.
    pub(crate) fn encode_in_memory(offset: u64, snapshot_id: u32) -> Self {
        Self::encode_in_memory_at(offset, snapshot_id, None)
    }

    /// Encode an in-memory cursor that also names the history segment it points into: the file a
    /// symbol history walk has followed back to, its definition there, and the commit that moved it
    /// into that name. A tool whose list crosses a rename carries it so the next page reads the same
    /// file; every other tool leaves it out and the payload is byte-identical to
    /// [`Cursor::encode_in_memory`].
    pub(crate) fn encode_in_memory_at(offset: u64, snapshot_id: u32, segment: Option<Segment>) -> Self {
        let payload = InMemCursor {
            o: offset,
            s: snapshot_id,
            g: segment,
        };
        let bytes = rmp_serde::to_vec(&payload).expect("encode in-memory cursor never fails");
        Cursor(base64url_encode(&bytes))
    }

    /// Decode an in-memory cursor back into `(offset, snapshot_id)`.
    pub(crate) fn decode_in_memory(&self) -> Result<(u64, u32), EngineError> {
        self.decode_in_memory_at()
            .map(|(offset, snapshot, _)| (offset, snapshot))
    }

    /// [`Cursor::decode_in_memory`] with the history segment a symbol walk carried, if any.
    pub(crate) fn decode_in_memory_at(&self) -> Result<(u64, u32, Option<Segment>), EngineError> {
        let bytes =
            base64url_decode(&self.0).map_err(|e| EngineError::invalid_argument(format!("invalid cursor: {e}")))?;
        let payload: InMemCursor = rmp_serde::from_slice(&bytes)
            .map_err(|e| EngineError::invalid_argument(format!("invalid in-memory cursor payload: {e}")))?;
        Ok((payload.o, payload.s, payload.g))
    }
}

#[derive(Serialize, Deserialize)]
struct InMemCursor {
    o: u64,
    s: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    g: Option<Segment>,
}

/// The file and definition a paged history is reading at, when it may be a different file from the
/// one the call started on: after a file rename or a definition moved to another file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Segment {
    /// The file whose history this page continues.
    pub path: crate::path::RelPath,
    /// The definition's name there (it may have been renamed by the move).
    pub name: String,
    /// The definition's kind as the walk pinned it.
    pub kind: Option<String>,
    /// Position among the same-named, same-nesting definitions, as `Picked::occurrence` counts.
    pub occurrence: u64,
    /// The definition's signature, its container's qualified name and its position among the
    /// same-signature definitions of that container.
    pub signature: Option<(String, Option<String>, u64)>,
    /// The commit that introduced this name (a file rename or a definition moved in): skipped by
    /// the walk, so the move itself is not reported as an introduction.
    pub anchor: Option<String>,
}

/// Compute the exclusive upper bound for a prefix scan: increment the last byte that
/// isn't `0xFF`, dropping trailing `0xFF` bytes. Returns `None` when the prefix is all
/// `0xFF` (the upper bound is "past the end of the keyspace" — use unbounded then).
#[cfg(any(test, feature = "memory"))]
pub(crate) fn prefix_upper_bound(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut out = prefix.to_vec();
    while let Some(last) = out.last_mut() {
        if *last == 0xFF {
            out.pop();
            continue;
        }
        *last += 1;
        return Some(out);
    }
    None
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(B64URL[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64URL[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64URL[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(B64URL[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(B64URL[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64URL[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

fn base64url_decode(s: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = s.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err("non-base64url byte"),
        };
        buf = (buf << 6) | (v as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    // A cursor is only ever what `base64url_encode` wrote: a lone trailing sextet or set bits past
    // the last whole byte name no byte string, so the text is not one of ours.
    if bits >= 6 || buf != 0 {
        return Err("non-canonical base64url");
    }
    Ok(decoded)
}

/// The error for a cursor that outlived the index or history it was cut from.
pub(crate) fn stale_cursor(tool: &str) -> EngineError {
    EngineError::invalid_argument(format!(
        "`{tool}`: the index or git history changed since this cursor was issued, so it no longer points \
         into the list. Call again without `cursor`."
    ))
}

/// The refusal for a cursor of a paged git walk issued on the other source of commits: the live walk
/// before the git-history index came up, or the index before it fell back to the live walk. The two
/// order commits that a sync appended differently, so the offset may skip or repeat commits.
pub(crate) fn walk_switched(tool: &str) -> EngineError {
    EngineError::invalid_argument(format!(
        "`{tool}`: the git-history index came up (or stopped answering) since this cursor was issued, and \
         it orders commits differently from the live walk, so the cursor no longer points into the list. \
         Restart the walk: call again without `cursor`."
    ))
}

/// Refuse `limit: 0`: it returns an empty page whose cursor points back at the same position.
pub(crate) fn reject_zero_limit(tool: &str, limit: Option<u32>) -> Result<(), EngineError> {
    if limit == Some(0) {
        return Err(EngineError::invalid_argument(format!(
            "`{tool}`: `limit` must be at least 1; omit it for the default page size."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_roundtrip_random_lengths() {
        for len in 0..32usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37)).collect();
            let encoded = base64url_encode(&bytes);
            let decoded = base64url_decode(&encoded).expect("decode roundtrips");
            assert_eq!(bytes, decoded, "len={len}");
        }
    }

    #[test]
    fn base64url_rejects_invalid_chars() {
        assert!(base64url_decode("**").is_err());
    }

    #[test]
    fn base64url_rejects_padding_and_non_canonical_tails() {
        let encoded = base64url_encode(b"ab");
        assert!(base64url_decode(&encoded).is_ok());
        assert!(
            base64url_decode(&format!("{encoded}=")).is_err(),
            "padding is never emitted"
        );
        assert!(base64url_decode("YW=I").is_err(), "padding inside the text");
        assert!(base64url_decode("Y").is_err(), "a lone sextet");
        assert!(base64url_decode("YR").is_err(), "set bits past the last byte");
    }

    #[test]
    fn fjall_cursor_roundtrip() {
        let key = b"\x00\x01\x02\xFFabc";
        let c = Cursor::encode_fjall(key);
        let decoded = c.decode_fjall().expect("decode");
        assert_eq!(decoded, key);
    }

    #[test]
    fn in_memory_cursor_roundtrip() {
        let c = Cursor::encode_in_memory(42, 7);
        let (offset, snapshot_id) = c.decode_in_memory().expect("decode");
        assert_eq!(offset, 42);
        assert_eq!(snapshot_id, 7);
    }

    /// A cursor from before the payload carried a history segment decodes with none, not an error.
    #[test]
    fn an_old_format_cursor_decodes_without_a_segment() {
        let c = Cursor::encode_in_memory(42, 7);
        assert_eq!(c.decode_in_memory_at().expect("decode"), (42, 7, None));
    }

    /// The segment a symbol history follows a rename or move into survives the wire.
    #[test]
    fn a_cursor_carrying_a_history_segment_roundtrips() {
        let segment = Segment {
            path: crate::path::RelPath::from("src/lib.rs"),
            name: "stable".to_string(),
            kind: Some("function".to_string()),
            occurrence: 1,
            signature: Some(("fn stable()".to_string(), Some("A".to_string()), 0)),
            anchor: Some("abc123".to_string()),
        };
        let c = Cursor::encode_in_memory_at(3, 7, Some(segment.clone()));
        assert_eq!(
            c.decode_in_memory_at().expect("decode"),
            (3, 7, Some(segment)),
            "the file, name and anchor the walk stopped on come back"
        );
    }

    #[test]
    fn prefix_upper_bound_increments_last_byte() {
        assert_eq!(prefix_upper_bound(b"prefix\x01"), Some(b"prefix\x02".to_vec()));
    }

    #[test]
    fn prefix_upper_bound_strips_trailing_ff() {
        assert_eq!(prefix_upper_bound(b"ab\xFF\xFF"), Some(b"ac".to_vec()));
    }

    #[test]
    fn prefix_upper_bound_all_ff_returns_none() {
        assert_eq!(prefix_upper_bound(&[0xFF, 0xFF]), None);
    }
}

#[cfg(test)]
#[path = "cursor_fuzz_tests.rs"]
mod fuzz_tests;
