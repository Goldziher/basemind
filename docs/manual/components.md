# Components

Heavy engines — the precise import resolvers, embeddings, document extraction — ship as separate
verified helpers instead of inside the core binary (ADR-0063). The core keeps the extraction, the
stack-graph and `locals` resolvers, oxc, retrieval and the daemon; a helper answers one engine's
questions over a versioned protocol.

A helper is an out-of-process child. The core spawns it only when a scan needs it, verifies the
archive against `components.lock.json` before it runs, and kills it on its deadline or memory
ceiling. A crash fails that one batch; the scan carries on with the built-in engine.

## Components today

| Component | Covers | Engine |
|---|---|---|
| `resolver-python` | Import specifiers of Python sources, for the cross-file stitch | ty's module resolver |
| `resolver-rust` | Rust `use` paths, for the cross-file stitch, when `[code_intel] rust_resolver = "rust-analyzer"`; opt in, resident, off by default | rust-analyzer (`ra_ap_*`) |
| `documents` | Markdown, plain text, Jupyter notebooks, Office and OpenDocument files, spreadsheets, email, HTML, XML, MDX, PDF text layers and, with the `ocr` tier, images, HEIC/HEIF photos and scanned PDF pages | xberg (the native Rust PDF engine, not pdfium) + Tesseract + `heifer` |
| `semantic` | Embedding a batch of texts with the presets `[documents] embedding_preset` selects, cross-encoder reranking, named-entity recognition and o200k token counting | xberg |

`documents` answers the extracted text, the chunks and the enrichment of a file: the core stores what
it receives, and the parity test asserts the same text, the same chunks (page ranges included) and the
same enrichment as the built-in path for every covered format, so a scan through the helper writes the
blob the built-in extractor would have written. The document digest carries the helper's
`<component>@<version>` tag when one answered, so installing or updating the helper re-extracts the
documents through it, and a document the helper fails leaves its siblings indexed while the scan
carries on.

A format the helper does not cover — an image in a build without the `ocr` tier, or HEIC/HEIF
without the `heic` tier — is declined, and the built-in extractor answers it. The release build of
the helper carries Tesseract and leptonica, so images and scanned PDF pages get text, and the
pure-Rust `heifer` decoder for HEIC and HEIF, so its archive needs no native library. With
`BASEMIND_TESSDATA_DIR` set, OCR reads the operator's trained data and downloads nothing, exactly as
the core's own tier does. A file the
helper tried and failed to extract — including an answer that arrived past
`[documents] extraction_timeout_secs`, which is not used — is logged with the reason and counted as
a degraded document, and the scan carries on with the built-in text. That fallback can fail too:
when the built-in extraction then times out or rejects the file, the document is not indexed and is
not counted as degraded; the scan reports it as a timed-out or failed document instead. A
spent `[documents] phase_budget_secs` defers the document before either extractor runs. This release
still links xberg in the core; moving the scan pipeline onto the helper is the next slice (#855).

`semantic` answers the vectors of a batch of texts (a query embed is a batch of one), not chunks and
not rows: the core hands it the texts in the order it wants vectors back, and keeps the vector
store, the namespaces and every search. A batch the helper fails is logged with the preset and the
install hint and embedded in process, so a missing or broken helper never fails a scan. The promise
is bit equality with the core's own embedding for a dynamically quantized preset (the `fast` one),
which both sides run one text at a time, with the default CPU execution provider; a preset that is
not dynamically quantized is embedded in batches whose padded width follows the host's `[resources]
embed_batch_size`, and a host that configures CoreML, CUDA or TensorRT in `[resources] onnx_provider`
gets this component's CPU vectors, so the last bits are not promised to match. The helper also answers the vector-store operations over the dataset directory the core
computes (protocol 6), so it opens an existing dataset in place and never re-embeds. Protocol 10 adds
cross-encoder reranking of a search's fused documents, and protocol 11 adds named-entity recognition
(`Ner`, the same ONNX GLiNER backend the core's `documents-ner` tier runs) and o200k token counting
(`Tokenize`, the same xberg tokenizer the `tokenizer` feature links). A `documents` or `slim` build
without `documents-ner` stores the entities the helper answers for `[documents.ner]`, and a build
without `tokenizer` counts tokens through the helper for savings telemetry, `basemind admin eval` and
`basemind admin tokens`; a failed helper keeps the built-in entities and falls back to the in-core
counter or the `bytes / 4` heuristic.

Which store a workspace uses is the deployment's choice (ADR-0065). With
`BASEMIND_COMPONENT_VECTOR_STORE=1` and a repository whose `[components]` does not disable `semantic`,
the workspace's scans write their code and document rows through the helper and every search reads
them back from it; the core opens no dataset of its own. Without the variable the core keeps and
writes its own LanceDB store, so the default path is unchanged.

## `basemind component`

| Command | Job |
|---|---|
| `component list` | Every component the lock names for this machine, its state (`installed`, `available`, `missing`, `corrupt`, `incompatible`), root, size and contracts. Grammars, models and each pinned Tesseract trained data set (`tessdata-<lang>`) appear as data rows pointing at `basemind lang`, `basemind models` and `basemind models prefetch --ocr <lang>`. |
| `component install <name>…` | Download and verify one or more components. `--offline` accepts only a cached or store copy or a bundle; `--from <path>` reads a lock from a file, or a bundle from the `.tar` that `bundle` writes; `--all-for-repo` installs what this repository enables. |
| `component update [<name>…]` | Re-download the locked artifact, replacing the cached copy. With no names, every installed component. |
| `component remove <name>…` | Delete a copy from the writable cache. A read-only store is never touched. |
| `component doctor [<name>…]` | Verify, spawn and handshake each component, including the identity check. Never downloads; exits 1 when one fails. |
| `component prune` | Delete cached objects the lock no longer references. `--older-than-days N` also drops objects unused for N days. |
| `component bundle --out <file>` | Write one deterministic tar carrying the component archives, the lock, and — with `--with-models`, `--with-tessdata`, `--with-grammars` — the model files, trained data and grammar libraries an offline machine needs. `--triple` picks the platforms (host by default), `--components` the components (the repository's set by default), `--all` every component the lock lists. A missing entry is an error naming it. |
| `component install --offline --from <bundle>` | Install a bundle on a machine with no network. The manifest schema, every entry's path, size and SHA-256 and each archive's pairing with the lock are verified before the first write, then each archive through alef's signed install path. A modified byte fails naming the entry and writes nothing. |

Every command takes `--json`. `list` and `doctor` emit a `schema_version` envelope; `bundle` and a
bundle install emit the manifest or the installed files.

## Offline bundles

A bundle is one plain tar: `bundle.json` (schema version, tool version, triples, and each entry's
archive path, size and SHA-256), `components.lock.json`, the component archives, and the data files
the flags ask for. It is deterministic, so two builds over the same inputs produce the same bytes.

```sh
basemind component bundle --out basemind-bundle.tar --all --with-models balanced --with-grammars
basemind component install --offline --from basemind-bundle.tar
```

The archive names in the lock are plain file names, and a bundle entry may only name a path inside
the directory it belongs to: an absolute path, a `..` component or a backslash separator is refused
before anything is written. Component archives go into the component cache, models into the model
cache (`BASEMIND_MODEL_CACHE_DIR`, else `HF_HUB_CACHE`), trained data into `BASEMIND_TESSDATA_DIR`
(else the OCR cache) and grammar libraries into the grammar cache. A grammar bundle is valid only for
the `tree-sitter-language-pack` version it was built with, and the install refuses another. On macOS
the written files have `com.apple.quarantine` cleared after the verified unpack.

## `[components]`

```toml
[components]
install = "auto"          # or "never": a missing component falls back (or fails, below)
on_missing = "fallback"   # or "fail": the scan exits non-zero naming the component
enable = []               # components to install ahead of need (`component install --all-for-repo`)
disable = []              # components never run for this repository
idle_exit_secs = 300      # a helper unused this long is stopped
```

`[components.limits]` sets memory_mb (the resident-set ceiling of one helper) and deadline_secs (the
deadline of one call). Leaving either unset keeps the supervisor's default. `resolver-rust` also
reads `memory_mb` itself, so a workspace load that passes it is abandoned mid-call instead of after
it (see `Rust deep mode` in the resolution manual).

A component is attempted when a scan actually needs it, so a repository with no Python never
downloads the Python resolver. `disable` wins over `enable`; naming one component in both is a
config error. The operator's environment keeps the last word on where a component may come from:
`BASEMIND_OFFLINE`, `BASEMIND_COMPONENT_STORE`, `BASEMIND_COMPONENT_CACHE` and
`BASEMIND_RELEASE_BASE_URL` (see `docs/network.md`).

## When a component is missing

The built-in engine answers, so the scan and every query succeed. `index_status` reports the state
under `components`, with a `hint` naming the install command, and the scan summary says which
precise engine fell back. `on_missing = "fail"` turns that into a nonzero exit instead, for CI that
must not silently lose precision.

Every answer that depends on the fallback says so. The note names the component, the reason and the
fix, and appears wherever the resolution facts are read: `resolution_note` of `code_refs` (callers,
implementations and definition), the coverage of the graph commands, `index_status.resolution_degraded`
and the scan summary. A missing, corrupt or crashed helper ends with
`basemind component install <name>`; a helper killed for passing its memory ceiling or its deadline
ends with the `[components.limits]` key to raise (`memory_mb` or `deadline_secs`) instead, because
installing again would not help.

A scan the daemon serves never waits on a download. Under `install = "auto"` with
`on_missing = "fallback"` the daemon answers that scan from the built-in engine, records the
fallback, installs the component in the background (on its own slot, so it never holds the slot a
scan queues for) and then re-resolves only the indexed files of the languages that component serves
(`resolver-python`: the Python files; `resolver-rust`: the Rust files), so the next query sees the precise engine without a full
rescan. `on_missing = "fail"` is not deferred this way: the workspace keeps installing inline and
fails, as a CLI scan does. The plain CLI keeps installing inline.

## Doctor

`component doctor` is the diagnostic to run first when a helper misbehaves. It checks the archive
size and digest, the manifest and its signature, then spawns the child and sends the `Describe`
handshake; the child's identity and protocol must match the verified manifest. It reports the
cache or store root it used and never reaches the network.
