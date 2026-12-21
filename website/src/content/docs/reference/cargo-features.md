---
title: Cargo features
description: Every Cargo feature of the basemind and basemind-engine crates, what it adds, what it implies and whether the full feature enables it.
---

Default features are off: `cargo install basemind --locked` builds the code map and the git tools
only. Prebuilt downloads (GitHub releases, Homebrew, npm, pip) are built with `full`. This page lists
every feature of the `basemind` crate and of `basemind-engine`; the
[configuration reference](/reference/configuration/#cargo-features) shows the install commands.

## The `basemind` crate

"In `full`" means `--features full` turns the feature on, directly or through another feature.

| Feature | Implies | Adds | In `full` |
|---|---|---|---|
| `documents` | `embed-presets`, `tokenizer` | The document collection: doc blobs and entries, routing, and the keyword search lane. The extraction pipeline (PDF text layers, Office formats, spreadsheets, email, HTML, XML, Markdown/MDX, notebooks) is the `intelligence` tier; with it the documents are chunked, enriched and embedded in core, and without it a `documents` component extracts them and `docs_search` ranks by keyword (ADR-0064). No OCR and no named-entity recognition. | yes |
| `documents-ocr` | `documents`, `intelligence` | Tesseract OCR for raster images and PDFs with no text layer, in core. It compiles leptonica and tesseract from source with cmake. | yes |
| `documents-heic` | `documents-ocr` | HEIC and HEIF photos, decoded through the pure-Rust `heifer` decoder and then OCR'd like any raster image. Links no native HEIC library. | yes |
| `documents-ner` | `documents`, `intelligence` | ONNX named-entity recognition: `[documents.ner]` and the `entity` filter of `docs_search`. A build without it asks an installed `semantic` component, and falls back to no entities when neither answers. | yes |
| `documents-ocr-paddle` | `documents-ocr` | PaddleOCR as an extra OCR stage. Source builds only; not in the published binaries. | no |
| `code-search` | `embed-presets` | Hybrid code search over indexed chunks: vector, BM25 and exact-symbol lanes (`code_search`, `basemind code chunk`, `basemind code context` seeds). The chunks' index and lexical lanes are in the core; embeddings and the dataset come from the `semantic` component (ADR-0064, ADR-0065), or from `intelligence` when it is also enabled. | yes |
| `code-intel-lua` | none | Lua reference resolution through the EmmyLua analyzer (`emmylua_code_analysis`): locals, upvalues, parameters and in-file globals. Tree-sitter `locals` is the fallback. Selected by `[code_intel] lua_resolver`. | no |
| `code-intel-solidity` | none | Solidity reference resolution through Slang's binding graph (`slang_solidity`). Tree-sitter is the fallback. Selected by `[code_intel] solidity_resolver`. | yes |
| `memory` | `embed-presets` | Shared memory notes (`memory_save`, `memory_search`). The notes' index and lexical lane are in the core; embeddings and the dataset come from the `semantic` component (ADR-0064, ADR-0065), or from `intelligence` when it is also enabled. | yes |
| `embed-presets` | none | The embedding preset table alone: model identity, dimension and query prefix, with no ONNX runtime. Enabled by `documents`, `memory`, `code-search` and `intelligence`; it is what lets a build name the vector space a `semantic` helper embeds into. | yes, through `memory` and `intelligence` |
| `comms` | none | Agent-to-agent comms: threads, per-agent inboxes and the `agent_post`, `agent_inbox` and `agent_threads` tools, the `basemind agent` and `workspace` commands, and the daemon's HTTP front-end. | yes |
| `code-intel` | `code-intel-js`, `code-intel-stack`, `code-intel-python`, `code-intel-graphql`, `code-intel-php`, `code-intel-ruby`, `code-intel-proto`, `code-intel-starlark`, `code-intel-solidity` | Precise, import-resolved references for JavaScript and TypeScript (oxc), Python and Java (stack graphs), and the GraphQL, PHP, Ruby, Protocol Buffers, Starlark and Solidity resolvers below. See [Reference resolution](/manual/resolution/). | yes |
| `code-intel-js` | none | Scope- and import-resolved JavaScript and TypeScript `code_refs` (oxc). | yes, through `code-intel` |
| `code-intel-stack` | none | Stack-graph resolution of Python and Java references. | yes, through `code-intel` |
| `code-intel-python` | `code-intel-stack` | Python import resolution through the ty module resolver: `src` layout, namespace and stub-only packages, and a project nested in a monorepo. Adds salsa and ruff's parser to the binary. | yes, through `code-intel` |
| `code-intel-graphql` | `code-intel-stack` | GraphQL schema and document references resolved over `apollo-compiler`'s parser, joined across the files of a schema root. | yes, through `code-intel` |
| `code-intel-starlark` | `code-intel-stack` | Starlark names resolved by `starlark_syntax` ahead of the stack-graph rules, which stay the fallback. | yes, through `code-intel` |
| `code-intel-proto` | `code-intel-stack` | Protocol Buffers references resolved across files by `protox-parse`; the stack-graph rules stay the fallback. | yes, through `code-intel` |
| `code-intel-php` | `code-intel-stack` | PHP names resolved by mago's names tier, joined across files through composer's PSR-4 roots. | yes, through `code-intel` |
| `code-intel-ruby` | `code-intel-stack` | Ruby references resolved on the `ruby-prism` parser, joined across files through Zeitwerk autoload paths; tree-sitter `locals` stays the fallback. | yes, through `code-intel` |
| `code-intel-ty` | `code-intel-stack` | Python names resolved by ty: `[code_intel] python_resolver = "hybrid" \| "ty"`. Not part of `code-intel` or `full` until the release binary's size is measured with it. | no |
| `intelligence` | `embed-presets` | The in-process retrieval stack: xberg with its ONNX runtime and format readers (PDF, Office, spreadsheets, email, HTML, XML), LanceDB, the core's own embedder, cross-encoder and document extraction. `documents`, `memory` and `code-search` use it when it is on and a component otherwise. | yes |
| `tokenizer` | none | The o200k token counter behind `basemind admin tokens` and the savings estimate, without the vector-store dependencies. Enabled by `documents`. A build without it asks an installed `semantic` component, then falls back to `bytes / 4`. | yes, through `documents` |
| `profiling` | none | `BASEMIND_TRACE=<path>` writes the engine's spans as a Chrome trace for Perfetto. Records span names, timing and thread names only. A diagnostic, never part of `full`. See [Chrome trace file](/manual/trace-file/). | no |
| `otel` | none | OpenTelemetry export of the engine's spans and a small metric set, over OTLP HTTP/protobuf or a JSON Lines file. A build without it contains no OpenTelemetry code. Never part of `full`. See [Observability](/reference/observability/). | no |
| `system-allocator` | none | The system allocator instead of mimalloc, for leak checking only. Never shipped. | no |
| `test-support` | none | Helpers that the tests of dependent crates use. Not for production builds. | no |
| `bundle-semantic` | `intelligence`, `code-search`, `memory`, `documents-ner`, `tokenizer` | The `semantic` helper's in-core stack linked in-process, for parity tests and distributors (epic #843). `slim` answers through the helper instead. | yes |
| `bundle-documents` | `documents`, `documents-ocr`, `documents-heic`, `intelligence` | The `documents` helper's in-core stack linked in-process: extraction, OCR and HEIC. `slim` answers through the helper instead. | yes |
| `bundle-resolver-python` | `code-intel-python` | ty's module resolver linked in-process, the parity baseline for `resolver-python`. `slim` answers through the helper instead. | yes |
| `full` | see the "In `full`" column | The three `bundle-*` sets plus `comms`, `code-intel`, `code-intel-scip` and `sql-ast`: every engine linked in-process for parity tests and distributors. | not applicable |

`documents` alone includes neither OCR nor NER. Without `documents-ocr`, raster images are not indexed
as documents and a PDF with no text layer is indexed with no text, with a warning naming the file and
the feature. Without `documents-ner`, a `docs_search` call with `entity` returns an error naming the
feature. Without `code-search`, `code_search` is not served.

## The `basemind-engine` crate

The engine has the same retrieval, document and code-intel features under the same names, with the
same implications, so an embedder selects exactly what it needs. See
[Embedding basemind-engine](/reference/embedding/).

| Feature | Adds |
|---|---|
| `documents`, `documents-ocr`, `documents-ocr-paddle`, `documents-heic`, `documents-ner` | Text extraction from PDFs, Office files, email, HTML and images, as above. |
| `code-search` | Semantic search over code chunks: embeddings and a vector store. |
| `memory` | The shared memory notes store. |
| `code-intel` and its parts (`code-intel-js`, `-stack`, `-python`, `-graphql`, `-php`, `-ruby`, `-proto`, `-starlark`, `-solidity`) | Import-resolved navigation. |
| `intelligence`, `tokenizer` | The shared retrieval and token-counting dependencies. |
| `comms` | The daemon-hosted code paths: the shared outline cache and the scan queue. The daemon itself lives in the `basemind` crate. |
| `unstable-internals` | Shows the engine's internal modules in the documentation and in semver checks. They carry no compatibility promise; the supported surface is `basemind_engine::api`. The `basemind` crate enables it. |
| `test-support` | Helpers that tests of dependent crates use. |

The engine never depends on `rmcp`, `clap` or `hyper`, and it has no `full`, `otel`, `profiling` or
`system-allocator` feature.
