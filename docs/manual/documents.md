# Documents

The code map holds code only. Prose, data and config files (Markdown, reStructuredText, CSV, JSON,
YAML, TOML, XML, INI and the like) and binary documents (PDF, Office, HTML, email, notebooks) form
the document tier: a scan extracts and chunks them, and `docs_search` ranks the passages by meaning
and by words, then cites each hit (path, pages, section, lines).

| Question | MCP call | CLI |
|---|---|---|
| Where is a topic discussed? | `docs_search {"query":"how releases are versioned"}` | `basemind docs search "how releases are versioned"` |
| Only PDFs | `docs_search {"query":"…","format":"pdf"}` | `basemind docs search "…" --format pdf` |
| Only under a directory | `docs_search {"query":"…","path":"docs/"}` | `basemind docs search "…" --path docs/` |
| Only paths matching a glob | `docs_search {"query":"…","path":"docs/**/*.md"}` | `basemind docs search "…" --path "docs/**/*.md"` |
| One exact MIME type | `docs_search {"query":"…","mime_type":"application/pdf"}` | `basemind docs search "…" --mime-type application/pdf` |
| Documents with a keyword | `docs_search {"query":"…","keywords":"rate limit"}` | `basemind docs search "…" --keywords "rate limit"` |
| Documents naming a person | `docs_search {"query":"…","entity":"PERSON"}` | `basemind docs search "…" --entity PERSON` |

The hidden `memory documents` command is the same search under its earlier name.

## Contracts

- `docs_search` answers in every build. The release binary carries the `documents` feature and ranks
  each query by meaning and by words; a build without it ranks the documents a scan stored by
  keyword only and says so in the answer's `notice`, with the vector lane in `lanes_unavailable`;
  an installed `documents` component adds the semantic lane back (ADR-0064). Documents must be
  scanned first: `basemind scan`.
- `format` is one of `pdf`, `office`, `html`, `markdown`, `email`, `notebook`, `text`, `other`.
  `path` is a repository-relative prefix, or a glob over the whole path when it holds `*`, as in
  the code tools. Filters apply before ranking.
- `keywords` are whole keywords, comma-separated, any one matching, matched against the phrases the
  extractor stored: `flood response` matches a document whose keyword is `flood response`, `flood`
  does not. `entity` keeps chunks naming an entity of that category and needs a build with
  named-entity recognition. Both read what a scan extracted and both extractors are off by default:
  set `[documents.keywords] enabled = true` and `[documents.ner] enabled = true`, then rescan.
  With the extractor off, or an `entity` category the extractor never emits (the call lists the
  accepted ones), the filter is an error, not an empty result.
- Plain text, logs, CSV, JSON, YAML and TOML are chunked from the file itself, so every hit cites
  its lines. `code_grep` still searches them as text and `find_files` still lists them.
- Structured data (JSON, JSON Lines, YAML, TOML, CSV, TSV, XML) is not embedded by default: it is
  ranked by its words, not by meaning. `[documents] embed_exclude` holds that default list; setting
  it replaces the list, so `embed_exclude = []` embeds those formats too.
- Tests and test data stay out of the document tier by default. Test code under a test path
  (`tests/`, `test_*/`, `*_tests/`, `__mocks__/`, `*_test.*`, `*.spec.*` and the rest of
  `[scan] test_globs`) stays in the code map, marked as test, and is never embedded. Test data
  (`test_data/`, `testdata/`, `*_test_data/`, `__snapshots__/`, `golden/`, `*.snap`, and the JSON,
  YAML, CSV, XML and text files under a test, fixture or mock directory) is only listed
  (`[scan] list_only`): `find_files` lists it, nothing extracts, chunks, indexes or embeds it. A
  `!pattern` entry in those lists re-includes a path.
- Structured data certain to pass `[documents] max_chunks_per_document` (at least
  `max_characters` × (`max_chunks_per_document` + 1) bytes) is skipped before it is read, as too
  large, instead of being chunked and indexed without vectors.
- Archives (`.zip`, `.tar`, …) are never extracted. Which files become documents, the embedding
  model and the size and time limits are set in the `[documents]` table of `basemind.toml`.

## Isolating document extraction

By default extraction runs on a thread of the scanning process (`isolate = "thread"`). A thread that
overruns `[documents] extraction_timeout_secs` is abandoned, not stopped, and nothing contains a
native crash in a parser: a segfault takes the whole process down, and in the daemon that is every
workspace it serves. For files you do not control, an operator can run extraction in worker
processes instead:

```toml
# settings.toml, the user settings file (see basemind manual environment)
[documents]
isolate = "process"       # as BASEMIND_DOCUMENTS_ISOLATE
workers = 4               # as BASEMIND_DOCUMENT_WORKERS, the default
worker_memory_mb = 4096   # as BASEMIND_DOCUMENT_WORKER_MEMORY_MB, 0 disables the ceiling
worker_cpu_secs = 600     # as BASEMIND_DOCUMENT_WORKER_CPU_SECS, 0 disables the ceiling
worker_sandbox = "auto"   # as BASEMIND_DOCUMENT_WORKER_SANDBOX: "auto", "off" or "require"
```

`index_status` reports the mode as `document_isolation`.

- **Only the operator sets it.** A `[documents] isolate`, `workers`, `worker_memory_mb`,
  `worker_cpu_secs` or `worker_sandbox` in a repository's `basemind.toml` is ignored with a warning.
- **What runs in a worker.** Parsing the document, chunking it and applying
  `max_chunks_per_document`: the hidden `extract-worker` command of the same binary, a pool
  of up to `workers` processes started on demand and replaced after 256 documents. Embedding stays in
  the scanning process, so the stored document is the one `thread` mode stores.
- **A worker that dies costs one document.** The file is reported failed (`worker_crashed`; the
  scan summary counts it under `failed`) and the scan goes on with a fresh worker. A worker that
  does not answer within twice the extraction timeout plus five seconds is killed and its file
  reported failed (`worker_timeout`). A worker that reports its own timeout is killed as well, which
  ends the thread it abandoned; that file is tombstoned as in `thread` mode.
- **Each worker has memory and CPU ceilings.** The worker applies `worker_memory_mb` as `RLIMIT_AS`
  and `worker_cpu_secs` as `RLIMIT_CPU` to itself before it reads a document; on Windows it joins a
  job object with a per-process memory limit and a per-process user-time limit instead. Defaults are
  4 GiB and 600 seconds, and `0` disables either ceiling. macOS does not implement a finite
  `RLIMIT_AS` (`setrlimit` returns `EINVAL`), so the memory ceiling is Linux/BSD-only there and the
  worker notes it at debug level and runs without it. A worker ended by a ceiling is reported failed as
  `worker_limit` (the `ExtractError::DocWorkerLimit` variant names `memory`, `cpu`, or `resource`
  where Windows can only report that a job-object ceiling ended it), and the scan continues with a
  fresh worker. The parent classifies the death against the ceilings the worker itself reported
  applying and the peak memory/CPU it used, so a parser that aborts far below a ceiling stays
  `worker_crashed`; a document tombstoned by a limit is not retried until it or the limits change.
- **Worker memory is part of the footprint.** The footprint the admission gates sample adds each
  live worker's resident set, so workers slow admission under `[resources] max_footprint_mb` like any
  other lane. On Linux under an enforced cgroup limit the cgroup reading already charges the children
  and is used as it is.
- **A library embedding the engine** names the `basemind` binary in `EngineConfig.doc_isolation`'s
  `program`; by default the worker is the running executable. The same `doc_isolation` field carries
  the two ceilings.

### The worker sandbox

Each worker confines itself before it reads a document, so a parser that is exploited reaches only
what the sandbox allows. The scanning process stages each document into the worker's own scratch
directory (a hard link, else a copy, removed after the answer), because a worker serves many
documents and a sandbox cannot be widened after it is applied. The worker then reads that copy and
nothing else of the user's. `worker_sandbox` chooses the behaviour:

- `auto` (the default): apply every layer the platform offers. A layer it lacks is logged once as a
  warning, with what that leaves open, and the worker runs without it.
- `require`: a worker that cannot apply every layer answers each document with a failure instead of
  parsing it unsandboxed.
- `off`: no sandbox and no staging; the worker reads the document where it is.

What each platform isolates:

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Reads | Landlock: the scratch directory, the system library and font paths, the executable's directory and the tessdata directory | Seatbelt: the home directories and volumes (`/Users`, `/Volumes`, `/home`) are denied; the scratch directory, the executable's directory and the tessdata directory are re-allowed | not isolated |
| Writes | Landlock: the scratch directory and `/dev/null` | Seatbelt: the scratch directory and `/dev/null` | low integrity level: the scratch directory (labelled low by the scanning process) |
| Network | seccomp denies `socket`, `connect`, `bind`, `listen` and `accept`; Landlock denies TCP bind and connect on ABI 4 and later | Seatbelt `deny network*` | not isolated |
| New processes | seccomp denies `execve`, `fork` and `clone` without `CLONE_THREAD` (threads still start) | Seatbelt denies fork and exec | job object with one active process |
| Also denied | `ptrace`, `process_vm_*`, `io_uring`, `bpf`, `mount`, `unshare`, `setns`, `chroot` | | UI access through the job object |
| Needs | seccomp: any supported kernel. Landlock: Linux 5.13 or later with the `landlock` security module enabled; without it only the seccomp layer applies | `sandbox_init`, present on every supported macOS | the `icacls` that ships with Windows |

What the sandbox changes for documents:

- **OCR cannot download trained data.** The worker has no network. Set `[ocr] tessdata_dir` to a
  directory that already holds the languages you need, or run OCR with `worker_sandbox = "off"`.
- **A model or font cache outside the system paths is not readable** in the worker. Document
  extraction reads fonts from the system font directories only.
- **Windows reports an incomplete sandbox.** It cannot confine reads or the network without an
  AppContainer, so under `auto` it logs that once and `require` refuses every document there.
- **The environment is not cleared.** The worker inherits the scanning process's environment
  variables; the sandbox limits what it can reach, not what it already knows.

The Linux, macOS and policy-table tests run on their platforms in CI. The Windows layers were
written against the documented API and have no test on a Windows machine in this change; treat the
gap as open until one exists.

What this does not cover:

- **The worker is a fault boundary first.** A sandbox escape or a kernel bug defeats it; it narrows
  what an exploited parser can do, it does not make hostile files safe to process.
- **Code files are parsed in the scanning process.** Tree-sitter grammars (loaded as shared
  libraries) run in-process in both modes. For untrusted code, turn the document and OCR tiers off
  or run the whole scan in a container.
- **It costs time.** Each worker starts a process and loads the extractor's models on first use, and
  every extracted document crosses a pipe. Measure on your corpus before turning it on for a large
  one.

### Measuring the cost

`examples/doc_isolation_bench.rs` extracts every supported document under a directory with `workers`
concurrent callers, in thread mode and then in process mode, and prints documents per second for each
with the pool size. Embedding is off in both, so it compares what a worker does: parsing and
chunking.

```sh
cargo build --release --features documents
cargo run --release --features documents --example doc_isolation_bench -- \
  benchmarks/eval/docs/corpus target/release/basemind 4 5
```

The arguments are the corpus directory, the release `basemind` the workers run as, the pool size
(default 4) and the measured rounds (default 5, after one warm-up round). The evaluation corpus holds
Markdown, HTML, PDF and Office documents, so the process-mode figure includes the parsers the
isolation exists for. The cost depends on the mix: a corpus of small text files pays the pipe and
process start for little parsing work, a corpus of large PDFs pays it once per many seconds of parsing.

## Embedding tiers

`[documents] embedding_preset` picks the embedding tier. The default is the ONNX `balanced` preset, which downloads its model on first use. `static-hash` is a built-in tier that embeds in process with a deterministic hashing backend: no model file, no network, and weaker semantic recall than an ONNX preset. Vectors carry the tier in their model key, so changing the preset (or a static backend's version) re-embeds the index on the next scan instead of mixing vector spaces.
