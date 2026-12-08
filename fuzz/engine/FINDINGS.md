# Engine decoder findings (from reading; confirm with the fuzz targets)

Roughly by severity. Each needs a minimised input from a fuzz run or a failing test before it is fixed.

1. **Torn chunk blob accepted as whole** (`store_blob_complete.rs:75`, `:97`; `store_blob.rs:336-342`, `:957-962`). A chunk blob with the 16-byte config digest, cut by exactly 16 bytes, has the length of a digest-less blob, so it passes `blob_bytes_complete`, `chunk_prefix_complete` and `chunk_header`. `peek_chunk_state` trusts the header and a later full read fails to decompress. Pinned by the ignored test `a_digest_bearing_chunk_blob_cut_by_the_digest_length_is_not_whole`.
2. **Decompression allocation before frame validation** (`store_blob_codec.rs:11`, `:91-105`). `decompress_payload` allocates the header's `uncompressed_len` (up to 512 MiB) through `zstd::bulk::decompress` before the frame is checked.
3. **Forgeable fjall cursors** (`engine/cursor.rs:47-53`, `engine/memory/ops.rs:614-621`). A cursor is a raw key with no authentication and no prefix check; a low forged cursor can list other namespaces and one above the upper bound builds an inverted range. Same shape to check in `engine/memory/mod.rs:282`, `engine/refs/impls.rs:57`, `engine/refs/calls.rs:353-373`.
4. **`DeltaIn::apply` skips header checks** (`store_file_map_log.rs:166-183`, `:249-256`).
5. **`public_chunk_peek` builds oversized vectors** (`store_blob.rs:44`, `:326`, `:403-413`): up to 10M items per count from a header.
6. **Unbounded `std::fs::read` of small state files** (`daemon_lock.rs:269`, `store_layout.rs:337`, `:505`, `embed_progress.rs:78`, `store_gc_budget.rs:477`, `store_lock.rs:460`). `engine/freshness.rs:120 read_bounded` exists to reuse.
7. **Archive import buffers each entry whole** (`index_archive_import.rs:112-117`, `:153-158`; manifest up to 256 MiB).
8. **`normalize_query_path` collapses `..` after stripping the root** (`path.rs:206-216`, `:246-269`).
9. **`RelPath::as_os_str` may be unsound on Windows** (`path.rs:84-87`, `from_encoded_bytes_unchecked` on arbitrary bytes).
10. Hex case mismatch between `BlobTier::parse_file_name` and `is_blob_name`.
11. 32-bit overflow in `store_blob_complete.rs:48`, `:51`.
12. Minor: `toon` `debug_assert!` on encoder failure (`wire.rs:53-61`); a truncated TOON answer decodes as a shorter document (`wire.rs:69-104`); lenient `base64url_decode`; default regex limits on a client pattern in `engine/git/by_path.rs:51`; `entry_name` accepts `a/./b`.
