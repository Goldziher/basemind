# Documents lane findings (from reading; confirm with the named targets)

## Fixed (with tests)

- HTML memory estimate (`extract/doc_cost.rs`): priced at the larger of the size factor and 768 B per `<`.
- Large email chunking (`extract/doc_guard.rs`): `message/rfc822` counts as text-like, so a large mail is chunked linearly and counted under `docs_degraded`.
- xberg `processing_warnings` surfaced: `FileMapDoc.processing_warnings` (up to 8 lines), `ScanStats.docs_with_warnings`, one DEBUG line per document.
- `snap_start` in `extract/doc_text.rs` binary-searches fenced blocks instead of walking them per chunk.

## Suspected basemind bugs, not fixed

1. `extract/doc.rs:664`, `doc_text.rs` (`build_chunks`, `locate_chunks`) run after `run_guarded` returned, so the extraction timeout does not bound them.
2. `doc.rs:667` applies the chunk cap only after all chunks exist.
3. `scanner_docs_lane.rs:394` `structured_data_over_chunk_cap` divides bytes by `max_characters`; non-ASCII structured data near the cap is skipped wrongly.
4. `scanner_docs_lane.rs:188-230` a document refused by the memory estimate is read and hashed on every scan (not tombstoned).
5. `doc.rs:637` the text/plain retry gets a second full budget and bypasses phase admission.
6. `doc.rs:609` `file_len` falls back to 0 on a failed stat.
7. `doc_text.rs:592-615`, `doc_source.rs:250` chunk offsets saturate at `u32::MAX`.
8. `doc_cost.rs:184` `zip_uncompressed_bytes` trusts the end record's entry count.

## Suspected xberg defects (unmeasured)

1. 50 MiB single-line `Subject:` email: 71 s and 54,115 chunks through the scan; xberg's parse alone is 0.16 s. Compare `xberg_extract` with chunking on and off.
2. `chunking/node_text_trie.rs:47-70` (used from `chunking/page_spans.rs:50-65`): repetitive text is quadratic per chunk. Input: a docx page with 64 short paragraphs plus one `<w:t>` of 20 MB of `a`.
3. Markdown splitter is quadratic in chunks times elements (documented in `doc_guard.rs:3-6`).
