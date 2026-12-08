# basemind-engine fuzz targets

Coverage-guided fuzz targets (cargo-fuzz, libFuzzer) for the decoders of `basemind-engine` that read
bytes someone else wrote: blob envelopes on disk, tool-answer text, config files, persisted records,
paths and queries a caller types, and index archives. The crate is standalone (its own empty
`[workspace]`), needs a nightly toolchain, and is not built in CI.

```sh
cargo install cargo-fuzz
rustup toolchain install nightly
```

## Run a target

From the repository root:

```sh
cargo +nightly fuzz run --fuzz-dir fuzz/engine <target> /tmp/basemind-fuzz/engine/<target> \
  -- -rss_limit_mb=2048 -timeout=5 -max_total_time=600
```

`cargo +nightly fuzz run --fuzz-dir fuzz/engine <target> -- -rss_limit_mb=2048 -timeout=5 -max_total_time=600`
also works: it keeps the corpus in `fuzz/engine/corpus/<target>` instead of `/tmp`.

Corpora live in `/tmp/basemind-fuzz/engine/<target>`. Crashes land in `fuzz/engine/artifacts/<target>/`
(add `-artifact_prefix=/tmp/basemind-fuzz/engine/<target>-artifacts/` after `--` to keep them in
`/tmp`). Replay one with `cargo +nightly fuzz run --fuzz-dir fuzz/engine <target> <crash-file>`; shrink
it with `cargo +nightly fuzz tmin --fuzz-dir fuzz/engine <target> <crash-file>`.

A fuzz build has debug assertions on, so a `debug_assert!` that guards a decoder shows as a crash.

## Targets

Invariants for every target: no panic, no abort, no hang under `-timeout=5`, no allocation beyond the
input times a small factor (`-rss_limit_mb=2048`), and a decode failure is an `Err` or `None`.

| Target               | Input                                                    | What it reaches                                                                                         |
| -------------------- | -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `blob_filemap`       | raw bytes as a `.fm` blob                                | `read_l1_by_hex`, `read_l2_by_hex`, `has_l2_by_hex`, `filemap_blob_is_intact`, the torn-blob check      |
| `blob_chunk`         | raw bytes as a `.chunk` blob                             | `peek_chunk_state` (header peek), `read_chunks_by_hex`, `read_chunk_texts_by_hex`                       |
| `blob_single`        | raw bytes as a `.doc` and a `.rref` blob                 | `doc_blob_is_intact`, `read_resolved_by_hex`                                                            |
| `blob_envelope`      | structured `BMB1` envelope (`EnvelopeInput`)             | every tier and reader above, past the magic and length checks, with torn writes (`cut`)                 |
| `serde_records`      | first byte picks type and format, rest is the record     | `Index`, `FileMapL1/L2`, `FileResolvedRefs`, `CodeChunk*`, `DocTombstone`, `ChunkStamp`, marker, status |
| `wire_decode`        | text                                                     | `wire::decode` (JSON, TOON, `code_grep` row block), then `wire::encode` of what decoded                 |
| `wire_encode_decode` | JSON object                                              | `wire::encode` for every tool, then `wire::decode` of it must succeed                                   |
| `config_toml`        | `basemind.toml` text                                     | `config::parse_str`, globs, language rules, every digest of an accepted config                          |
| `path_inputs`        | first byte picks the operation                           | `RelPath` JSON and msgpack, `normalize_query_path`, `lexical_file`, `contained_file`                    |
| `query_inputs`       | needle, newline, haystack                                | `PathFilter`, glob lists, the `code_grep` regex and trigram prefilter, nucleo fuzzy match, whole-word find |
| `state_files`        | first byte picks the file                                | `workspace.json`, `status.json`, embed progress record, `daemon.pid`, pid probe                         |
| `archive_manifest`   | JSON                                                     | `Manifest` decode, `check_compatible`, `is_blob_name`                                                   |
| `archive_import`     | structured tar (`ArchiveInput`)                          | `import_archive`: manifest limits, entry paths and types, sizes, digests, blob envelopes, staging       |

Cursors (`engine/cursor.rs`), the delta-log framing (`store_file_map_log.rs`), the doc-tombstone and
chunk-stamp codecs, `boot_identity` parsing, glob rules, `clip_line`, the archive path checks and the
migration rule files are crate-private and have no public entry point a target can call without a
workspace. They are covered by the in-tree property tests below instead.

## Seeding

libFuzzer starts from an empty corpus; these seeds get it to the deep code in seconds.

- Blob targets: copy real blobs from a scanned cache. Find them with
  `find <data home> -name '*.fm.msgpack' -o -name '*.chunk.msgpack' -o -name '*.doc.msgpack' -o -name '*.rref.msgpack'`
  and copy a few hundred small ones into the matching corpus directory (`blob_filemap` takes `.fm`,
  `blob_chunk` `.chunk`, `blob_single` `.doc` and `.rref`). Use a build of the same schema version: a
  blob of another schema stops at the version check.
- `blob_envelope` and `archive_import` take structured input (`arbitrary`), so a seed is a byte string
  the derive reads, not a file of the format. Start them empty.
- `serde_records`: prefix each file with a selector byte (`0` index, `1` L1, `2` L2, `3` resolution, `4`
  chunk blob, `5` chunk texts, `6` chunk peek, `7` tombstone, `8` stamp, `9` marker, `10` status; add
  `16` for JSON). Take msgpack from the blobs above after decompressing their frames, and JSON from a
  cache's `workspace.json` and `status.json`.
- `config_toml`: the repository's `basemind.toml`, and every `basemind.toml` under `docs/` and
  `examples/`.
- `wire_decode`: the text of real tool answers (CLI output with `--json`, and the TOON and row-block
  forms the MCP server sends). `wire_encode_decode`: the same JSON.
- `query_inputs`: regexes and globs from the tool docs, one per line, each followed by a newline and a
  sample line of code.
- `archive_manifest`: the `manifest.json` of an archive written by `index_archive::export_archive`.
- `path_inputs`: the selector byte `0`/`1` plus a JSON or msgpack path; `2` plus a user path; `3` plus
  raw path bytes.

## In-tree property tests

The decoders that are crate-private also have proptests, in `*_fuzz_tests.rs` next to the module:

```sh
cargo test -p basemind-engine --features code-search,documents,test-support fuzz_tests
cargo test -p basemind-engine --features code-search -- --ignored fuzz_tests
```

The second command runs the one `#[ignore]`d test, which pins a known torn-blob hole: a chunk blob that
carries a config digest, cut short by exactly the digest length, has the length of a digest-less blob
and reads as whole. It is red until the length rule changes.

## Layout

- `src/bench.rs`: one store over an in-memory blob store, opened once per process.
- `src/envelope.rs`, `src/archive.rs`: structured inputs that build a blob envelope and a tar archive.
- `fuzz_targets/`: one file per target.
