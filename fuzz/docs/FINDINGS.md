# Documents lane findings (from reading; confirm with the named targets)

## Fixed (with tests)

- HTML memory estimate (`extract/doc_cost.rs`): priced at the larger of the size factor and 768 B per `<`.
- Large email chunking (`extract/doc_guard.rs`): `message/rfc822` counts as text-like, so a large mail is chunked linearly and counted under `docs_degraded`.
- xberg `processing_warnings` surfaced: `FileMapDoc.processing_warnings` (up to 8 lines), `ScanStats.docs_with_warnings`, one DEBUG line per document.
- `snap_start` in `extract/doc_text.rs` binary-searches fenced blocks instead of walking them per chunk.
- Post-extraction chunking (`build_chunks`, `locate_chunks`, `doc_source::chunks`) checks a `ChunkBudget` of `extraction_timeout_secs` between chunks and fails with `DocTimeout`.
- A document over `max_chunks_per_document` builds no embedding text instead of building and discarding it.
- Structured data near the chunk cap is bounded by characters, not bytes (`structured_data_over_chunk_cap`), and a document the memory estimate refused is skipped from its `(size, mtime)` without a read (`unchanged_refusal`).
- The text/plain retry gets only the time the first attempt left and is refused once the document phase budget is spent.
- `zip_uncompressed_bytes` walks the central directory by its recorded byte length, not the end record's entry count.
- A failed stat of a document fails the extraction with the path and error instead of choosing the markdown splitter as if the file were empty.
- `[documents] max_file_bytes` is capped at `u32::MAX` (config validation and schema), so no document's chunk offsets saturate.

## Suspected xberg defects (unmeasured)

1. 50 MiB single-line `Subject:` email: 71 s and 54,115 chunks through the scan; xberg's parse alone is 0.16 s. Compare `xberg_extract` with chunking on and off.
2. `chunking/node_text_trie.rs:47-70` (used from `chunking/page_spans.rs:50-65`): repetitive text is quadratic per chunk. Input: a docx page with 64 short paragraphs plus one `<w:t>` of 20 MB of `a`.
3. Markdown splitter is quadratic in chunks times elements (documented in `doc_guard.rs:3-6`).
