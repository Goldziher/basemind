# Architecture

basemind is one Rust crate, `basemind`, that builds one binary (`basemind`) and exposes its CLI and
MCP adapter as a library; it sits on the published `basemind-engine` crate (ADR-0039). The binary serves three roles: `basemind scan` indexes
a workspace, the daemon (`basemind comms daemon`, auto-spawned; singleton per user) is the sole
writer managing a machine-global cache and hosts the MCP router over one shared read stack per
workspace, and `basemind serve` is a thin stdio relay that ensures the daemon and pumps bytes to it
(HTTP-native clients dial the daemon directly). `serve` needs the `comms` feature; the one-shot CLI
(`basemind code …`, `git …`) opens the store itself and does not.

The Cargo workspace has more members under `crates/` than the binary's own crates. `basemind-agents`
is the agent-launch provider layer (see [Agent launch](#agent-launch)). `stack-graphs`,
`tree-sitter-graph`, `tree-sitter-stack-graphs` and `lsp-positions` are a tree-sitter-0.26 fork of
the upstream stack-graphs project, maintained in-tree because upstream targets an older
tree-sitter. The fork root-caused and fixed two upstream panics and drops the C-FFI, serde,
sqlite, and visualization modules basemind doesn't use. It backs the Python/Java half of the
code-intelligence tier (see [Code intelligence](#code-intelligence-precise-resolution) below).
`basemind-component-protocol` is a component's vocabulary (ADR-0063); the components shipped today
are `basemind-component-resolver-python` (ty's module resolver), `basemind-component-documents`
(the document tier's text extraction, #855) and `basemind-component-semantic` (the retrieval tier's
vector computation and vector store, #857, #854), and `basemind-component-conformance` drives any
component binary through the producer contract ([components-conformance.md](components-conformance.md)).

> This document describes the system as-built. For *why* a given decision was made and which
> alternatives were rejected, see the Architecture Decision Records in [`adr/`](adr/README.md).

```text
                    ┌─────────────┐
                    │ basemind    │
                    │ scan        │
                    └─────┬───────┘
                          │ extraction results over IPC (UDS)
                          ▼
        ┌──────────────────────────────────────┐
        │  basemind daemon (singleton)         │
        │                                      │
        │  ┌─────────┐ ┌─────────────┐         │
        │  │ Fjall   │ │ LanceDB     │         │
        │  │ writer  │ │ writer      │         │
        │  └─────────┘ └─────────────┘         │
        │  sole writer per machine; hosts the  │
        │  MCP router + one shared read stack  │
        │  per workspace                       │
        └────┬─────────────────────────┬───────┘
             │ <cache>/cache/          │ streamable HTTP (opt-in)
             │ workspaces/<key>/       │ and the stdio relay
   ┌─────────▼──────┐                  │
   │ Content-addr   │                  │
   │ msgpack blobs  │       ┌──────────┴───────────────┐
   │ (cache/blobs,  │       │ basemind serve           │
   │ machine-wide,  │       │ (stdio relay, one per    │
   │ deduped)       │       │ client session)          │
   └────────────────┘       └──────────┬───────────────┘
                                       │ MCP stdio
                                       ▼
                            ┌──────────────────────┐
                            │ AI coding agents     │
                            │ (Claude Code, etc.)  │
                            └──────────────────────┘
```

## Source layout

The code is two crates (ADR-0039). `crates/basemind-engine` holds the stores, the scan pipeline, the
retrieval stack and `crates/basemind-engine/src/engine/` (the synchronous `Workspace` operations, and
the hot-workspace pool core at `crates/basemind-engine/src/engine/workspace_pool.rs`, ADR-0062); it
names neither rmcp nor clap. The root `basemind` crate holds the CLI (`cli/`), the MCP adapter (`mcp/`), the daemon
(`comms/`), the agent-launch host (`lead/`), `eval/`, `render.rs`, `sessions/`, `watcher.rs` and the
binary, and re-exports the engine's modules at their old paths (`basemind::store`,
`basemind::engine`). The tree below is the union of both `src/` directories; every module not
named above lives in `crates/basemind-engine/src/`. `tests/layering.rs` enforces the layers inside the
engine crate.

```text
src/
├── lib.rs                  — public re-exports
├── main.rs                 — CLI entry (scan, serve, watch, code, lang, …)
├── version.rs              — BLOB_FORMAT / INDEX_FORMAT / GIT_CACHE_FORMAT / GIT_HISTORY_FORMAT; RELEASE_MINOR
├── scanner.rs              — orchestrates the scan pipeline: extraction → Fjall index →
│                             code-map persist barrier → optional enrichment lanes
├── scanner_file.rs         — per-file pipeline (read/classify/extract) + the rayon pool; routes
│                             non-code files (`lang::is_non_code`) to the document tier
├── scanner_filter.rs       — include/exclude globs, submodule pruning, incremental
│                             IndexFilter (nested-.gitignore-aware)
├── scanner_lanes.rs        — fault containment (catch_unwind) for the lanes that run after
│                             the code-map persist barrier
├── scanner_code.rs         — code-search branch: L1/L2 → code chunks (feature code-search)
├── scanner_docs.rs         — document-tier scan (PDF/Office/HTML → LanceDB, feature documents); also takes
│                             prose/data/config (md/json/yaml/toml, `lang::is_non_code`): the code map is code-only
├── scanner_policy.rs       — embed-policy reconciliation: vector rows follow `embed*` config changes
├── scanner_candidates.rs   — candidate enumeration + the [scan] max_candidates ceilings and
│                             the BASEMIND_ALLOW_EXTRA_ROOTS grant for extra_roots, and the
│                             stat-only list-only files ([scan] list_only) the walk records
├── scanner_index_batch.rs  — per-worker index write batch: commits on files OR staged bytes
│                             OR the process-wide staging ceiling
├── scanner_drive.rs        — ScanObserver: per-file results are streamed, never accumulated
├── chunk_drive.rs          — bounded process/absorb driver for whole-corpus passes; the scan's chunks overlap
├── scan_evidence.rs        — scan-inflight.json breadcrumb + rss/ceiling log line: what a
│                             SIGKILLed scan leaves behind (see "Evidence" below)
├── backpressure.rs         — FootprintGate: best-effort memory admission control;
│                             DocSlot semaphore for max_concurrent_documents
├── sysres.rs               — process memory usage + platform limit (cgroup v1/v2, mach,
│                             Windows); rate-limited, backs the footprint ceiling
├── sysres_cgroup.rs        — cgroup / procfs parsers + mount-parameterised readers
├── alloc_tag.rs            — macOS: retag mimalloc's mappings (Mach VM tag 254) so the heap stops
│                             reading as IOAccelerator "GPU" memory
├── allocator.rs            — the mimalloc `GlobalAlloc` the binary installs (over `libmimalloc-sys`)
├── daemon_lock.rs          — single-owner daemon lock, pidfile, machine-wide live-daemon registry +
│                             ceiling (BASEMIND_MAX_DAEMONS)
├── eval/                   — `basemind admin eval`: scores retrieval quality + token savings
│                             against gold task files (see benchmarks/eval/README.md)
├── chunk.rs                — code-chunk model + chunker (feature code-search)
├── embeddings.rs           — shared ONNX embedding engine (feature intelligence)
├── store.rs                — content-addressed msgpack blob store; Store facade; holds IndexDb
├── store_blob.rs           — blob (de)framing + atomic write
├── store_blob_backend.rs   — `BlobStore` trait (`BlobTier`, `BlobEntry`), `FsBlobStore`, in-memory store under `test-support`
├── store_layout.rs         — cache root / workspace-dir mapping; workspace.json marker
├── workspace_id.rs         — `WorkspaceId` / `GroupId`: path-derived defaults or validated caller-supplied ids
├── store_lock.rs           — workspace-cache `.lock` flock + holder metadata + writer probe
├── store_blob_read.rs      — blob reads and the file-map readers over a `BlobStore`
├── store_lock_backend.rs   — `WorkspaceLock` trait and the default `FlockLock`
├── store_gc.rs             — tier-aware, cross-workspace reference-counted blob sweep (`cache gc`)
├── store_gc_live.rs        — liveness split by tier (code lane vs document lane) + the machine-wide
│                             `cache/gc.lock` that serialises sweeps
├── store_gc_budget.rs      — cache size budget + `gc-state.json` (last sweep health)
├── store_gc_workspace.rs   — orphaned-workspace reaper for the machine-global cache
├── store_gc_legacy_views.rs — removes the per-view indexes of releases up to 0.33 once the group adopts them
├── store_group.rs          — the group index's lock and the file-map checks of each view
├── store_group_live.rs     — which contents a group still holds, for content-keyed sweeps
├── store_cache_admin.rs    — cache clear / stats admin surface (CLI + MCP)
├── index/
│   ├── mod.rs              — Fjall-backed secondary index; INDEX_SCHEMA_VER; refs_by_def /
│   │                         refs_by_path (code-intelligence reverse index)
│   ├── keys.rs             — length-prefixed composite key encodings
│   ├── grep_bloom.rs       — per-file trigram bloom rows: the `code_grep` candidate prefilter
│   │                         (ADR-0012)
│   ├── name_dict.rs        — resident dictionary of distinct callee / trait names behind
│   │                         `references` / `callers` / `implementations`
│   └── writer.rs           — atomic read-before-write upsert; per-file commit;
│                             upsert_cross_file_edge
├── extract/                — tree-sitter extraction tiers
│   ├── l1.rs               — outlines (symbols, signatures, imports, docs)
│   ├── l2.rs               — call sites (callee, byte offset, line/col)
│   ├── l3.rs               — structural hash of symbol bodies
│   ├── locals.rs           — tree-sitter `locals`-query intra-file scope resolution
│   │                         (the grammar-native fallback for the code-intel tier)
│   ├── doc.rs              — xberg integration; FileMapDoc (+ keywords,
│   │                         entities, summary on the documents path)
│   ├── doc_tiers.rs        — the optional document tiers (documents-ocr, documents-ner) and what a
│   │                         build without them reports
│   └── doc_cost.rs         — header-derived peak-memory estimate of one document (skip if it
│                             alone exceeds the footprint ceiling)
├── intel/                  — code-intelligence tier: scope/import-resolved navigation
│   │                         (see "Code intelligence" below)
│   ├── mod.rs              — engine dispatch + feature gates
│   ├── model.rs            — FileResolvedRefs / ResolvedEdge / ImportEdge / ExportEdge
│   ├── resolve.rs          — per-file dispatch: oxc → stack-graphs → locals fallback
│   ├── resolve_pass.rs     — post-scan pass: caching, index staging, cross-file trigger
│   ├── resolve_stream.rs   — resolves re-extracted files beside the extract phase, warming the per-file cache
│   ├── resolver.rs         — per-language SpecifierResolver (JS/TS, Python, Java)
│   ├── resolver_python_ty.rs — Python imports via ty's module resolver
│   │                         (feature code-intel-python)
│   ├── xfile.rs            — cross-file stitch (importer binding → export site)
│   ├── js.rs               — JS/TS via oxc (feature code-intel-js)
│   ├── external_index/     — opt-in external indexes: artefact discovery, toolchain detection,
│   │                         the opt-in indexer runner, index-level staleness
│   ├── scip/               — SCIP index reader, freshness checks and edge ingest
│   │                         (feature code-intel-scip)
│   ├── stackgraph.rs       — Python/Java/Bash/C#/Go/C/... via .tsg stack-graphs (one parse per file)
│   ├── stackgraph_scratch.rs — per-thread reusable graph/partial-path/database state
│   │                         (feature code-intel-stack)
│   └── tsg/{python,java,bash,csharp,go,c,...}.tsg — stack-graph name-binding rulesets
├── git_history/            — precomputed git-history index (`git-history.fjall/` in the workspace cache,
│   │                         see "Git-history index" below)
│   ├── mod.rs              — GitHistoryIndex; CommitMeta; partitions
│   ├── builder.rs          — sync: walk HEAD, populate partitions incrementally
│   ├── reader.rs           — indexed-vs-live query surface for the history MCP tools
│   ├── fts.rs              — full-text search over commit messages
│   ├── keys.rs, encoding.rs — key layout + delta-varint posting-list encoding
│   └── proto.rs            — daemon RPC request/response shapes
├── config/                 — schema-driven config (TOML/CLI/MCP/env)
│   ├── v1.rs               — top-level ConfigV1, LlmConfig, CodeIntelConfig (schemars-derived)
│   ├── resources.rs        — [resources]: scan_threads, embed_threads, max_footprint_mb, max_map_cache_mb
│   │                         (MaxFootprint: integer | "auto" | "off"), document_models
│   │                         (see "Resource governance" below)
│   ├── root_guard.rs       — workspace-root allow-list: RootRefusal, the resolved-path
│   │                         verdict, BASEMIND_ALLOW_ANY_ROOT, root-admission.json
│   ├── documents.rs        — DocumentsConfig + sub-configs, ApiKey, SecretString
│   ├── code.rs             — [code_search] config table
│   ├── comms.rs            — [comms] config table (broker daemon + identity)
│   ├── overrides.rs        — DocumentsCliOverrides — backs the clap flags
│   ├── layered.rs          — merge_layers (Mcp > Cli > Env > File > Default)
│   └── source.rs           — ConfigSource + ProvenanceMap ledger
├── mcp/                    — MCP server: the verb tools (`VERB_TOOLS`), one per job, each with
│                             its own exact schema (ADR-0018), plus the three deferred agent
│                             tools in `comms` builds — see "MCP surface" below
│   ├── mod.rs, state.rs    — server bootstrap; shared ServerState
│   ├── types_tools.rs      — wire arguments: one deny_unknown_fields struct per tool, and
│   │                         VERB_TOOLS, the tool names in declaration order
│   ├── strict.rs           — Strict<T>: exact argument validation; an unknown or malformed
│   │                         argument becomes an isError result naming the closest accepted
│   │                         field and the accepted set
│   ├── tool_contract.rs    — answer(): a body's error becomes an isError result naming the
│   │                         fix; the alwaysLoad meta and schema compaction applied to every
│   │                         advertised definition
│   ├── error_kind.rs       — ErrorKind: the error code and retry flag of an isError result
│   ├── error_text.rs       — Redaction: no absolute host path in a tool error's text
│   ├── adapter.rs          — runs an engine operation for a shim or a CLI command: a blocking
│   │                         thread, EngineError → McpError, the cursor bound to its query
│   │                         (cursor_bind.rs), the telemetry row
│   ├── tools.rs            — #[tool] shims of code_outline, code_symbols, code_read,
│   │                         code_grep, code_search, code_refs, find_files (thin wrappers;
│   │                         1000-line cap)
│   ├── tools_<area>.rs     — the remaining shims: git (git_log, git_blame, git_diff),
│   │                         memory (docs_search, memory_save, memory_search), admin
│   │                         (index_status, index_rescan), comms (→ `agent_post`, `agent_inbox`, `agent_threads`)
│   ├── tasks.rs            — Tasks extension: results are inline; index_rescan, code_search
│   │                         and docs_search become a task only if still running after 3 s
│   ├── helpers.rs, helpers_telemetry.rs — what stays on the MCP side: the JSON result, the
│   │                         telemetry summary and the telemetry hook; every tool body is an
│   │                         engine operation (engine/ below)
│   ├── cli_only.rs         — the CLI-only commands (analysis, `overview`, …) a daemon session
│   │                         answers by name, off `tools/list`
│   ├── lead_tools.rs       — `agent_launch` / `agent_stop`, listed only by `serve --lead`
│   │                         (see "Agent launch" below)
│   ├── agent_tools/        — the agent_post / agent_inbox / agent_threads bodies (comms)
│   ├── savings.rs          — token-savings heuristics, keyed by tool name (rows recorded
│   │                         under the old domain:mode keys are mapped to it)
│   ├── telemetry.rs        — per-call telemetry.jsonl writer; the key is the tool name
│   └── notifications.rs, completions.rs, prompts.rs, background.rs,
│       daemon_forward.rs, identity.rs — notifications, completions, prompts,
│       daemon-forward plumbing for Seam B
├── engine/                 — the engine API (ADR-0039): no rmcp type; the MCP shims and the CLI
│   │                         both run these operations through mcp/adapter.rs
│   ├── ops/<tool>.rs       — one synchronous `impl Workspace` method per verb tool; ops/index_cache.rs
│   │                         memoizes the whole-file-map figures of `index_status` (language and
│   │                         role counts, largest and most-imported files) per index generation
│   ├── scan_revision.rs    — `Workspace::index_revision(rev)`: index a git revision into the view
│   │                         `change_impact` reads its base side from (the embedder's `scan --rev`)
│   ├── git/                — the git_log / git_blame / git_diff operations
│   ├── types/<area>.rs     — the operations' responses (code, files, git, grep, memory, refs,
│   │                         search)
│   ├── refs/, memory/      — code_refs resolution; memory notes and their vectors
│   ├── term_index.rs, term_index_disk.rs, l1_cache.rs, map_cache.rs — resident and persisted term index, decoded-outline and
│   │                         file-map caches (max_map_cache_mb); l1_shared.rs — the
│   │                         outline cache the daemon's hosted read stacks share
│   └── budget.rs, cursor.rs, filters.rs, freshness.rs, pick.rs, files.rs, error.rs — the
│                             contract every body shares: token budget, cursors, refused
│                             filters, files changed since the scan, pinned symbols, indexed
│                             paths, EngineError
├── wire.rs                 — the text block each verb tool answers with, encoded per tool
│                             (rows, `rg --heading` groups or TOON; ADR-0053) and decoded for eval
├── stdio_relay.rs          — protocol-aware stdio relay behind `basemind serve`; survives a
│                             daemon replacement without closing the host's pipes
├── lead/                   — `basemind serve --lead`: the operator's `agents.toml` policy and the
│                             supervisor host behind `agent_launch` / `agent_stop` (Unix)
├── sessions/               — `basemind sessions`: tool-use counts from the local Claude Code and
│                             Codex transcripts
├── deps_docs/              — `[documents.dependencies]`: the dependencies' README, CHANGELOG
│                             and docs, located from the manifests and lockfiles
├── comms/                  — agent-comms daemon: broker, memory, worktree registry; `comms/v2/` is
│                             the agent store and its rules (see "Agent comms" below);
│                             workspace_pool.rs is the transport shell over the engine's pool core
│                             (`crates/basemind-engine/src/engine/workspace_pool.rs`): hosted read
│                             stacks, the cleanup signal and the daemon wiring (ADR-0062);
│                             http_auth.rs is the BASEMIND_ALLOW_HTTP opt-in + the bearer
│                             token every HTTP front-end request must present
├── git/, git_cache.rs      — gix-backed history, blame, diff, status (git/mod.rs,
│                             commit.rs, remote.rs, worktree.rs); git_cache.rs is the
│                             blame/log/diff disk + in-process LRU cache
├── query.rs                — read-side helpers shared by MCP tools + CLI
├── path.rs                 — RelPath: byte-precise repo-relative paths
├── lang.rs                 — LangId = &'static str (TSLP pack name), parser pool,
│                             query cache, override-then-TSLP-fallback try_get_query;
│                             is_non_code(): the grammars routed to the document tier
├── lance/                  — LanceDB schema + open/write helpers (feature intelligence)
├── search/                 — BM25 / exact / RRF keyword search over code chunks
│                             (feature code-search)
├── registry/                — daemon-side workspace/worktree/branch registry
├── cli/                     — CLI subcommand groups: admin, agent (`post`/`inbox`/`threads`, plus `status`, `cleanup` and the hook readers),
│                             code, git, memory, registry (the CLI-only `workspace` listings). Every
│                             MCP tool has a command; shorthands and administrative
│                             commands have no tool;
│                             comms_daemon.rs is `basemind comms` — daemon lifecycle only
│                             (daemon/start/stop/status/doctor)
│                             choices.rs holds the clap value enums, exit.rs the exit-code
│                             contract (0/1/2/3/4/5/130), interrupt.rs the Ctrl-C scan cancel,
│                             context.rs the one-shot server (daemon-forwarding when one is up)
├── doctor_cli.rs, lang_cli.rs, comms_cli.rs — `doctor`, `lang`, and `comms`/`daemon`/`statusline`
│                             entry points in the binary crate
├── comms_stop.rs           — `comms stop` and `comms stop --all`: ask, wait, reclaim
├── queries/<pack-name>.scm — hand-written extraction queries (override TSLP tags.scm)
├── render.rs, hashing.rs, watcher.rs                   — supporting modules

crates/                    — workspace members: basemind-agents (agent launch), basemind-engine,
                             basemind-component-protocol, -resolver-python, -documents, -semantic and
                             -conformance (ADR-0063) and the vendored tree-sitter-0.26 stack-graphs fork
                             (stack-graphs, tree-sitter-graph, tree-sitter-stack-graphs,
                             lsp-positions)
```

## Scan pipeline

```text
Walker (gitignore-aware)
  → filter by user glob + size cap
  → rayon par_iter
    → process_file(rel, contents):
        lang::detect()                — TSLP extension → LangId; prose/data/config grammars
                                        (lang::is_non_code) and unrecognised files go to the
                                        document tier (scanner_docs), not the code map
        L1 outline   (always)         — extract::l1
        L2 calls     (eager if cfg)   — extract::l2
        Store::write_l1               — content-addressed msgpack blob
        Store::write_l2 (if eager)
        grep bloom row (working tree) — built from the bytes already in hand
  → collect FileResult { rel, l1_hash, l2_hash?, … }
  → Forward to daemon via IPC (UDS)
        IndexWriter::upsert_file(...) — Fjall secondary index
        per-file commit               — atomic batch (daemon-side)
  → apply_outcomes:
        write Index meta
        prune deleted files via IndexWriter::remove_file
  → flush_code_map: Store::flush → index.msgpack        ═══ DURABILITY BARRIER ═══
  → optional enrichment lanes (each run_optional_lane-wrapped, catch_unwind-contained):
        LANE_RESOLVE        — intel::resolve_pass (intra + cross-file resolution)
        LANE_DOC_BATCHES    — document chunks → LanceDB (feature documents)
        LANE_CODE_BATCHES   — code chunks → LanceDB (feature code-search)
        LANE_CODE_REMOVALS  — purge code_chunks rows for removed files
        LANE_DOC_REMOVALS   — purge documents rows for removed files
        LANE_BM25_STATS     — recompute corpus-global BM25 N / avgdl
```

The daemon is the sole writer to Fjall and LanceDB. Scan processes forward their extraction
results to the daemon, which applies index updates atomically.

Key invariants:

- **Per-file commit** — every `process_file` commits its Fjall batch before
  returning. Fjall handles cross-thread locking; the scanner does not.
- **Atomic upsert** — `IndexWriter::upsert_file` is read-before-write: read
  existing primary entries first to derive secondary-index keys for deletion,
  then stage all deletes + inserts in one batch. No torn state on re-scan.
- **Code-map persist barrier** — `Store::flush` (writing `index.msgpack`; an
  incremental pass appends only its changed entries to `index.delta`, which a
  reader replays over the base it is stamped to) runs
  immediately after extraction and the Fjall writes are done, BEFORE any optional
  lane. Everything after the barrier — resolved-reference stitching, LanceDB
  document/code embedding batches, BM25 corpus stats — is enrichment: each lane
  runs inside `scanner_lanes::run_optional_lane` (`catch_unwind`-wrapped), so a
  panic or hang in one lane degrades only that lane (e.g. "no resolved refs")
  and never costs the code map itself. Source: `crates/basemind-engine/src/scanner_lanes.rs`.
- **Code-only code map** — `code_symbols`, `code_outline` and `code_refs` see code only; `code_grep`
  also searches the text documents below as text. Markdown, rst, asciidoc, vimdoc, csv, json, yaml,
  toml, ini, xml, properties, dotenv, diff, gitignore/gitattributes and fluent files are chunked and
  searched as documents (gated by
  `[documents] include` / `exclude` and the MIME allowlist). A path that changes tier is moved on the
  next full or incremental scan: the stale code-map rows are purged, and the stale blobs are reclaimed
  by the tier-aware sweep (see [Blob store and GC](#blob-store-and-gc)). A build without the
  `documents` feature keeps the grammars, since there is no other tier for those files to go to.
- **Document feature tiers** — `documents` extracts text from PDFs (text layer), Office formats,
  spreadsheets, email, HTML, XML, Markdown/MDX and Jupyter notebooks, with keywords, extractive
  summaries, the reranker and embeddings. `documents-ocr` adds Tesseract OCR (raster images, PDFs
  with no text layer), `documents-heic` adds HEIC/HEIF photos through a dynamically linked libheif
  (libde265 decoder, no x265) for that OCR, `documents-ner` adds ONNX named-entity recognition (`[documents.ner]`, the
  `entity` filter of `docs_search`), and `documents-ocr-paddle` adds PaddleOCR as a fallback stage for source
  builds. `full` enables the first four. Without `documents-ocr` a raster image is skipped like a
  binary and a PDF with no text layer is indexed empty with a warning; without `documents-ner` a
  `docs_search` with `entity` is an error and `[documents.ner] enabled = true` logs a warning. Archive
  extraction and the LLM-backed summarization and NER backends are not compiled into any build.
  Source: `crates/basemind-engine/src/extract/doc_tiers.rs`.
- **Bounded scan** — per-file results are streamed to the index in chunks (`scanner_drive.rs`), never
  accumulated; the footprint gate pauses the drive between chunks and shrinks it when it cannot
  hold the ceiling (see [Resource governance](#resource-governance)).
- **Eager L2 cost** — scanning TypeScript at ~81 k files takes ~22 s with
  eager L2 on (the default). The `scan.eager_l2 = false` escape hatch trades
  reference search for fastest scan.
- **`scan_paths` removal mirror** — when a file disappears between scans,
  `scan_paths` calls `IndexWriter::remove_file` so secondary indexes don't leak
  stale entries.

## Code intelligence (precise resolution)

basemind's default navigation (`code_refs`) is a name-based scan over
the tree-sitter code map: fast and complete, but it can't tell a shadowed local from an import
or a same-named symbol in another scope. The `intel` tier (`crates/basemind-engine/src/intel/`) adds a second,
precision layer: per-ecosystem engines that run their own parser, resolve scope and imports
properly, and produce resolved reference/definition edges the scanner's post-scan pass
persists into the Fjall `refs_by_def` reverse index.

### Two engines

| Ecosystem | Engine | Feature | Coverage |
|---|---|---|---|
| JavaScript / TypeScript | oxc (`oxc_semantic` + `oxc_resolver`) | `code-intel-js` | Full scope + import/export resolution, intra- and cross-file. Self-contained — no tree-sitter grammar needed. |
| Python, Java | vendored `.tsg` stack-graphs (`crates/stack-graphs`) | `code-intel-stack` | `.tsg` name-binding rules executed against the tree-sitter parse tree, per file, for intra-file resolution; cross-file resolution runs through the shared `SpecifierResolver` join (functions/classes/imports for both languages). Java qualified member calls are a known gap (see below). |
| Python imports | ty's module resolver (`ty_module_resolver`) | `code-intel-python` (opt-in, adds `code-intel-stack`) | Cross-file import resolution only: the stitch's Python resolver asks ty first, over the indexed `.py`/`.pyi` files, and falls back to the path arithmetic. |
| Starlark | `starlark_syntax` parser with Starlark's scoping rules (`intel/starlark_facts.rs`) | `code-intel-starlark` (adds `code-intel-stack`) | Intra-file names, `":name"` target labels, `load()` imports and public-global exports; the `load()` label join is `module_starlark.rs`. A file the parser rejects falls back to the Starlark `.tsg` rules, then `locals`. `[code_intel] starlark_resolver` picks the engine. |
| Lua | EmmyLua analyzer (`emmylua_code_analysis`, `intel::resolve_lua`) | `code-intel-lua` (opt-in) | In-file bindings of locals, upvalues, parameters and the globals the file defines; `[code_intel] lua_resolver = "locals"` or a file the analyzer cannot take (not UTF-8, over 512 KiB, a syntax error) uses tree-sitter `locals` and records the degraded reason. |
| Python scopes, imports, exports | ruff's semantic model (`ruff_python_semantic`, `intel::python_semantic`) | `code-intel-python` | Imports, exports and re-exports for every Python file (`__all__` and `from m import y as y` name the named re-exports); with `[code_intel] python_resolver = "ruff"` also the intra-file edges, in place of the stack graphs. |
| Solidity | Slang binding graph (`slang_solidity`, `crates/basemind-engine/src/intel/slang.rs`) | `code-intel-solidity` | Per-file binding of references to definitions (scopes, inheritance, `super`, `using for`, member access) under the version the file's `pragma solidity` selects, plus the file's top-level declarations as exports and its `import` directives as imports. A file Slang cannot parse falls back to `locals`. `[code_intel] solidity_resolver = "tree-sitter"` skips it. |
| Ruby | `ruby-prism` parser with a basemind-owned resolver (`intel::ruby_prism`, `intel::ruby_prism_walk`) | `code-intel-ruby` (adds `code-intel-stack`) | Locals through prism's scope depth, constants by lexical nesting then in-file ancestors, definitions as exports keyed by fully qualified name, and calls with the implicit receiver or `self.` to methods of the same class or its mixins. Constants join across files through Zeitwerk autoload paths (`[code_intel] ruby_autoload_paths`, `intel::resolver_ruby`). `[code_intel] ruby_resolver = "tree-sitter"` or a file prism rejects, or over the size cap, uses tree-sitter `locals` and records the degraded reason. |
| Every other language | tree-sitter `locals` query (`crates/basemind-engine/src/extract/locals.rs`) | none (always on) | Intra-file lexical scope binding only — the grammar-native fallback, no import resolution. |

`[code_intel] precise_resolution` (default `true`) is the master switch: when `false`, the
oxc/stack-graphs engines are skipped and every language falls back to `locals`. `[code_intel]
python_resolver` (`stackgraph`, `hybrid`, `ty` or `ruff`) picks the Python engine; the mode is part of the resolution
cache key through the ruleset stamp.

### Intra-file vs. cross-file

- **Intra-file resolution** links a use to its definition within the same file (a `ResolvedEdge`:
  `use_start..use_end` → `def_start..def_end`, byte spans). Computed per file by
  `intel::resolve::resolve_file` and cached in a content-addressed `<hash>.rref.msgpack` blob
  (`intel::model::FileResolvedRefs`) alongside the L1/L2 blobs. The blob is reused only when its
  content hash, language, `precise_resolution` switch, JS/TS dialect, `.proto` engine (`proto_resolver`) and resolver version all match
  (`intel::resolve_cache`), so an unchanged file skips re-analysis on the next scan, including a
  file that yields no facts (an empty blob). An unreadable blob is recomputed, never an error.
  A working-tree scan fills this cache ahead of the pass: `intel::resolve_stream` resolves each
  re-extracted file on a few extra threads while extraction is still running (the bytes are
  re-hashed first, so only the extracted content is cached), and the pass, whose decision and
  staging are unchanged, then finds those files cached.
  The warm-up is bounded in source bytes (`intel::resolve_stream_budget::WarmLimits`): the queue,
  the largest file it resolves (a bigger one is left to the pass) and the source resolving at once.
  The drive that feeds it queues its file-map changes and applies them each time the queue reaches
  `MAX_QUEUED_OP_BYTES`, after the chunks in flight have finished (`chunk_drive::drive_epoch`).

- **Cross-file resolution** links an importer's local binding to the definition it actually
  refers to in another file. `intel::xfile::stitch_cross_file_edges` runs once per scan: for
  each importer, it resolves the module specifier via a per-language
  `intel::resolver::SpecifierResolver` (JS/TS: Node/tsconfig resolution via `oxc_resolver`,
  including monorepo path aliases; Python: dotted/relative import path arithmetic over `src/`
  and flat layouts, preceded under `code-intel-python` by ty's module resolver; Java:
  fully-qualified-name resolution over Maven/Gradle source roots), then
  joins the imported name against the target file's export list — following re-export chains
  (package `__init__.py`; TS barrels built from re-imports, `export { a as b } from` or
  `export * from`) up to 8 files, cycle-guarded. The result is written straight to
  `refs_by_def` / `refs_by_path`; nothing cross-file is cached in the per-file blob, so an
  unchanged file whose *dependency* moved still gets re-stitched correctly.

- **Unbound references and joins over several files.** Besides the edges, the per-file blob holds
  `FileResolvedRefs.unbound`: the references the file's engine could not bind inside the file, each
  as a qualified name path (`["var", "x"]`, `["module", "m", "o"]`, or a bare `["Foo"]`) with the
  span of its last segment (`intel::model::UnboundRef`). It is the shared source side of every join
  whose scope is wider than a file; the target side is the file's `exports`, named by the same
  segments joined with `.`. The list is bounded per file (`MAX_UNBOUND_PER_FILE`); a file past the
  bound keeps the first references in source order and records `degraded_reason: node_cap`, so an
  answer reads as incomplete. Stack graphs produce it from the parse tree beside the exports
  (`intel/stackgraph_unbound.rs`, one reader per language). The Terraform module-directory join
  (`intel::module_terraform::directory_join`) is the first consumer: the `.tf` and `.tofu` files of
  one directory share a scope, so an unbound `var.x`, `local.x`, `T.n`, `data.T.n` or `module.m`
  binds to every sibling exporting that name (a name declared twice binds to both, another
  directory is never consulted), and `module.m.o` binds through the `source` directory of
  `module "m"`, wherever in the directory that block is written, to its `output "o"`. The edges
  are cross-file definition edges (`refs_by_def` / `refs_by_path`), written by the module stitch
  (`intel::module_resolver`) with no file edge, so sibling files that use each other form no cycle.
  Every directory the join lists is recorded as a probe of the importer, so a file added to,
  changed in or removed from it re-stitches the importer; Terragrunt `.hcl` files are no part of a
  module. The Go package join (`intel::module_go::package_join`) reuses the same matching: a Go
  file records its top-level `func`, `type`, `var` and `const` names (methods as `Type.Method`), its
  imports (the alias, or the package name `go.tsg` derives from the path; a dot or blank import is
  module-only) and its `package` clause (`FileResolvedRefs.package`), and leaves unbound the bare names
  the rules do not bind, `pkg.Name` through an import as `["pkg", "Name"]`, and `T.Method` on a type of
  another file. A bare name binds to every export of that name in the other `.go` files of the
  directory with the same `package` clause, `_test.go` files and build-tagged files included (a
  `package x_test` file is a package of its own and reaches `x` through its import); `pkg.Name` binds to
  the exported `Name` of the files `module_go.rs` resolved the import to. The importer's directory and
  every package directory the import resolver consulted are probes. The Bash and Starlark `source`
  joins reuse the same unbound and export facts with their own reader and their own sets of declaring
  files.

  module. The Go package join reuses the same unbound and export facts with its own reader and its
  own sets of declaring files.

- **Bash `source` and Starlark `load`.** A shell script that sources another (`source`, `.`) can
  call its functions, and the sourced script can source more. Shell files record their functions as
  exports and, when they source anything, the commands no in-file edge uses as unbound references
  (`intel/stackgraph_bash.rs`). The `source` join (`intel::module_shell::source_join`) reads the
  importer's closure in levels (the scripts it sources, the scripts those source, to 4 levels and
  64 scripts, a script reached twice kept at the nearer level) and binds each unbound command to the
  functions of that name at the nearest level that has one; a function defined in the file binds in
  the file first, so it shadows a sourced one. Every path the closure consulted is a probe of the
  importer. A Starlark `load("//pkg:defs.bzl", "sym", alias = "other")` is an import per loaded
  symbol (the bound name is the string or the keyword, the imported name the loaded symbol, the
  specifier the label) and the file records its top-level `def` names and non-underscore top-level
  assignments as exports (`intel/stackgraph_starlark.rs`). The binding stitch resolves the label
  with the same rules as the module stitch (`StarlarkLabels`, `intel/module_starlark.rs`) and
  redirects the uses of the loaded name to the export, as for Python and Java imports; a private
  `_name` is no export, so it never binds.
  A Rust `use`, a Kotlin `import` and a C# `using` alias bind through the module stitch instead
  (`intel/module_import_join.rs`): the module resolver maps each import to files, and the join binds
  the imported name to the export of that name there, for the binding and for every use of it. The
  per-file pass keeps those uses in `FileResolvedRefs.import_bound` rather than `intra`, so an import
  the join cannot follow (an external crate, an enum variant) leaves its uses unbound and they grade by
  name. A Rust file that only re-exports the name (`pub use`, a glob) hands the join on to the file
  behind it, up to eight hops; every file the join read is a probe of the importer.

- **Probe index.** The stitch also records what each importer depended on. `import_targets` keeps
  the stitch result per import binding, and `importers_by_probe` maps every path the resolver
  consulted to the importers that consulted it: hit targets, every re-export hop file, failed
  candidates (the `util.ts` tried before `util.js`, a missing `pkg/__init__.py`) and the
  `tsconfig.json` / `package.json` files it read. JS/TS probes are captured by wrapping oxc's
  `FileSystem` (the resolver's cache is cleared per importer so every probe reaches the recorder);
  Python and Java record each candidate path their path arithmetic tests.

- **ty for Python imports** (`intel::resolver::python_ty`, feature `code-intel-python`). ty's
  resolver runs over an in-memory file system holding the indexed `.py` and `.pyi` files under a
  virtual `/`, with empty contents and an empty custom typeshed: a target is always an indexed
  file, a standard-library import resolves to nothing, and a legacy `pkgutil` namespace package is
  read as a regular package. The search roots are `src/` (when it holds Python files) and the
  root; when they miss, ty searches the importer's ancestor directories that are not packages,
  which finds a project nested in a monorepo. A runtime `.py` wins over its stub; a stub-only
  module resolves to its `.pyi`. ty caches its queries for the whole stitch, so its probes are
  derived rather than recorded: per search root, the stub-only package directory, and component
  by component the module files and `__init__` files down to the first missing directory, which
  is recorded as a directory; plus every ancestor's `__init__` files when the ancestor search
  ran. A specifier ty misses falls back to the path arithmetic, whose probes are recorded too.

- `intel::resolve_pass` has two entry points sharing this compute/stage machinery: `resolve_pass`
  (wholesale, after a full `scan`) and `resolve_pass_incremental` (the watcher path). The
  incremental pass restages the changed files' intra facts, then re-stitches the *changed paths
  plus a prefix scan of `importers_by_probe`* for each changed, added or deleted path (and each of
  its ancestor directories, since the resolver does not descend into a directory it found
  missing). That set is exact, including re-export chains and shadowing files, and O(affected):
  no blob outside it is read. An index without the `import_probe_ver` stamp in `meta` (created
  before the probe keyspaces, or a wholesale pass that did not finish) runs the wholesale pass
  once instead.

- A working-tree `scan` picks between them in `intel::resolve_state`. Each completed pass records,
  in `meta` (`resolve_state`, `resolve_inputs`; per view in a group index), the resolver epoch and
  build, the `precise_resolution` setting, the view and root it ran for, and the **inputs** it read
  outside the index. The inputs are recorded as the resolvers read them, not guessed by file name:
  every file read, existence probe, directory listing, link lookup and ignore-file read of the
  resolvers goes through `intel::resolver_io`, which notes the path with the content hash (or
  existence, listing hash, link target) it saw. A scan re-observes exactly those paths, so a
  `tsconfig` `extends` target of any name, an ignored `package.json`, a probed file that appeared or
  vanished and an edited `.gitignore` all force the wholesale pass, whether or not the scan's own
  walk lists them. A pass that read more than 200,000 hashed paths or 200,000 probes records nothing
  and leaves the scan wholesale every time (`inputs_unbounded`). The config files of the scan's
  candidate walk, chosen by name and hashed by content (`package.json`, `tsconfig*.json`,
  `pyproject.toml`, `Cargo.toml`, `go.mod`, ...), stay as a second guard for a manifest nothing has
  read yet. A `resolve_dirty` mark is set once a scan has changed the indexed set and cleared when a
  pass covered it. The scan compares its file map before and after the drive: with the probe stamp
  complete, the mark clear, the record equal to the current state and every input unchanged, it
  skips the pass when nothing changed and runs `resolve_pass_incremental` over the changed and
  removed files when at most a quarter of the indexed files moved; what a scoped pass reads that the
  record lacks is added to it. Anything else (a first scan, a changed input, a flipped
  `precise_resolution`, a missing record, an interrupted pass, a larger change) runs the wholesale
  pass. The watcher sets the mark around its own pass, records what it reads the same way, and
  re-baselines an input its batch changed when a resolver recorded it as a probe of the importers
  the pass re-stitched, so the next scan stays on the skip path. Limit: a file's observation is its
  content hash, but the scan's unchanged-file fast path compares size and modification time, so an
  edit that keeps both within the filesystem's timestamp granularity is as invisible to it as to any
  mtime-based tool.

### The honest contract: name scan is the floor, resolution only annotates

`code_refs` with a `path` (callers of the definition in that file) never narrows to "only the
resolved subset" — it reports every call site the same call without `path` would (the same
name-based, no-scope scan), so the two agree on `total` for an unambiguous name; that set is the
answer to "what calls this?" and is complete unless truncated. Resolution *annotates* each hit with
`resolved: Option<bool>` (`true` = proven to bind to this definition) and reports `resolved_total`
on the response — a call without `path` carries no `resolved` annotation, since it never resolves a
definition to check against. `resolved: false`
is not evidence a hit isn't a real caller — resolution can't see through a module-object import
(`from pkg import mod` then `mod.f()`) or an unresolvable path alias — so a caller wanting
completeness should trust `total`, not `resolved_total`; a caller wanting precision filters on
`resolved`. `code_refs` with `relation: "definition"`
(`crates/basemind-engine/src/engine/refs/intel.rs`) is the direct read surface over this tier: it resolves a
`path:line:column` position (1-based) to its definition, following one cross-file hop when the in-file
binding is an import, and returns no `definition` (not an error) when the position holds no
resolved binding.

### External indexes (SCIP)

A language's own indexer (`scip-go`, `scip-typescript`, ...) knows more than any per-file engine: it
has the compiler's view of the whole project. `[code_intel.external_indexes]` lets a repository use
such an index, and every part of it is opt-in. With the defaults no index is read, no artefact is
searched for and no process is spawned; `enabled = true` reads the listed `[[...index]]` entries (or,
with `auto_detect`, the artefacts discovery finds); `run_indexers` lets `scan --external-indexes` run an
entry's `command`, which a repository's own `basemind.toml` can never set (the keys are dropped from
the file layer, like the document-isolation keys).

With feature `code-intel-scip` the stage (`intel/scip/stage.rs`) runs after the module stitch, once the
per-file engines' edges are in the index:

1. **Read.** `intel/scip/reader.rs` walks the protobuf `Index` straight off the file with a hand-written
   decoder: the metadata, then one `Document` at a time into a reused buffer, `external_symbols`
   skipped. Peak memory is the largest document, the symbol table and the definitions table. Lengths
   are checked before allocating; an index over `max_mb`, a document over 64 MiB, an index with no tool
   name or whose `project_root` is outside the repository is refused, and a document that does not
   decode is skipped.
2. **Verify.** A document is fresh when its recorded `text` equals the file, or, without text, when
   the file is not newer than the index and a sample of its definitions each sit on the name their
   symbol ends in. A stale document contributes nothing: its edges are dropped, nothing binds into
   its definitions, and the per-file engines keep the file. Positions convert to bytes against the
   file's current bytes in the document's encoding (UTF-8, UTF-16, UTF-32).
3. **Bind.** Pass one fills the definitions table (interned symbol to every site); pass two turns
   each fresh document's non-definition occurrences into edges to those sites. A `local N` symbol
   binds inside its document; a symbol with no site is external and yields no edge.
4. **Merge.** `IndexWriter::replace_with_scip_edges` makes the index's edges the edges of the uses it
   covers: the engines' rows at those uses are replaced, the engines' rows at every other use stay,
   and no use keeps both. SCIP rows carry a one-byte value (`PROVENANCE_SCIP`) in `refs_by_def` and
   `refs_by_path`; engine rows have an empty one, and readers that only follow edges ignore it.

A use whose SCIP edge is later withdrawn has lost the engine's edge it replaced, so the stage returns
those files for the caller to resolve again. The ingest is bounded by `stage_timeout_secs` (a timeout
in the definitions pass emits nothing, one in the reference pass keeps the documents already written)
and `max_mb`; the stage-memory event `scip_ingest_done` reports the estimated heap of the tables.
`IndexFingerprint` (path, size, mtime, blake3 of the first and last MiB, `RESOLVE_EPOCH`) is the cheap
identity of an index file.

### Known limitation

Java cross-file member-call resolution (`Foo.greet()`, where `Foo` is imported) is not yet
resolved to the imported class's method — only same-file, non-conflated intra resolution is
covered today (see the `java_imported_class_not_conflated_with_local_method` test in
`crates/basemind-engine/src/intel/stackgraph.rs`). Java static imports (`import static a.b.C.method;`) are also not
distinguished from type imports and so never cross-file-resolve (`crates/basemind-engine/src/intel/resolver.rs`).
Both are misses, never wrong answers — the name-based scan still finds these call sites.

## Inverted index

One Fjall LSM database per repository group (ADR-0028) at `<cache>/cache/groups/<group>/index.fjall/`
(`<cache>` is `BASEMIND_DATA_HOME`, default `~/.local/share/basemind` on Linux; `<group>` is the
blake3 of the canonical main worktree root, or the workspace key outside git). Every view of every
worktree of the group shares it: a view's rows sit under its 4-byte view id (`crates/basemind-engine/src/index/scoped.rs`),
and the group allocates the ids (`crates/basemind-engine/src/index/group.rs`). The group's `.lock` admits one process; that
process keeps one handle shared by every view it serves, and a process without it answers from blobs
(see [Index reads](#index-reads-and-resident-lookup-structures)). Each view seals its own generation,
and its file map names the group's incarnation and its view id; a map that does not match is emptied
and only that view is rebuilt. Source: `crates/basemind-engine/src/index/{mod,keys,writer,group,scoped}.rs`,
`crates/basemind-engine/src/store_group.rs`.

The group sweep (ADR-0041, `crates/basemind-engine/src/index/group_sweep.rs`, `crates/basemind-engine/src/store_group_sweep.rs`) runs at the end of
a full pass: it retires views whose view directory is gone, then, when the group owes it, deletes the
symbol and call rows of every content no view's file map names and no writer has pending.

| Keyspace | Purpose |
|---|---|
| `meta` | Constants (e.g. `schema_ver`). |
| `symbols_by_path` | One content's symbols, keyed by content key; shared by the group. |
| `symbols_by_name` | `name`-prefix range scans for symbol search; shared by the group. |
| `calls_by_path` | One content's call sites, keyed by content key; shared by the group. |
| `calls_by_callee` | `callee`-prefix range scans — drives the `code_refs` call-site lookup; shared by the group. |
| `implementations_by_trait` | `trait`-prefix range scans — drives `code_refs` with `relation: "implementations"`. |
| `implementations_by_path` | Per-file implementation lookups. |
| `refs_by_def` | Scope/import-resolved reference edges keyed by defining site — backs the `resolved` annotation on `code_refs` caller hits and the cross-file hop of `relation: "definition"`. |
| `refs_by_path` | `refs_by_def` companion keyed by the USE file — O(prefix) delete on re-resolve. |
| `import_targets` | Stitch result per import binding (importer + binding offset → definition), plus one reserved probe-manifest row per importer; O(prefix) delete on re-stitch. |
| `importers_by_probe` | Probed path hash → importers whose resolution consulted it; the affected-importer lookup of the incremental re-stitch. |
| `code_bm25_postings` | Code-search BM25 keyword postings (feature `code-search`), shared by the group: `u16:len(term) ‖ term ‖ key` → `ordinal ‖ tf ‖ doclen` (12 bytes each) for every chunk of the content holding the term, sorted by ordinal. Written once per key. |
| `code_bm25_by_path` | Per-file companion of `code_bm25_postings` — O(prefix) delete on re-index; its terms name the postings to retire. |
| `code_bm25_holders` | `key ‖ view id ‖ path` for every path of every view holding a BM25 key, shared by the group: a posting is deleted only when no holder names its key (ADR-0041). |
| `grep_bloom` | One trigram bloom filter per indexed file, keyed by path, with the `(size, mtime_ns)` it was built under; the `code_grep` prefilter ([ADR-0012](adr/0012-grep-content-prefilter.md)). |
| `embeddings` | Reserved for in-Fjall vector index; LanceDB owns the live vectors. |

The user-authored keyspaces are NOT in the per-view database. They live in a per-repo-group Fjall
database at `<cache>/cache/repos/<group>/memory.fjall/` (see [Split memory](#split-memory)):

| Keyspace (in `memory.fjall`) | Purpose |
|---|---|
| `memory_by_key` | Agent memory (`memory_save` / `memory_search`); LanceDB owns the embeddings. |

A store written before the audit and mining features were removed also holds `memory_archive` and
`proposals`. They are never opened and never deleted.

Key shapes (length-prefixed, see `crates/basemind-engine/src/index/keys.rs` and `crates/basemind-engine/src/index/keys_content.rs`; `ckey` is the
16-byte content key of content hash, language and extract epoch):

```text
symbols_by_path     ckey:16 ‖ start_byte:u32_be
symbols_by_name     u16:len(name) ‖ name ‖ kind:u8 ‖ ckey:16 ‖ start_byte:u32_be
calls_by_path       ckey:16 ‖ start_byte:u32_be
calls_by_callee     u16:len(callee) ‖ callee ‖ ckey:16  →  start_byte:u32_be per call, ascending
refs_by_def         u16:len(def_path) ‖ def_path ‖ def_start:u32_be ‖ u16:len(use_path) ‖ use_path ‖ use_start:u32_be
refs_by_path        u16:len(use_path) ‖ use_path ‖ use_start:u32_be ‖ u16:len(def_path) ‖ def_path ‖ def_start:u32_be
import_targets      u16:len(importer) ‖ importer ‖ local_start:u32_be  →  u16:len(def_path) ‖ def_path ‖ def_start:u32_be
                    (local_start = u32::MAX is the manifest row: the importer's probe hashes, 8 bytes each)
importers_by_probe  blake3(probed_path)[..8] ‖ importer  →  (empty)
grep_bloom          rel (the path bytes)  →  version:u8 ‖ size:u64 ‖ mtime_ns:i64 ‖ bloom bits
```

Length-prefixed components guarantee prefix-scan isolation: a `Foo` prefix never
spills into `Foobar`. Every key above is stored under the view's 4-byte id, except `grep_bloom` and
the four symbol and call keyspaces, which the group shares by content. A view reads the content-keyed
rows only through its live keys: the content key each entry of its file map records, with the paths
holding it (`crates/basemind-engine/src/index/live_keys.rs`). A name scan expands each row into its sites (a
`calls_by_callee` row packs every call of its callee in the content, ADR-0043) and each site to one
hit per live holder, the HIT key being the site key (`… ‖ ckey ‖ start_byte`) followed by that path;
a site of a content the view does not hold yields no hit. Schema version is stamped in the `meta` keyspace; mismatch on
open drops the group's whole `index.fjall/` directory, and every view rebuilds on its next scan.

### Index reads and resident lookup structures

The `code_refs` call-site, caller and implementation lookups scan `calls_by_callee` and
`implementations_by_trait` with a *substring* filter (the tool then keeps exact identifier matches
unless `match: "substring"`). The keys are length-prefixed, so a prefix scan cannot serve them and the
naive shape walks every key. Two resident structures keep the common queries in the millisecond range
without changing a single result:

- **Name dictionary** (`crates/basemind-engine/src/index/name_dict.rs`). The distinct callee and trait names (orders of
  magnitude fewer than the keys; a few MB at monorepo scale) live in one contiguous allocation. A
  query is a `memmem` sweep over it, and only the matching names' key ranges are scanned; keys, order,
  totals, the scan cap (`truncated_reason: "scan_cap"`) and cursors are those of the full walk. The
  writer records a name before staging its key, so the dictionary is a superset and a stale name
  costs one empty range scan.
  The first query after the index opens still walks the partition while a background pass builds it,
  and a needle matching over 5 % of the distinct names goes back to the walk.
- **Term index** (`crates/basemind-engine/src/engine/term_index.rs`). `code_symbols` and the `code_refs` importer lookup search
  only names and import
  strings, held per file with no spans or signatures; a hit fetches its span and signature from the
  outline cache by `(path, symbol index)`, so only the returned page is decoded. It is built in the
  background when a full cache is published and patched, not rebuilt, by an incremental rescan.
  It is also persisted (`engine/term_index_disk.rs`, `views/<view>/term_index.bin`): the first use
  in a process reads the file instead of decoding every outline, and falls back to the build, then
  rewrites the file, when it is missing, of another `TERM_INDEX_FORMAT`, damaged (a trailing digest
  covers it), or stamped for a different file view (a digest of every path, content hash, language
  and extract epoch). A whole-tree rescan rewrites it once the index has been built; an incremental
  one only patches the resident index, so the next process rebuilds and rewrites it. A format bump
  of the file touches nothing else, and `cache clear --component views` removes it with the view.
  Beside it sits a sorted list of the distinct symbol names (`engine/name_index.rs`,
  `views/<view>/term_names.bin`, `NAME_INDEX_FORMAT`), stamped and sealed the same way. A
  `code_symbols` call whose exact rank does not fill the page reads it, when the term index is not
  resident, instead of sweeping every file: one `memmem` pass over distinct names finds the matching
  names, the persisted `symbols_by_name` rows name the files that define them, and only those
  outlines are decoded. Ranks, order, total and cursors are the sweep's. It falls back to the sweep
  when the list is missing, stale or damaged, when a needle matches more than 2,048 names or 4,096
  files, when the store is busy and for `fuzzy`. A rescan leaves the next map without a list; it is
  derived from that map's term index on first use and rewritten.

Both are memory only: nothing is persisted or migrated.

Because Fjall admits one process, a `code_refs` call-site, caller or implementation read runs on
the session's own index view: a writer's, the CLI's, or, for a daemon-hosted connection, the pool
writer's handle, which the hosted read store borrows per call (it never opens the database a second time, and
a scan holding the writer store does not block it). A session that holds no index (a CLI command or
a second `serve` beside a writer, with no daemon) refuses those relations as busy, naming
`basemind comms start`; there is no second, in-RAM read path. `code_grep` without an index sweeps
every file instead of consulting the blooms.

### Grep prefilter

`code_grep` is a sweep over every indexed file that passes the language/path filters. A per-file
trigram bloom (`grep_bloom`: size/8 bytes clamped to 64 B–256 KiB, two hash positions per trigram,
about 12.8 % of the indexed code bytes) lets it skip files that cannot match: the pattern's
required literals (`regex-syntax`'s literal extractor, prefix and suffix sets, each at least 3 bytes)
are tested against the bloom, and a file is skipped only if its row rejects them AND a `stat` still
shows the `(size, mtime_ns)` the row was built under. The real regex still runs on every candidate, so
a false positive costs a read and never a wrong result; patterns with no required literal sweep
everything, and `BASEMIND_GREP_BLOOM=0` forces the full sweep. Nothing is resident. See ADR-0012 for
the sizing and measurements.

## Schema versioning

Each persisted format has its own constant in `crates/basemind-engine/src/version.rs` (`BLOB_FORMAT`, `INDEX_FORMAT`, `GIT_CACHE_FORMAT`, `GIT_HISTORY_FORMAT`), bumped in the change that alters the format and not by a release, plus a finer-grained extractor epoch:

- `INDEX_SCHEMA_VER` in `crates/basemind-engine/src/index/mod.rs` — Fjall partition / key encoding (`INDEX_FORMAT`),
  bumped when the keyspace layout changes. A wholly new
  keyspace whose absence reads as "nothing known" (such as `grep_bloom`) needs no bump. The probe
  keyspaces are the variant that is not harmless empty, so they carry a `meta` stamp
  (`import_probe_ver`) instead: absent means "run the wholesale resolve pass once", with no wipe.
- `SCHEMA_VER` in `crates/basemind-engine/src/extract/mod.rs` — msgpack blob format (`BLOB_FORMAT`)
- `EXTRACT_EPOCH` in `crates/basemind-engine/src/extract/mod.rs` — extraction *output* revision; see below.

Bump cadence:

- A format constant moves in the change that alters the format: only that store resets on next
  scan. A minor release that moves none rebuilds nothing; `RELEASE_MINOR` is an input to no format.
- Patch release (`0.1.0` → `0.1.1`) MUST be cache-compatible — never bump a format constant
  from a patch commit. A patch that changes what an unchanged file's blob should contain (not its
  serialized shape) bumps `EXTRACT_EPOCH` instead: every `FileEntry` and L1 blob records the epoch it
  was produced under, and the next scan re-extracts only files whose entry or blob predates it, inside
  the normal memory-bounded pass and keeping their call tier. The scan summary reports `refreshed`
  (and `tier_migrated` for tier moves).

Wipe-on-mismatch is the migration story for the schemas; the next `basemind scan` rebuilds from
source. What happens to an existing index on each kind of change, and the checklist for adding a new
on-disk component, is in [UPGRADING.md](UPGRADING.md).

## Blob store and GC

Extraction results live in a content-addressed blob store shared by every workspace on the machine
(`<cache>/cache/blobs/v<schema>/`, one namespace per blob schema, so two installed versions never read
or overwrite each other's blobs; the sweep also removes un-namespaced blobs and older namespaces,
and leaves a newer namespace alone). Inside a namespace a blob sits in a bucket named for the first two hex
digits of its hash (`v<schema>/ab/<hash>.fm.msgpack`, `crates/basemind-engine/src/store_blob_layout.rs`), from the namespace
after `v34`: `v34` stays flat, because 0.34.0 shares it and looks for flat names only. A blob found
in the other layout of its namespace is moved into place when first read, a live blob whose twin is
in place is reaped as a duplicate, and the sweep walks both layouts. A workspace's `files` (code lane) and `doc_files` (document lane) entries
reference blobs by hash. The sweep (`crates/basemind-engine/src/store_gc.rs`, `crates/basemind-engine/src/store_gc_live.rs`) is tier-aware: a `.doc`
blob is live only if some workspace's `doc_files` references the hash, and `.fm` / `.chunk` / `.rref`
blobs only if a `files` entry does. That matters when a path changes tier (a markdown file that used
to be code-mapped keeps its content hash, so its dead code-lane blobs would otherwise be pinned by the
live `.doc` blob forever). The sweep is reference-counted against every workspace on the machine, keeps
blobs younger than 6 hours (`BASEMIND_BLOB_GC_GRACE_SECS`), and is serialised by `cache/gc.lock`. It
runs after any scan that migrated, refreshed or reset something (the daemon does so a minute later),
hourly in the daemon, and on `basemind cache gc`, which like the daemon's sweep first reaps the workspaces of
deleted worktrees and the groups no workspace names. There is no MCP tool for it: a session cannot sweep
without racing its own rescans. The size-budget enforcer and the last
sweep's health (`gc-state.json`, shown as `last_gc` by `cache stats`) are in `crates/basemind-engine/src/store_gc_budget.rs`.
Unless `BASEMIND_CACHE_BUDGET_MB` or `[cache] budget_mb` in the user settings file
(`crates/basemind-engine/src/config/user_settings.rs`) sets it, each sweep resolves the budget from the disk: half of the
cache's footprint (workspaces with their git caches, groups and blobs) plus the free space on its
volume, at most 20 GiB, so the cache stops growing where it is as large as the free space it leaves.
Budget eviction never touches a locked, most-recently-used or recently built workspace (even over
budget, which is reported instead); the rules live in `crates/basemind-engine/src/store_gc_protect.rs`. The collector heals
nothing: a view of an older schema or blob layout, or one whose file map does not decode, has no vote
in the sweep and is passed over without the workspace lock, never removed, and its next writer open
rebuilds it. An older install may still use such a view, but the view can outlive its blobs. The sweep
of superseded namespaces (`crates/basemind-engine/src/store_gc_namespaces.rs`) leaves an older version's namespace while a
live process of that version is registered under the data home (`daemons/`, `hosting/<pid>`; a
record names the blob schema its process reads, one a release up to 0.33 wrote only its version) and
until nothing was written into it for `BASEMIND_PRUNE_AFTER_DAYS` days (14 by default, the launcher's
retention of an unused version); once it is reaped, that install re-extracts on its next scan.
The daemon's cache sweep also deletes the per-view `index.fjall` of releases up to 0.33 in every
workspace whose repository's group index exists (`crates/basemind-engine/src/store_gc_legacy_views.rs`, ADR-0054), under
the workspace lock and after moving any notes it holds, and none while a 0.33 daemon is registered.
With the cache over budget, budget enforcement deletes every per-view index left, adopted or not, by
the same rules before it evicts any workspace; `cache stats` counts the ones left on the machine
(`legacy_indexes`, `legacy_index_bytes`).

The gate that keeps a sweep away from a running scan (`BlobGcGate`, `crates/basemind-engine/src/blob_gc_gate.rs`)
is an engine type: scans hold its shared side, the sweep its exclusive side with a bounded wait. A host
that keeps a data home alive without the daemon starts `GcScheduler::spawn(data, gate, config)`
(`gc_scheduler.rs`), which runs `run_gc` on a stoppable thread, skips a cycle that scans starve, and
returns an error unless a host registered on the gate (`BlobGcGate::register_host`; the workspace pool
does so on construction). `GcHandle::stop` joins the thread.

Before eviction or the orphan reaper removes a workspace, each view whose index still holds the notes
keyspace of a release before 0.30 has its notes moved to the group store by a writer open under the
workspace lock (judged by the index, not by the file map's version). The group is the one
`workspace.json` records (`group`, written by the first open of a current version), so the notes of a
deleted linked worktree reach its clone's group; a workspace whose notes cannot be moved is kept and
reported (`legacy_memory`, `kept_unverifiable`). The reaper takes a root for deleted only on a
definite "not found": a root it may not stat, or a stale mount, is kept. `telemetry.jsonl` is
rotated to `telemetry.jsonl.1` at 8 MiB, keeping one generation. The per-repository group directories (`repos/`) are
never collected; `cache stats` reports their size and how many no workspace marker names.

Two installed versions share the cache, and the older one must leave the newer one's data alone. A
namespace of a blob schema newer than the binary's is not counted towards the budget that binary
enforces (it could never free those bytes, and would evict a workspace every cycle to make up for
them) and is never swept. A view whose file map a newer version wrote is never evicted (reported as
`newer_version`), never removed as damaged, and has no vote in the sweep of an older namespace,
which it cannot reference. A file map's version fields (`schema_ver`, `blob_layout`) are read on their
own before the rest of it, so a newer map the binary cannot decode still reads as newer, and eviction
treats a newer blob layout as a newer view. A map that does not decode is rebuilt by a writer open
only when those fields read as this binary's; one whose fields cannot be read at all is renamed aside
(`index.msgpack.unreadable-<time>`), never deleted at once (a view keeps its newest two, and reaps older ones after a week), and a read-only open refuses both. The sweep of superseded namespaces needs no live
set and runs even when the current namespace cannot be swept.

A file map also records the layout of the blob store it was written for (`blob_layout`; `1` is
the namespaced store). A map without it was written when blobs lay flat in `cache/blobs/`: it is
discarded with the index built from it and the workspace is scanned again, whatever schema it
carries. The delta log `index.delta` does not change the layout, so a release of the same minor
that does not know the log (0.34.0) reads and writes the map instead of refusing it as a newer
basemind's. It reads the base alone, the map of the last full write, and its scan indexes what
differs from the working tree, replacing a file's rows by path. Its blob sweep counts the hashes
the base names, so a blob only the log names can be reaped after the grace period, and the next
scan here extracts that file again, since an unchanged file is skipped only when its blobs exist.
It writes the base by renaming a new file over it, which changes the base's identity: the log's
stamp no longer matches, the log is ignored, and the next full write here removes it.

### Durability

Blobs are written to a temporary file and renamed, without an fsync; the file map is fsynced, after
the Fjall index sealed the same generation. So after a power loss a file map can name a blob whose
bytes never reached the disk. Two records make the next scan a full one that decodes each combined
and document blob instead of trusting it for existing (`verify-blobs` in the workspace cache
directory): the breadcrumb of a scan that never finished, and a hosting marker (`hosting/<pid>`,
holding the boot it was started in and its process start) left from an earlier boot of the machine.
The daemon and `basemind watch` hold a hosting marker for their lifetime, and every incremental pass
for its duration (one marker per process, however many hold it). The marker asks every workspace at
once, since it does not say which ones its process served, and the markers go only after every
request is written. On Linux a full pass drops its breadcrumb, and the last holder drops its hosting
marker, only after a `syncfs` of the blob filesystem; a full pass in a process that holds a hosting
marker leaves the sync to the marker, so none runs under a host's store lock. macOS and Windows have
no such sync: there a finished pass leaves no evidence, and its blobs are trusted for existing after
a power loss. A daemon killed while the
machine stayed up tore nothing (a blob is renamed into place whole) and asks for nothing; a pid alone
is not trusted, because after a restart another process has the number. The boot is the platform's
per-boot id (Linux `boot_id`, macOS `kern.bootsessionuuid`, Windows `BootId`), not a boot time a
clock step moves, and a live pid whose process started when the marker's did, in the same boot, is
the daemon itself. A workspace that starts empty takes no file as unchanged, and the blobs it reuses
are decoded.
Apart from that pass, only paths named in `basemind rescan <paths>` or `index_rescan paths` have
their blobs validated; a watcher batch asks whether the blob exists.

Vector rows are written after the file map. The paths whose rows are owed are kept beside it
(`pending-vectors.msgpack`, written before the map that claims them, after embedding: the
embeddings are in the blobs) and written by a later scan from the cached blobs: all of them by a
full scan, 64 per incremental or cancelled one. Nothing drains them while no scan runs. LanceDB
commits are not fsynced by basemind, and the vector store can be wiped or deleted on its own, so
the view also records which store its rows went to (`vector-store-id`; the store's own id is in
the store directory's `store-id`). A scan that finds no store of the group with that id owes every
indexed path its rows again, and so does the pass that verifies blobs.

Code-chunk rows are the repository group's, like document rows: one store per embedding model and
dimension (`cache/groups/<group>/code-lance/<model>-<dim>-<hash>/`), each row keyed by the hash of
the bytes it was cut from. Every view of every worktree writes to it, a content held by several
files or views is one set of rows, and a code search restricts its KNN to the contents its own file
map names (above 2000 files, it drops the hits no file of the view holds instead). When a file leaves
a view, or stops being embed-eligible, its content's rows are deleted only once no file of any view
of the group holds it; a sweep reads the group's liveness and deletes under the store's sweep gate,
which row writes in the same process take shared.

An open that does not hold the workspace lock writes nothing: it stamps no version in the index or
in the notes store, flushes no journal and creates no placeholder. The vector store too: a search in
a process without the lock opens the vector store read-only and reports the lane unavailable, naming why,
when the store is absent, built for another embedding model or dimension, or a newer basemind's;
only the lock holder creates, wipes or rebuilds it. A vector debt whose cached blob exists but does
not decode stays owed, and its file is sent to be extracted again. A scan into such a store takes the
lock first and keeps it, or is refused while another process holds it (an `isError` result naming the
holder; exit `3` from the CLI), and then opens the code index as a writer would.

A pass that writes index rows records in the index that it is open (`rows_unlisted`) before its first
row; only the flush that ends a pass that was not cancelled clears it, in the same synced batch as its
seal. A pass that finds the record open, or none at all, removes the rows of every path no file map
lists (a full pass after its drive, an incremental pass before it): a pass killed between committing
rows and writing its file map otherwise left rows of files that may no longer exist, which no scan
revisits. Emptying the code or git-history index in place clears and syncs its metadata keyspace
before the others, so a power loss cannot bring back a generation or a head over emptied rows.

## MCP surface

The daemon hosts the MCP router (`rmcp`) over a per-workspace shared read stack; `basemind serve`
relays a client's stdio to it, and HTTP-native clients dial the daemon's streamable-HTTP front-end
directly (opt-in via `BASEMIND_ALLOW_HTTP`, bearer token in `<comms_dir>/http.addr`). The live
contract is `tests/mcp_smoke.rs`.

The surface is **one tool per job**, each with its own exact schema
([ADR-0018](adr/0018-mcp-verb-tools.md), which supersedes ADR-0011). There is no `mode` argument.
`src/mcp/types_tools.rs` is the single source of the tool names (`VERB_TOOLS`) and their arguments.

| Area | Tools | Gate |
|---|---|---|
| Code | `code_outline`, `code_symbols`, `code_read`, `code_grep`, `code_search`², `code_refs`, `find_files` | always |
| Documents | `docs_search` | always¹ |
| Git | `git_log`, `git_blame`, `git_diff` | always |
| Memory | `memory_save`, `memory_search` | always¹ |
| Index | `index_status`, `index_rescan` | always |
| Agents (deferred) | `agent_post`, `agent_inbox`, `agent_threads` | `comms` |

¹ Advertised always, body-gated on the `memory` / `documents` features: a build without the feature
answers with an `isError` result naming it.
² Body-gated on `code-search` the same way.

The three agent tools replaced the mode-dispatched `agents` tool ([ADR-0021](adr/0021-agent-comms-v2.md),
[`comms-v2.md`](comms-v2.md)); they take an optional `as` and no `mode`. Churn, changed-path regex search, chunk fetch, memory
deletion, cache maintenance and telemetry are CLI commands with no tool.

Contract of the 15 verb tools (`src/mcp/tool_contract.rs`, `src/mcp/strict.rs`):

- **Exact arguments.** Each tool has its own `deny_unknown_fields` struct with required fields
  required in the schema. Arguments are deserialized through `Strict<T>`, which never fails at the
  protocol layer: an unknown key is answered with a did-you-mean suggestion and the accepted list, not
  dropped. A stringified integer or boolean (`"limit":"10"`) is coerced; any other type error names
  the field. "Exactly one of" constraints cannot be stated in the flat schema subset hosts accept
  (`tests/mcp_schema_wire.rs` forbids `$ref` / `$defs` / `oneOf` / `anyOf` / `allOf`) and are checked
  in the tool body.
- **Positions.** `path` is a `RelPath` (byte-precise, repo-relative, forward slashes). `line`,
  `end_line` and `column` are 1-based in arguments and responses.
- **Lists.** Every list takes `limit` and `cursor` and returns `next_cursor`. A default `max_tokens`
  budget of 6000 applies; a trimmed list sets `budgeted`. Index scans use `scan_cap = limit * 8` to
  bound work on common names. The ranked tools (`code_search`, `docs_search`) page by offset over a
  larger top-k (`crates/basemind-engine/src/engine/ranked.rs`).
- **Errors.** A failure is a tool result with `isError: true` whose `structuredContent` is
  `{"error": <code>, "retryable": <bool>}` (`crates/basemind-engine/src/engine/error_kind.rs`; the codes are listed in
  `docs/UPGRADING.md`) and whose text names the fix: a path that is not indexed says whether it is
  a document (use `docs_search`) or needs `index_rescan`; an empty index says to run `index_rescan`
  or `basemind scan`; a store or index that cannot be read says to run `basemind doctor`
  (`EngineError::settled`, `crates/basemind-engine/src/engine/error.rs`); a compiled-out feature names the Cargo feature.
  `EngineError::kind()` returns the same code and retry flag for an error without matching its
  variant, and a retrieval failure (`RetrievalError`) says whether `retryable()`.
  An empty index is never a plain empty result: responses carry a `notice` with
  `state: "empty_index"`. The text names no absolute host path (`crates/basemind-engine/src/engine/redaction.rs`): a
  data-home path is written `$BASEMIND_DATA_HOME/…` and a repository path repository-relative, and
  the full text is logged. A panicking tool body answers with a fixed message and a log reference.
- **Inline results.** Every call is answered inline. For a client that declared the Tasks extension,
  `index_rescan`, `code_search` and `docs_search` run on their own task and are handed to the task
  manager only when still running after 3 s (`TASK_THRESHOLD` in `src/mcp/tasks.rs`); until then the
  answer is an ordinary `tools/call` result.
- **Always loaded.** Every verb-tool definition carries `_meta["anthropic/alwaysLoad"]: true`, so a
  host that defers MCP tools loads the schemas at session start and no tool-search round trip is
  needed. The agent tools are not marked and stay deferred
  ([ADR-0021](adr/0021-agent-comms-v2.md)); the session-start hook and the server instructions name them.
- **Cursors.** A `next_cursor` is bound to the query that issued it (`crates/basemind-engine/src/engine/paging.rs`): the
  tool name and the arguments that select the list, hashed. Passed to another query, or used after
  the index or HEAD moved, it is an `isError` result saying to call again without `cursor`.
- **Paths.** A caller-supplied path is read from the working tree only after it is found in the
  index and shown to stay inside the repository (`engine::files::indexed_file`): an absolute path, a
  `..` component and a symlink pointing outside are refused.
- **Annotations.** Exact per tool: everything is read-only except `memory_save` and `index_rescan`,
  and nothing is destructive. No `output_schema`.
- **Size.** `tools/list` for the 15 tools is about 20 KB (about 5k tokens), down from about 25 KB
  (about 6.3k tokens) for the four domain tools they replace. `tests/mcp_schema_wire.rs` enforces a
  20,000-byte ceiling; a description that pushes past it is shortened, the ceiling is not raised.
- **Descriptions.** Each description says when to use the tool and carries one example call; field
  descriptions are kept to a clause because every session pays for them.
- **Telemetry.** The telemetry key of a call is the tool name.
- **CLI parity.** Every MCP tool has a CLI command, checked by `tests/cli_parity/`
  ([ADR-0014](adr/0014-cli-mcp-parity-guard.md), amended by ADR-0018); the CLI also has shorthands and
  administrative commands with no tool.
- **Layout.** Tool bodies are engine operations in `crates/basemind-engine/src/engine/ops/` and `crates/basemind-engine/src/engine/git/` (see
  [Source layout](#source-layout), ADR-0039); `tools.rs` and the `tools_<area>.rs` siblings contain
  `#[tool]` shims only.

## Git layer

`gix`-backed log, blame, diff, and status. The git cache at
`<cache>/cache/workspaces/<workspace_key>/git-cache/` has two tiers:

- An in-process LRU (1024 entries per category).
- A sha-keyed disk store: `commit_files/<sha>.msgpack`,
  `log/<head_sha>__<scope>.msgpack`, `blame/<sha>__<path_hash>.msgpack`.

Commits are immutable, so once a sha-keyed entry is on disk it's valid forever. For that reason
`commit_files/` of a hosted workspace lives in the git-cache directory of the repository's main worktree
(`git_history::shared_history_basemind_dir`): every linked worktree reads and writes the same entries,
and one sweeper holds the directory to its budget. `log/` and `blame/` stay per workspace.
HEAD-keyed entries (`log`) roll off naturally when HEAD moves.

Each disk subdirectory is held to `BASEMIND_GIT_CACHE_LOG_MAX_BYTES` (256 MiB) by an mtime-LRU sweep on
a background thread (`crates/basemind-engine/src/git_cache_disk.rs`): one when the cache opens, and one whenever the bytes
written since the last sweep take a subdirectory past its budget. A sweep evicts the oldest payloads
down to nine tenths of the budget.

Drop the disk cache with `basemind cache clear`.

### Git-history index

A separate, per-workspace Fjall store at `git-history.fjall/` in the workspace cache directory — distinct from the
`git-cache/` blame/log tier above. It turns `git_log` (recent commits, commits touching a path, the
commit walk behind `path` + `symbol`, and full-text `query` / `author` search) and the CLI's
`git churn` and `git by-path` from live history walks into posting-list lookups. Source:
`crates/basemind-engine/src/git_history/{mod,builder,reader,fts,keys,encoding,proto,remote}.rs`.

- It is repo-global (identical across the working/staged/rev views) and carries its own
  `GIT_HISTORY_SCHEMA`, independent of the code-map `INDEX_SCHEMA_VER` — a code-map schema bump
  must never throw away a 200k-commit walk.
- Fjall's directory lock is exclusive even for a read-only open, so exactly ONE process may hold
  this database. Which process that is depends on the deployment:
  - **Standalone** (no comms daemon): the process that opens it (`scan`, a writable `serve`, a
    one-shot CLI query) holds it locally and, if a writer, builds it in-process.
  - **Daemon**: the daemon — the machine's sole fjall writer — holds and builds the database. A
    session it hosts shares the daemon's handle; a CLI command forwards its whole call. Syncs
    serialize on the handle's build lock, so N sessions asking at once cause one walk.
- A process that can reach neither backend falls back to the live walk (`git_history: None`). The
  index is a pure accelerator: tools use it only when HEAD is an indexed tip and otherwise
  live-walk, so it can never serve stale results. A `git_log {query}` search that falls back reports
  `truncated_reason: "unindexed_scan"`, as does `basemind git hotspots` when its live walk is cut
  short; a `git_log {path}` fallback reports `span_limit` or no reason.
- A linked worktree shares the MAIN worktree's index (keyed on the main worktree root) rather than
  rebuilding its own, since the commit graph is identical across worktrees of one clone.
  The commit store is head-independent: every commit reachable from any worktree HEAD is stored once,
  under an ordinal assigned in append order, and a divergence never wipes it. Each indexed tip (a HEAD
  a sync stamped) carries a reachability bitset in `gh_meta`, and a query at HEAD answers from the
  posting lists keeping the ordinals that HEAD reaches (`GitHistoryIndex::at`), so a worktree sees its
  own commits without a rebuild and the answer is never `partial`. A HEAD move appends only the
  commits no earlier sync stored; a head whose commits are all stored costs one revision walk and no
  diff. A tip is also marked ordered only when its descending ordinals are provably the live walk's
  newest-first order (a walk that descends through the ordinals, or a linear chain of single-parent
  commits on an ordered tip); a tip that is not, such as one that merges commits indexed for other
  heads, is read by the live walk. Up to 32 tips are kept, the least recently synced dropping first; a
  worktree whose HEAD is not an indexed tip is read by the live walk until its next sync. Index sync runs on a dedicated
  two-thread pool.
- A build or append marks the index in progress and removes its head in one batch before its first
  row; the batch that stamps the new tip clears the mark. A marked index answers for no head, so even
  an older binary of the same minor rebuilds it rather than appending past a cut-off run. A build or
  append that fails records its HEAD, and for an hour the next sync at that HEAD leaves the index to
  the live walk instead of rebuilding the whole history only to fail at the same commit. Only an
  unbuilt or interrupted index, or one built in a shallow clone since deepened, is wiped and rebuilt.

## Resource governance

The `[resources]` config table (`crates/basemind-engine/src/config/resources.rs`) is the single place an operator bounds
basemind's footprint on a constrained machine:

| Field | Default | Purpose |
|---|---|---|
| `scan_threads` | `0` (auto: rayon's per-core default) | Cap on the code-map scanner's rayon pool. |
| `embed_threads` | `0` (auto: `max(2, logical_cpus / 4)`) | Cap on the ONNX embedding pool. |
| `embed_batch_size` | `32` | Chunks submitted to ONNX per call. A file with more chunks than this is embedded window by window, so peak embedding memory follows this value, not the file's chunk count; smaller windows lower the peak and cost more calls. |
| `embed_batch_tokens` | `4096` | Padded token positions per embedding call (chunks times the longest chunk, estimated at 3 characters per token and capped at the model's 512). Bounds a call's activation memory independently of `embed_batch_size`: 32 chunks of about 500 tokens is 16k positions, the default admits 8. Each concurrent call on the embedding pool (`embed_threads` wide) holds its own, so peak embedding memory is about `embed_threads x embed_batch_tokens`. A lone chunk over the cap is embedded alone. Code-search embedder only. |
| `embed_memory_mb` | `0` (auto) | Ceiling on resident embedding memory (model plus calls in flight). `0` uses the resolved `max_footprint_mb`; none when that is `off`. It sizes `embed_batch_tokens` and the concurrent call count down to what fits (floor: one full-length chunk, one call) and, while the process is near it, halves the next window's budget, regrowing with room. Degrades speed, never fails. Code-search embedder only. |
| `max_concurrent_documents` | `0` (unbounded) | Cap on concurrent document extraction, enforced by a counting semaphore (`crates/basemind-engine/src/backpressure.rs`). Document extraction then passes `FootprintGate::admit_exclusive`: over `max_footprint_mb` only one document runs at a time, and a document whose header-derived estimate (`crates/basemind-engine/src/extract/doc_cost.rs`) exceeds the whole ceiling is skipped as too large. Distinct from `max_footprint_mb`, which reacts to memory already allocated: an extraction's spike lands faster than the 50 ms sampler sees it, so this bounds how many spikes may overlap before the first one starts. |
| `document_models` | `full` | Model families document extraction runs: `full` (every configured post-processor the build has; OCR needs `documents-ocr`, NER needs `documents-ner`) \| `code_only` (embeddings only, no keywords/NER/summarization/OCR) \| `none` (metadata + keyword search only). |
| `onnx_provider` | `cpu` | ONNX execution provider for embeddings, reranker and NER: `cpu` \| `stackgraph` \| `coreml` \| `cuda` \| `tensorrt`. `stackgraph` on macOS means CoreML, which compiles per input shape and measured 7.6 GB for one tiny document vs 0.8 GB on CPU. |
| `max_footprint_mb` | `0` (auto) | Ceiling on process memory footprint. A positive integer is an explicit mebibyte ceiling; `0` or `"auto"` derives one from the environment (75% of an enforced cgroup limit, else 25% of machine RAM, floored at 2048 MiB); `"off"` disables the gate. |
| `max_map_cache_mb` | `256` | Byte budget for the MCP read stack's decoded-outline cache (`crates/basemind-engine/src/engine/l1_cache.rs`), per workspace; the daemon's hosted read stacks share one cache (`crates/basemind-engine/src/engine/l1_shared.rs`), charged against the largest budget any of them sets. `0` = unbounded. A miss costs one blob read and never changes an answer. A read-only session's projected call / implementation indexes are charged against it. |

In the shared daemon these values are ceilings, not settings: `crates/basemind-engine/src/config/daemon.rs` applies
`min(file, cap)` to each (and to `[scan]` / `[documents]` limits), with `0` / `"auto"` /
`"off"` resolving to the cap, and the operator raises a cap through `BASEMIND_DAEMON_MAX_*` in the
daemon's environment. ONNX Runtime memory is bounded in every process (`embeddings::bound_ort_memory`:
no memory-pattern planning, no retained CPU arena). Intra-op threads follow `embeddings::ort_intra_threads`:
2 in the daemon; `embed_threads` when set; otherwise the auto embed-thread count, except in a one-shot
`basemind scan`, which gives them the scan pool's cores minus the embed pool's other workers so the
pool's callers and ORT's spawned threads together fill the cores without exceeding them. The daemon
drops resident embedding engines when the last concurrent embedding pass ends.

Other bounds that are not `[resources]` keys:

- **Stack-graph resolution** (`crates/basemind-engine/src/intel/stackgraph.rs`) abandons a file past 600,000 steps, 50,000
  partial paths or a 3 s budget (degrading to the `locals` fallback) and runs at most 2 builds at a
  time; a wall-clock budget alone let parallel workers stitching 100-200 KB files take a large-monorepo
  scan from ~2 GB to 9-13 GB. Each file is parsed once (the graph build returns its tree to the
  import/export queries), and each worker thread reuses one emptied graph/partial-path/database set
  (`crates/basemind-engine/src/intel/stackgraph_scratch.rs`), dropped rather than kept when a file grew it past about 25 MB.
- **Panicking embed jobs** are contained (`catch_unwind`) so a panic surfaces as an error instead of
  aborting the process through rayon.
- **Allocator.** `mimalloc` is the global allocator (it returns freed pages to the OS;
  `crates/basemind-engine/src/allocator.rs`, installed in `main.rs` except in the never-shipped `system-allocator` leak-check
  build, and asserted by a test of the binary target). On macOS
  `crates/basemind-engine/src/alloc_tag.rs` retags its mappings from Mach VM tag 100 (`VM_MEMORY_IOACCELERATOR`) to 254
  (application-specific), so `footprint`, `vmmap` and Activity Monitor report the heap as application
  memory, not "GPU" memory.

`[resources]` bounds **one** read stack. The daemon holds several, and that multiplier is its own
bound. The synchronous core of that pool lives in the engine
(`crates/basemind-engine/src/engine/workspace_pool.rs`); the `basemind` crate's
`src/comms/workspace_pool.rs` is its transport shell (hosted read stacks, the cleanup signal and the
daemon wiring). A hot pool entry is an open `Store` handle, capped at 4 (`DEFAULT_HOT_CAP`); a
*warm read stack* is the O(corpus) structure `max_map_cache_mb` governs, and it is capped separately
and far lower. Decoded outlines are not part of that per-stack cost: they are keyed by content hash
and read from the one content-addressed blob directory, so every hosted stack reads them from a
single shared cache under one `max_map_cache_mb` ceiling, and the worktrees of a repository decode
each shared file once. Every bound is a field of `EngineConfig::pool` (`PoolConfig`), which the CLI
fills from the environment and the engine reads without touching it:

| Knob | Default | Purpose |
|---|---|---|
| `BASEMIND_WARM_READ_STACKS` | `3` | Daemon-hosted read stacks kept warm at once. Building one past the cap sheds the least-recently-used, skipping any workspace with a live connection. |
| read-stack idle TTL | `10 min` | A read stack unused this long since its last session ended is dropped while its hot store entry survives (swept every 60 s), against the 15-minute TTL for the entry itself. Deliberately not shorter: the warm-stack **cap** is what bounds residency, so a tighter clock buys at most three stacks while reaching the staleness window below more often. |

The pool also sizes the two work bounds the daemon admits against: `PoolConfig::scan_slots`
(default 4, one per concurrent rescan) and `PoolConfig::build_slots` (one per four cores, clamped
1–3, for hosted read-stack builds). Both are process-wide and the first pool built fixes them: one
gate serves every workspace in the process, so a later pool with different counts runs under the
first pool's counts.

Both warm-stack knobs are machine-global, so they are constants with an env override rather than
`[resources]` keys: the pool is built before any workspace is known, and a per-workspace config key
would have no answer to which workspace's number governs the shared daemon. Shedding a stack is safe
because it is a projection of the same on-disk blobs — the next connection rebuilds it and answers
identically; what it costs is latency. It does stop that workspace's filesystem watcher until the
rebuild, so edits made in the gap are picked up on the next watcher event or rescan rather than
immediately — the same window a daemon restart or the 15-minute entry sweep already opens.

The best-effort `FootprintGate` backpressure (`crates/basemind-engine/src/backpressure.rs`) samples the process
footprint via `crates/basemind-engine/src/sysres.rs` and parks the calling worker in a bounded backoff loop while the
process is over the ceiling. It is deliberately never a hard invariant: an unreadable sample admits
immediately, and a sustained overshoot admits anyway after `max_wait` (5s) to guarantee forward
progress — the gate shaves the scan's peak memory, it never fails a scan. It acts at three levels:

- **Drive loop** (`crates/basemind-engine/src/scanner_drive.rs`): candidates are processed in chunks and the gate is
  consulted between chunks, holding no index batch. Each admit that had to be waited out halves the
  chunk size and worker count, and consecutive clear admits widen them back, so a scan that cannot
  hold its ceiling converges on a narrower, slower pass instead of a dead one.
- **Leaves, advisory** (`admit`): a large-file parse waits, then proceeds after `max_wait`; there is no
  smaller unit of work to fall back to.
- **Document extraction, exclusive** (`admit_exclusive`): over the ceiling at most ONE document is
  admitted at a time (the admission holds a process-wide token), and an otherwise idle process is
  admitted at once, since waiting on an idle process can never free memory. Before extraction a
  document's peak memory is estimated from its header (`crates/basemind-engine/src/extract/doc_cost.rs`: raster pixels,
  OOXML/ODF uncompressed size, per-type factors, 32 MiB floor); one whose estimate exceeds the whole
  ceiling is skipped and counted as too large, with a warning naming the estimate and the limit.

`crates/basemind-engine/src/sysres.rs` (plus `crates/basemind-engine/src/sysres_cgroup.rs`) reports both usage and the *limit* the platform
imposes, which is what makes `stackgraph` possible:

| Platform | Usage | Limit |
|---|---|---|
| Linux, cgroup v2 with an enforced limit | `memory.current` − `inactive_file` | `memory.max`, minimum over the hierarchy |
| Linux, cgroup v1 with an enforced limit | `memory.usage_in_bytes` − `total_inactive_file` | `memory.limit_in_bytes` (sentinel = none) |
| Linux, no enforced limit (no cgroup, no `memory.max`, or one above RAM) | `/proc/self/statm` resident pages | `MemTotal` from `/proc/meminfo`, marked *not enforced* |
| macOS | mach `TASK_VM_INFO` `phys_footprint` | `hw.memsize` |
| Windows | `K32GetProcessMemoryInfo` working set | `GlobalMemoryStatusEx` total physical |
| anything else | unavailable — the gate is a no-op | unavailable |

A reading reports whether its limit is *enforced* (a cgroup limit the kernel kills you for
crossing). Only an enforced limit is measured against the cgroup's working set. Without one — no
`memory.max`, the default for a plain `docker run`, or a limit larger than `MemTotal` — the cgroup
is often shared (a CI runner's service, a desktop session's scope), and its working set counts other
processes and active page cache that throttling this process can never release, so the reading
falls back to the process's own RSS against `MemTotal`.

Readings are cached for 50 ms so an admit point called per file from every rayon worker does not
turn a memory problem into a syscall storm. `stackgraph` budgets **75%** of an enforced limit or **25%**
of an advisory one, floored at 2 GiB so a small container cannot produce a ceiling the ONNX
runtime alone would sit above.

**Not a memory bound, and not a bug:** `SCANNER_STACK_SIZE` (256 MiB, `crates/basemind-engine/src/scanner_file.rs`) is the
per-worker stack *reservation* for the scanner's rayon pool. A thread stack is lazily-committed
virtual address space — only the pages actually touched become resident — so it never counts toward
RSS or a cgroup limit, and it appears in no memory measurement this section describes. It looks
alarming in `ps` output under `VSZ` and is a recurring false lead in memory investigations. It is
sized for deeply nested syntax trees; shrinking it saves nothing and reintroduces stack-overflow
aborts.

## Hardening

`tests/harden.rs` is the real-OSS canary harness. `#[ignore]`-gated; run with:

```bash
cargo test --release --test harden -- --ignored --nocapture
```

It clones 8 upstream repos under `/tmp/basemind-harden/` (`ripgrep`, `tokio`,
`typescript`, `react`, `django`, `requests`, `gin`, plus a shallow `ripgrep`
variant), runs `basemind scan` on each, then sweeps the code tools plus
a representative subset of `git_log` / `git_blame` / `git_diff` calls. Canary assertions catch
regressions:

- **tokio**: `code_refs {name: "spawn"}` ≥ 50 · `find_files {query: "src"}` ≥ 100 ·
  `code_grep {pattern: "fn spawn"}` ≥ 20 · `code_refs {name: "Future", relation: "implementations"}` ≥ 20
- **django**: `code_refs {name: "get"}` ≥ 50 · `git_log {query: "fixed"}` ≥ 20 commits ·
  `git_log {path: "django/db/models/query.py"}` ≥ 10 commits · `git_log {author: …}` ≥ 1 hit
- **react**: `code_symbols {name: "useState"}` > 0
- **ripgrep-shallow**: `any_truncated == true` (shallow-clone signal surfaces)

Every threshold sits well below the `limit` the capture call passes (react captures at `limit: 20`,
django `code_refs` at `limit: 200`), so a canary can never be satisfied merely by hitting the cap —
and never fails because upstream churn moved a count.

Per-repo metrics land at `/tmp/basemind-harden-*.log`.

## Agent comms & split memory

The daemon owns a separate Fjall store for agent communication (singleton per user):

```mermaid
flowchart TB
  subgraph agents["Agents (same machine, multiple repos)"]
    A1["Agent A — repo X"]
    A2["Agent B — repo Y (same workspace)"]
    HK["Hooks\n(session name, announce unread)"]
  end
  subgraph serve["basemind serve (per session: stdio relay to the daemon-hosted MCP router)"]
    MT["MCP tools: memory + agent_*"]
    CC["CommsClient (proxy)"]
  end
  subgraph daemon["basemind daemon (singleton, user-global)"]
    FE["Front-ends: UDS"]
    RULES["Agent rules\n(identity, membership, read positions, wait)"]
    CS["Agent store (agents.fjall, per protocol generation):\nthreads · members · messages · read marks · seen · replay"]
  end
  subgraph cache["Global cache\n~/.local/share/basemind"]
    MEM["memory_by_key (scope, visibility, owner)"]
    LAN["LanceDB memory (+agent_id +visibility)"]
  end
  A1 --> serve
  A2 -->|own serve| daemon
  HK -->|announcing read| daemon
  CC -->|len-prefixed msgpack / JSON-RPC over UDS| FE --> RULES --> CS
  MT --> cache
```

### Why a separate daemon

The daemon is the sole Fjall writer (across all repos on the machine). This allows N `basemind serve`
sessions on the same repo to read concurrently without downgrade-to-read-only races. The daemon is
a singleton enforced by socket-bind-as-lock (a Unix domain socket whose successful bind IS the lock);
stale sockets are reclaimed probe-before-unlink. It auto-starts on first need and stops on explicit `comms stop`.

#### Comms directory layout and protocol generations

The comms directory is `comms/` under the per-user data directory (`~/.local/share/basemind` on
Linux, `~/Library/Application Support/basemind` on macOS, `%APPDATA%\basemind\data` on Windows), or
`BASEMIND_COMMS_DIR`. Everything a daemon owns lives in a protocol-generation subdirectory of it:

```text
comms/
  g1/                 protocol generation 1 (RENDEZVOUS_GENERATION in crates/basemind-engine/src/daemon_lock.rs)
    comms.sock        Unix socket; on Windows the pipe \\.\pipe\basemind-comms-<USER>-<hash of this dir>
    daemon.lock       single-owner flock, held for the daemon's lifetime
    daemon.pid        the holder's record
    agents.fjall/     threads, messages, read marks, seen records (0.34 and later)
    daemon.log  http.addr
  comms.sock ...      releases up to 0.33: the same files, unscoped
```

A binary only looks inside its own protocol generation, so two installed releases of different
generations each run their own daemon and never contact, stop or signal the other's. The protocol
generation is not the comms protocol version (`PROTO_VER`), the scan generation or an index base
generation; it only names where a daemon and its clients meet. A protocol-version mismatch inside one
generation is reported, not resolved by a new directory. `<comms_dir>` elsewhere in
this document means the generation directory. The generation is bumped only when a release must stay
invisible to binaries already released into the current one; a new generation starts with an empty
comms store, and the previous generation's daemon runs until its own sessions end. Generations are
retired by disuse: `basemind comms cleanup` (`src/comms/generation_cleanup.rs`) removes another
generation's directory, or the unscoped files of releases up to 0.33, when its `daemon.lock` is free
and its newest file is older than 30 days. It reads the lock and file ages only, never this binary's
own generation, and runs only when asked.

The machine registry of live daemons is scoped the same way: a daemon registers under
`<data_home>/daemons/g1/`, where a release up to 0.33, which reads only the files directly in
`daemons/`, does not see it. `comms stop --all` and `comms doctor` (`--probe` included) list and
address the daemons of their own generation only. The ceiling on live daemons (`MAX_LIVE_DAEMONS`)
counts every generation's, by reading their registry records and never by contacting them.

Three things are not per generation, and bound what coexistence gives:

- **The workspace stores.** The code index, memory notes, vectors and git history are keyed by
  workspace or repository group and admit one process. When daemons of two generations want the
  same workspace, the first holds it and the second serves no index, memory or git history for it
  until the first exits.
- **The plugin launcher of 0.33 and older.** It still kills every basemind process of another
  version started from the plugin cache, on each of its own launches. Coexistence is complete only
  once no such plugin is installed.
- **The HTTP front-end's default port.** With `BASEMIND_ALLOW_HTTP`, each daemon prefers
  `127.0.0.1:51786`; the second to start binds an OS-assigned port and records it in its own
  `http.addr`. An address set with `BASEMIND_HTTP_ADDR` is never substituted.

Inside one generation there is one daemon, and a client that finds a daemon from another build never
signals one that answers. A daemon of the same or a newer release is never asked to stop: it is
used, or, when it is newer and speaks another protocol, reported (`update this basemind`). An older
one is asked to stop and, if it refuses because it is serving other sessions, is used when the
protocol matches and reported otherwise; until it goes, clients of the newer build on another
protocol have no daemon, and a `basemind serve` relay, at session start as after a restart, holds
requests for ten seconds (longer while a connection attempt that has not failed is running) and
then answers the host itself while it retries with a growing back-off: `initialize`, `ping` and
`tools/list` from the binary (`src/mcp/offline.rs`), any other request with that error. Once it
connects it replays the host's `initialize` to the daemon and sends
`notifications/tools/list_changed`. A daemon that closed its socket gets the whole exit window to
leave. SIGTERM and SIGKILL are reserved for a process still there after it, silent to `Stop` and
`Ping` when asked once more, that the generation's `daemon.pid` names at that moment: the process
whose start and boot are the ones the record holds (a record of an earlier release, which holds
neither, names a process that started no later than it was written). `comms stop`
and `comms stop --all` reclaim a daemon by the same steps and the same function. The full table is
the module doc of `src/comms/singleton.rs`.

### Daemon lifecycle and resource containment

The daemon is spawned detached with `setsid(2)`, in its own comms dir (never an inherited cwd — a
daemon that inherits `/` discovers a workspace root of `/`). It is started with a scrubbed
environment: the spawning agent's `BASEMIND_AGENT_ID` / `BASEMIND_PARENT_AGENT_ID` /
`BASEMIND_THREAD_ID` and the shell's `PWD` / `OLDPWD` are removed, everything else (PATH, HOME, XDG,
proxy and model variables) is inherited.

**`setsid` does not contain the daemon, and no code in basemind can.** It changes the session and
the process group; on Linux the child stays in the **spawning process's cgroup**. A daemon
auto-spawned from an interactive shell therefore lives in that shell's scope, outside whatever
`MemoryMax` an operator configured on a basemind unit, and a process cannot move its own children
into a cgroup it does not control. There is no in-process fix. Anyone who needs an enforced memory
ceiling must make their own unit the thing that *starts* the daemon.

`BASEMIND_NO_AUTOSPAWN=1` is what makes that possible. Set it and basemind connects to a daemon that
is already running but never starts one — the auto-spawn is the only path by which a daemon can
appear outside the operator's unit. Two deliberate exceptions: `basemind comms start` ignores it (an
operator who typed a start command has stated the intent the variable withholds from implicit
callers), and an already-live daemon is still used, because connect-only means *do not start one*,
not *do not use one*. `basemind daemon ensure` honours it, like every other implicit caller.

A working unit — with the install steps, the environment.d wiring, and the commands that verify the
ceiling is real rather than merely configured — ships at `docs/systemd/basemind-comms.service`.

### Request correlation, timeouts and the daemon log

Every client request after `Hello` travels as a `Call { id, request }` and is answered by a
`Reply { id, response }` (since protocol version 4; the current version is 7, which among its changes added the batched
memory reads `MemoryOp::GetMany`, at most 256 keys and 8 MiB of notes per reply, and
`MemoryOp::Stamps`, and the `verify` flag of `Rescan`; `ensure_daemon` asks an older daemon to stop
on its version check, and a skewed peer fails `Hello` with `proto_skew`). A client that abandons a
request mid-flight (a timeout, a cancelled tool call) therefore cannot mistake the late reply for the
next request's answer: stale ids are discarded, and only a drop in the middle of writing a frame forces
a reconnect. Bare requests (status probes, `Hello`) still get an uncorrelated `Response`.

Nothing waits forever. A coordination request must be answered within
`BASEMIND_COMMS_REQUEST_TIMEOUT_SECS` (default 10) and the connect + `Hello` within
`BASEMIND_COMMS_HANDSHAKE_TIMEOUT_SECS` (default 30: a cold daemon answers `Hello` only once its store is open), else the call fails with the retryable
`comms: broker unresponsive`. Forwarded work (scan, embed, memory, git-history, index reads) is
exempt. The stdio relay answers a request the daemon has not replied to within
`BASEMIND_RELAY_REQUEST_TIMEOUT_SECS` (default 180, `0` disables) with a retryable `-32002
backend_timeout` (its message says the backend was told to cancel) and drops the late reply. A
daemon-hosted `index_rescan` follows that cancellation, and the end of its session, at the scan's next
per-file check; a forwarded rescan whose client hung up never runs if it was still queued for a scan
slot, and no longer counts as work that refuses a `Stop`. A scan waits at
most `BASEMIND_SCAN_WAIT_SECS` (default 60) for the blob sweep or another scan of its workspace, then
answers `rescan_busy`.

A pass nobody waits for (the boot catch-up, a watcher's whole-tree pass, the embedding follow-up)
is a background pass and gives way to a client: a client-waited rescan of named paths asks the
background pass holding its workspace's store lock to stop at its next per-file check
(`engine/scan_preempt.rs`), takes the lock, and the background pass resumes once no client waits for
that workspace, with the counts of every attempt added up (a pass coalesced with a client's whole-tree
result adds nothing). Resumes are not counted against a limit; only the drain ends a background pass
early, and a background pass that times out on the lock retries with a growing wait instead of
failing. Only background passes are preempted; a client-waited scan queues behind another as before,
and a whole-tree client rescan does not preempt: it coalesces with the background pass's result, and
when it cannot get the lock within the scan wait its `rescan_busy` names the background pass holding
it and for how long.
The catch-up's embedding follow-up runs in batches of owed documents, one scoped scan each, so the
store lock is released between batches. A `Stop` is refused (`daemon_busy`) for live relays, HTTP
requests and work a client waits on (a forwarded rescan, a blob sweep, a git-history sync a client
requested); a hosted workspace's catch-up and embedding passes and its own git-history syncs are
passive work: the stop cancels the passes through the drain token and answers once they ended, at
most ten seconds on, and only then signals the daemon to shut down (a sync cannot be cancelled and
is waited for only that long). A rescan naming only paths that are missing on disk and not in the
index does nothing and reports no error. The wait of `agent_inbox {wait_secs}` is capped at 40 s
(`MAX_WAIT_SECS`; more is refused, not clamped) and belongs to the daemon:
`AgentHub::wait_and_read` (`src/comms/agents_hub.rs`) reads, then sleeps on the store's arrivals
signal and reads again, and ends when a read returns messages, at the deadline, when the client
goes away, or when the daemon drains.

The detached daemon's stdout and stderr are appended to `<comms_dir>/daemon.log` (mode 0600,
rotated to `daemon.log.1` past 8 MiB at spawn and trimmed in place while running). `basemind comms
doctor` prints the path for every comms daemon (`log` in `--json`).

### Daemon runtime, store access and early accept

The daemon is mostly an idle I/O relay, so it runs a small multi-thread tokio runtime of 8 async
workers (`DAEMON_ASYNC_WORKERS` in `src/cli/comms_daemon.rs`) and a capped blocking pool. The comms
agent store is Fjall, so every call is blocking disk I/O. Handlers never run it on a worker: the
`AgentHub` (`src/comms/agents_hub.rs`) hands each agent request to `spawn_blocking`, and the machine
registry's calls go through `Broker::registry_blocking` (`src/comms/daemon_store_blocking.rs`). The
store serializes its own writes on its writer mutex (`src/comms/v2/store/mod.rs`), under which each
operation reads a snapshot, stages its rows and commits them in one batch. A slow disk therefore
cannot stall `Ping` or `Status` on another link.

On Unix the singleton socket is accepted before the store has finished opening (`EarlyAccept` in
`src/comms/frontend_uds.rs`). Until the broker is published, only `Ping` is answered, so
`ensure_daemon` sees a healthy daemon. Every other request, and relay connections, park until the
broker exists and are then served as if they had arrived afterwards; nothing is dropped.

### Relay replay

No agent tool has an idempotency field. The stdio relay (`src/stdio_relay.rs`) stamps every agent-tool
request with a random key and re-sends the same key when it replays the request after a daemon
restart; the daemon deduplicates a post on `(actor, thread, key)`, a thread-creating post on
`(actor, key)`, and stores the ranges a marking read delivered against the key so a replay returns
them again. Entries live one hour. CLI and hook calls have no relay and no key. Details:
[`comms-v2.md`](comms-v2.md) "Replay".

The relay reconnects with a 250 ms to 5 s backoff and re-sends each in-flight request at most once
(5 s replay timeout), but only when re-sending is safe:

- the read methods `ping`, `tools/list`, `resources/list`, `resources/read`,
  `resources/templates/list`, `prompts/list`, `prompts/get` and `completion/complete`;
- every call to a read-only code or git tool;
- every call to an agent tool, which carries the relay's key.

Every other in-flight request is answered with a retryable `-32001 backend_restarted` rather than
guessed at, and a request the backend never answered within the relay deadline gets `-32002
backend_timeout`.

### Evidence a killed process leaves behind

A `SIGKILL` runs none of a process's code, so the OOM case — the one issue #62 is about — used to
leave nothing at all. `scan_evidence.rs` covers it: a full-tree scan writes
`<workspace_cache_dir>/scan-inflight.json` before it starts and removes it on `Drop`, so a surviving
file proves the process never ran its destructors; the record's `phase` says how far it had got and
`root` names what it was scanning. `basemind comms doctor` lists every such record whose pid is dead
(filesystem-only, no RPC, so it stays usable on a wedged machine) and `--clear-fatal` acknowledges
them. Alongside it, a periodic `rss_mb` / `ceiling_mb` line makes
the growth curve that led to the kill reconstructable from the log. The sampler reads the footprint
every 200 ms and each line also carries `window_peak_mb` (the maximum since the previous line) and
`process_peak_rss_mb`; a gibibyte jump above anything already logged writes a `spike=true` line at once,
so a transient shorter than the 5 s line interval is still visible.

### Identity, threads and messages

One resolver names the principal for `serve`, the CLI and the hooks: `BASEMIND_AGENT_ID`, then
`comms.agent_id`, then `<host>-<repo>-<6 hex of blake3(root)>` with the host from `BASEMIND_HOST`,
which the plugin launchers set. A call may carry `as` to act as the sub-identity
`<principal>.<name>`. The principal and root are fixed per connection by the `Hello`; nothing in a
request body names the sender.

A thread is created by a post with a `subject`, belongs to the creator's repository, and is open to
it unless created with `to` (invitation-only). Membership belongs to the principal; a read position
belongs to the actor, and reading marks read (`peek` does not). Messages are `<thread>.<seq>`;
bodies are stored with the message and returned inline, cut at 4 KiB in a listing and whole by `id`.
The daemon owns the wait (`wait_secs`, 0 to 40): the store never blocks. The announcing read the
hooks use returns front matter only and advances a separate announcement mark. The sweep alone
deletes: messages after 30 days or past 1,000 per thread, threads idle 30 days. Normative detail:
[`comms-v2.md`](comms-v2.md); decision: [ADR-0021](adr/0021-agent-comms-v2.md).

The agent store is `agents.fjall` in the protocol generation's directory
(`<comms dir>/g<N>/agents.fjall`), versioned by `COMMS_STORE_VER` independently of the release. A
new generation starts empty; the previous generation's store is not imported and the legacy
`store.fjall` is left in place.

### Split memory

Repo memory is namespaced by `(scope, visibility, owner)`: the `memory_by_key` Fjall key is
`(scope, vis_byte, owner, key)` and the LanceDB memory table has `agent_id` + `visibility` columns.
Group memory (`visibility=group`, default, `owner=""`) is shared across agents in a repo; individual
memory (`visibility=individual`, `owner=agent_id`) is keyed to the agent id the workspace resolved
when it opened, so every caller of that workspace shares it. The vector tables are
guarded by `VECTOR_STORE_VER`, a table-layout version independent of the release minor (ADR-0037); a
mismatch wipes them and the notes re-embed into them.
The notes are not: `memory.fjall` carries its own version (`store_meta`), is never wiped, and a
store a newer basemind wrote is refused for memory operations only ("written by a newer
basemind"), while the code index of the same workspace opens and serves as usual.

The Fjall half (`memory_by_key`) is the truth for a note. Its vector row only makes the note findable
by meaning: `memory_search` joins every hit against `memory_by_key`, drops a hit whose note is gone or
was rewritten since the row was embedded, and answers from the note. The rows live beside the notes
(`<cache>/cache/repos/<group>/memory.lance/<model>-<dim>-<hash>/`, one store per embedding model) and are
rebuilt from them: a search embeds the notes without a current row and removes the rows whose note
is gone or has no text, a bounded number per call, which is also what fills a store after it is
wiped or first opened. A row holds the note's vector and tags, never its text. A save or a delete
is fsynced before it is acknowledged.

A process stops looking once it has found a namespace level, for five minutes, doubled after each
look that found nothing to do up to an hour. A save that wrote no row (the embedding failed, or was
left for later) ends that at once: in its own process directly, and in every other by rewriting
`memory-rows-owed` in the group directory, which a search reads before it trusts a namespace to be
level. A note saved again while a backfill is embedding it keeps the row of the
later save: a write removes only rows of the same or an earlier write of the note, and the backfill
reads the notes it embedded once more before it calls the namespace level. The join tells a current
row from a stale one by the notes' `updated_at` alone and reads whole only the notes it may serve, in
batches of at most 256 keys per request (the daemon refuses a larger one) and 8 MiB of notes per
reply (the daemon stops early and the caller asks again for the rest).

The Fjall half is stored once per repo group, not per
view: `<cache>/cache/repos/<group>/memory.fjall/`, where `<group>` is the blake3 of the canonical main
worktree root (the parent of the git common dir), so every linked worktree of a clone shares it; a
root outside git uses its own workspace key. The daemon stays the sole writer and holds one handle per
group. No garbage collector lists `repos/`: budget eviction and the orphan reaper only touch
`workspaces/<key>/`, so evicting a cold workspace never deletes memory. On open, rows an older build
left in a view's own `memory_by_key` keyspace are merged into the group store (last writer wins by
`updated_at`; ties keep the larger payload) and the view's keyspace is dropped, before any
schema-mismatch wipe. A seeded worktree view therefore carries no memory after its first open.

### Worktree registry

The daemon maintains a registry of the workspaces it has seen and each repo's worktrees and local
branches, populated from git plumbing when a comms `Hello` names a root. A root refreshed in the
last five minutes is left as it is, since every prompt hook says `Hello`, and a root that resolves
to the filesystem root is not registered. It is read-only to serving sessions and
listed by `basemind workspace workspaces` / `worktrees` / `branches`; it has no MCP tool and holds
no claims.

## Agent launch

A lead agent can start a peer agent in another harness and talk to it over agent comms (ADR-0040,
ADR-0044). The provider layer is the `crates/basemind-agents` library: one synchronous adapter per
harness protocol (Claude Code's `stream-json`, Codex's `app-server`, and the Agent Client Protocol
for Cursor, Gemini CLI, Grok Build, Hermes Agent and OpenCode), each turning a launch into a session
of typed events (text, tool call, approval request, finished, error) that takes approve, deny,
follow-up and stop. It depends on no other basemind crate. A launch has two halves: the trusted
`LaunchConfig` from the operator's configuration (harness and executable, root, identity,
environment, injected MCP server, permission mode, opt-ins, caps) and the `LaunchRequest` a model
may choose (the brief, a working directory under the root, a model and an effort, and a wall time
and turn count clamped to the caps).

Only `basemind serve --lead` hosts a launcher (Unix, `comms` builds; `src/lead/`). That one process
reads the operator's `agents.toml` from basemind's configuration directory under the account's home
(found from the user database, never `HOME`), builds the supervisor and lists `agent_launch` and
`agent_stop` on its own stdio (`src/mcp/lead_tools.rs`). The daemon, its HTTP front-end, a plain
`serve` and the CLI never list or answer them, and a repository's `basemind.toml` `[agents]` table is
ignored with a warning. Without the file, launching stays off and the tools are not listed.
`serve --lead --agents-policy <absolute file>` reads a throwaway file instead of the user-level one,
under the same file checks (owned by the user, writable by nobody else, outside the workspace) and
logs a warning naming it, so a launch round trip can be tried without touching the operator's own
policy.

A launched agent runs at depth 1 in a worktree of its own, with every approval request denied and
no permission bypass. It gets `BASEMIND_AGENT_ID`, `BASEMIND_HOST`, `BASEMIND_AGENT_DEPTH` and
`BASEMIND_LAUNCH_TOKEN`, and `basemind serve` injected as an MCP server in the harness's own form,
so it reaches the same daemon and posts as the identity its lead announced. Each lead's launches are audited.
