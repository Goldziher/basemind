# Document-lane fuzzing

Local cargo-fuzz crate for the documents lane: xberg extraction as basemind drives it. It needs a
nightly toolchain and is never built in CI (the `fuzz/` directory is excluded from the workspace).

## Targets

| Target | What it drives | Invariants |
| --- | --- | --- |
| `docs_scan_file` | A mutated document through the engine's `scan`, twice: routing, the memory estimate, extraction under the per-file budget, chunking, persistence, tombstoning. | No panic or abort; the scan ends inside the extraction budget (a timeout is a finding); the second scan of the same bytes settles the same way (indexed then unchanged, failed then tombstoned, a skip repeated); scan counters agree (`docs_with_warnings <= docs_degraded <= docs_indexed`). |
| `docs_chunking` | Extracted-text-shaped input (a 4 MiB single line, a header-only email, HTML nested to 50,000 levels, repeated units) through `linear_chunk_spans` and through `extract_doc` of a file holding it. | Linear spans ordered, gap-free, inside the window; chunk byte and line ranges never run backwards; extraction inside its budget; the same bytes give the same document or the same error twice. |
| `xberg_extract` | xberg's `extract` called directly on the same documents as `docs_scan_file`, once with its markdown chunker on and once off. | No panic or abort; each call inside its budget; the same bytes give the same text twice. A fault here is xberg's, a fault only in `docs_scan_file` is basemind's. |

`docs_scan_file` and `xberg_extract` read `[format][label][flags]` and a payload (`DocInput::decode`):
the format byte picks one of fifteen formats (pdf, docx, xlsx, pptx, html, eml, msg, rtf, epub, csv, md,
ipynb, png, jpeg, plain), the label byte names the file for another format (`0xFF`: its own), and flag
bit 0 makes the payload the document itself. Without it the payload drives up to six structural
mutations of the format's built-in valid document: byte flips, truncation, duplicated chunks, zip
central-directory edits, long single-byte runs and deeply nested tags.

## Run

From the repository root:

```sh
bash fuzz/docs/seed.sh
cargo +nightly fuzz run --fuzz-dir fuzz/docs docs_scan_file /tmp/basemind-fuzz/docs/docs_scan_file -- -rss_limit_mb=2048 -timeout=30 -max_total_time=600
cargo +nightly fuzz run --fuzz-dir fuzz/docs docs_chunking /tmp/basemind-fuzz/docs/docs_chunking -- -rss_limit_mb=2048 -timeout=30 -max_total_time=600
cargo +nightly fuzz run --fuzz-dir fuzz/docs xberg_extract /tmp/basemind-fuzz/docs/xberg_extract -- -rss_limit_mb=2048 -timeout=30 -max_total_time=600
```

Passing the corpus directory after the target makes libFuzzer read and grow `/tmp/basemind-fuzz/docs/<target>`
instead of `fuzz/docs/corpus/<target>`. A crash lands in `fuzz/docs/artifacts/<target>/`; reproduce it with
`cargo +nightly fuzz run --fuzz-dir fuzz/docs <target> <artifact>`.

The fuzz lock is separate and resolves xberg's `main` afresh. To fuzz the revision the engine is locked
to, pin it after the first build:

```sh
cargo update --manifest-path fuzz/docs/Cargo.toml -p xberg --precise "$(grep -m1 'xberg-io/xberg' Cargo.lock | sed 's/.*#//;s/"//')"
```

## Seeds

`seed.sh [corpus-root]` writes real documents under 200 KB from `/tmp/basemind-docs-corpus` and
`/tmp/xberg-fuzz` into `/tmp/basemind-fuzz/docs/docs_scan_file` and `/tmp/basemind-fuzz/docs/xberg_extract`
(with the envelope header, flag bit 0 set), and creates `/tmp/basemind-fuzz/docs/docs_chunking`, which
the fuzzer fills. The built-in documents need no seed.

## Notes

- `docs_scan_file` opens a store and scans per input with the build's local retrieval stack, so it runs at
  a few inputs a second. It sets `documents.embed = false` and `code_search.embed = false`: the embedder
  is not under test and would dominate the time.
- The extraction budget is 20 s in every target, under libFuzzer's `-timeout=30`. A document that hits it
  fails the run instead of being tombstoned quietly, because a slow input is the finding.
- Findings and the suspected defects behind them are listed in `FINDINGS.md`.
