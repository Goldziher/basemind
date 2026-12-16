# Environment variables

Configuration that belongs to a repository lives in its `basemind.toml`. These variables are the
operator's: a repository cannot set them, so the grants among them cannot be turned on by a cloned
repository.

Every boolean variable, including the `BASEMIND_DOCUMENTS_*` switches and the status line's, reads
`1`, `true`, `yes` or `on` as true and `0`, `false`, `no` or `off` as false, in any case. A blank
value counts as unset. Any other value is an error that names the variable: the command refuses to
run, and the status line shows the error in place of its output. `BASEMIND_ALLOW_EXTRA_ROOTS` and
`BASEMIND_ALLOW_DEPENDENCY_ROOTS` are the exceptions: they also take a path list, so any other value
is read as that list, and a misspelling such as `tru` is a relative entry, ignored with a warning,
that grants nothing.

The scope says what reads a variable: `CLI` is any `basemind` command, `serve` included; `daemon`
is the background daemon, which inherits the environment of the command that started it;
`launcher` is the plugin's `mcp-launch.sh`; `hook` is a plugin hook or the status line; `wrapper`
is the npm or pip package.

## Locations

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_DATA_HOME` | the platform data directory | CLI, daemon | The data directory holding the cache, the daemon's files and telemetry. |
| `BASEMIND_COMMS_DIR` | under the data directory | CLI, daemon | The daemon's rendezvous directory. |

## Grants

Each grant is off unless true.

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_ALLOW_ANY_ROOT` | off | CLI, daemon | Index a directory that is neither a git repository nor holds a `basemind.toml`. A filesystem root is refused regardless. |
| `BASEMIND_ALLOW_EXTRA_ROOTS` | off | CLI, daemon | Honour `[scan] extra_roots`, directories outside the repository: true for every workspace, or a list of workspace roots. |
| `BASEMIND_ALLOW_DEPENDENCY_ROOTS` | off | CLI, daemon | Read `[documents.dependencies]` package roots outside the repository, in the same forms. |
| `BASEMIND_ALLOW_FOLLOW_SYMLINKS` | off | CLI, daemon | Honour `[scan] follow_symlinks = true`. |
| `BASEMIND_ALLOW_REPO_CREDENTIALS` | off | CLI, daemon | Let `[scan] floor_allow` index credential files (`.env`, `*.pem`, keys). |
| `BASEMIND_ALLOW_HTTP` | off | daemon | Bind the daemon's streamable-HTTP MCP front-end on loopback. |
| `BASEMIND_ALLOW_HTTP_REMOTE` | off | daemon | With `BASEMIND_ALLOW_HTTP`, let a non-loopback `BASEMIND_HTTP_ADDR` bind. The transport is plain HTTP, so the bearer token crosses the network in cleartext; prefer a loopback address reached through an SSH tunnel or a TLS reverse proxy. Without it such an address is refused. |

## OpenTelemetry export

Read only by a build with the `otel` feature; `basemind manual observability` has the standard
`OTEL_*` variables and the rest.

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_OTEL_FILE` | unset | CLI | Where the file exporter writes OTLP JSON Lines spans. Setting it alone turns the file export on; an `OTEL_TRACES_EXPORTER` that omits `file` overrides it with a warning. |
| `BASEMIND_OTEL_METRICS_FILE` | `BASEMIND_OTEL_FILE` plus `.metrics` | CLI | Where the file exporter writes metrics. |
| `BASEMIND_OTEL_FILE_MAX_BYTES` | `67108864` | CLI | The size past which the file exporter drops what it would write and counts the dropped spans. |

## Daemon and agents

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_NO_AUTOSPAWN` | off | CLI | Connect to a running daemon but never start one, for a daemon run by a service manager. A CLI query otherwise starts the daemon; with this set it runs in process and queues behind other one-shot queries for up to 15 s. |
| `BASEMIND_MAX_DAEMONS` | `8` | CLI, daemon | Ceiling on live daemons of a kind; a spawn over it is refused. |
| `BASEMIND_DAEMON_BINARY` | the running executable | CLI | The `basemind` binary a daemon is spawned from, for a host that is not itself `basemind`. |
| `BASEMIND_AGENT_ID` | derived from the session | CLI, hook | This checkout's agent id for messaging. |
| `BASEMIND_HOST` | set by the launcher | CLI, launcher, hook | The agent harness, such as `claude` or `codex`, part of the agent identity. |
| `BASEMIND_RELAY_REQUEST_TIMEOUT_SECS` | `180` | CLI | Deadline for one request through the stdio relay; `0` disables it. |
| `BASEMIND_SCAN_WAIT_SECS` | `60` | daemon, CLI | Longest a scan waits for the blob sweep or another scan of its workspace before it answers `busy`; `0` answers at once. |
| `BASEMIND_COMMS_REQUEST_TIMEOUT_SECS` | `10` | CLI | Deadline for one daemon request. |
| `BASEMIND_COMMS_HANDSHAKE_TIMEOUT_SECS` | `30` | CLI | Deadline for connecting to the daemon and its handshake. |
| `BASEMIND_COMMS_IDLE_REAP_SECS` | `600` | daemon | Idle time after which a daemon with no connections and no work exits. |
| `BASEMIND_COMMS_IDLE_CHECK_SECS` | `60` | daemon | How often the daemon checks whether it is idle. |
| `BASEMIND_COMMS_BOOTSTRAP_SECS` | `120` | daemon | Time after which a daemon nothing ever connected to exits. |
| `BASEMIND_DAEMON_HEAVY_CONCURRENCY` | a quarter of the cores, 2 to 4 | daemon | Heavy calls (`index_rescan`, `code_search`, `docs_search`) run at once. |
| `BASEMIND_DAEMON_MEDIUM_CONCURRENCY` | half the cores, 2 to 8 | daemon | Whole-corpus reads (`code_grep`, `code_refs` importers and cycles, the CLI's impact, cycles, deadcode and overview) run at once. |
| `BASEMIND_DAEMON_QUEUE_WAIT_MS` | `2000` | daemon | How long a heavy or whole-corpus call waits for a slot before it is answered `server_busy`. |
| `BASEMIND_WARM_READ_STACKS` | `3` | daemon | Workspaces whose read stacks the daemon keeps loaded at once. |
| `BASEMIND_HTTP_ADDR` | `127.0.0.1:51786` | daemon | Address of the HTTP front-end `BASEMIND_ALLOW_HTTP` enables, `host:port`; a non-loopback address is warned about. |

The three admission settings apply to the whole daemon, which serves every workspace on the
machine, so they have no `basemind.toml` key. `index_status` reports each class's `limit`, `in_use`
and `queued` under `admission`.

## Network

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_OFFLINE` | off | CLI, daemon, launcher | Never download a grammar, a component or a model, for this process and the daemon it starts; a missing one is an error naming it. Sets `HF_HUB_OFFLINE` for the models, and maps onto the engine's `models.offline` policy (as do `HF_HUB_OFFLINE` and `HUGGINGFACE_HUB_OFFLINE` set true), under which the embedder and reranker refuse an uncached model with an error naming it and `basemind models prefetch`. The npm and pip installers run before basemind and still download an uncached binary. |
| `BASEMIND_RELEASE_BASE_URL` | GitHub | launcher, CLI, daemon | Download releases and component archives from a mirror instead of GitHub (`https://`, `file:///` or a loopback `http://` URL; layout in `docs/network.md`). |
| `BASEMIND_COMPONENT_STORE` | none | CLI, daemon | Read-only component stores searched before the cache, separated like `PATH`. Each is verified once per process, on first use, never written, and refused when another user could replace its contents. |
| `BASEMIND_COMPONENT_CACHE` | `<data home>/components` | CLI, daemon | Writable component cache root. An override runs without alef's verified stamp. |
| `BASEMIND_COMPONENT_VECTOR_STORE` | unset | CLI, daemon | Route a workspace's vector reads through the installed `semantic` component instead of this build's LanceDB store. Off by default: the scan still writes its rows locally until the write path moves, so only the #854 acceptance run and the retrieval benchmark set it. |

`HF_ENDPOINT` redirects the Hugging Face model downloads (default `https://huggingface.co`) and
`TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL` the grammar manifest (`https://` or `file://`), for a
mirror. Every outbound host, and what triggers each download, is listed in `docs/network.md`.

## Daemon ceilings

The daemon clamps every workspace's `basemind.toml` to these; a repository can lower a value but
not raise it. `BASEMIND_DAEMON_MIN_DEBOUNCE_MS` is a floor instead.

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_DAEMON_MAX_SCAN_THREADS` | `4` | daemon | `[resources] scan_threads`. |
| `BASEMIND_DAEMON_MAX_EMBED_THREADS` | `4` | daemon | `[resources] embed_threads`. |
| `BASEMIND_DAEMON_MAX_EMBED_BATCH` | `8` | daemon | `[resources] embed_batch_size`. |
| `BASEMIND_DAEMON_MAX_CONCURRENT_DOCUMENTS` | `4` | daemon | `[resources] max_concurrent_documents`. |
| `BASEMIND_DAEMON_MAX_FOOTPRINT_MB` | `3072` | daemon | `[resources] max_footprint_mb`, also when the file leaves it on `auto` or `off`. |
| `BASEMIND_DAEMON_MAX_MAP_CACHE_MB` | `1024` | daemon | `[resources] max_map_cache_mb`. |
| `BASEMIND_DAEMON_MAX_CANDIDATES` | `2000000` | daemon | `[scan] max_candidates`. |
| `BASEMIND_DAEMON_MAX_FILE_BYTES` | `67108864` | daemon | `[scan] max_file_bytes`. |
| `BASEMIND_DAEMON_MAX_DOCUMENT_BYTES` | `536870912` | daemon | `[documents] max_file_bytes`. |
| `BASEMIND_DAEMON_MAX_DOCUMENT_PAGES` | `5000` | daemon | `[documents] max_pages`. |
| `BASEMIND_DAEMON_MAX_EXTRACTION_SECS` | `1800` | daemon | `[documents] extraction_timeout_secs`. |
| `BASEMIND_DAEMON_MAX_CHUNKS_PER_DOCUMENT` | `20000` | daemon | `[documents] max_chunks_per_document`. |
| `BASEMIND_DAEMON_MIN_DEBOUNCE_MS` | `50` | daemon | `[watch] debounce_ms`. |

## Derived memory limits

No environment variable sets these; each follows `[resources] max_footprint_mb` (the ceiling the
footprint gate enforces, in MiB) and keeps its fixed default when no ceiling is known (`off`, or an
unreadable machine). Lower the ceiling and they shrink with it; raise it and they grow only up to
the stated cap.

| Limit | No ceiling | With a ceiling of `L` MiB |
|---|---|---|
| Resolve warm-up resident-set ceiling (the warm-up holds its next job above it, then leaves the file to the resolve pass) | 3 GiB | 3/8 of `L`, between 256 MiB and 3 GiB |
| Document extraction budget in flight | 3 GiB | half of `L`, at most 3 GiB |
| Stack-graph stitching admission budget | 2 GiB | a quarter of `L`, between 256 MiB and the cap |
| Cap of the stitching budget | 4 GiB | 4 GiB, or an eighth of `L` when that is more (ceilings past 32 GiB) |

The warm-up reads the process resident set once per 20 ms and shares the reading across its
threads, so a scan of many unchanged files does not spend its system time on per-file reads.

## Indexing and cache

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_GH_INDEX` | on | CLI, daemon | False turns the git-history index off; history queries then walk git. |
| `BASEMIND_GIT_DISCOVER_PARENTS` | off | CLI, daemon | True indexes an ancestor repository's history for a workspace that is a subdirectory of it. |
| `BASEMIND_GRAMMAR_OFFLINE` | off | CLI, daemon | Never download a grammar; a missing one is reported instead. Takes the values `BASEMIND_OFFLINE` takes. |
| `BASEMIND_MODEL_CACHE_DIR` | Hugging Face default (`HF_HUB_CACHE`, `HF_HOME`, the platform cache) | CLI, daemon | Base directory of the embedding and reranker model cache; a relative path is resolved against the current directory. The engine's `EngineConfig::models.cache_dir` is the same setting for a library user, and `EngineConfig::models.offline` the offline policy. |
| `BASEMIND_TOKENIZER_CACHE_DIR` | Hugging Face default (`HF_HUB_CACHE`, `HF_HOME`, the platform cache) | CLI, daemon | Base directory of the tokenizer cache, exported to the Hugging Face client as `HF_HUB_CACHE` because the tokenizer download takes no directory of its own. A model without `BASEMIND_MODEL_CACHE_DIR` follows it. A relative path is resolved against the current directory. |
| `BASEMIND_RESOLVE_WARM` | on | CLI, daemon | `off` skips the reference-resolution warm-up during a scan, for measuring a scan without it. |
| `BASEMIND_RESOLVE_FLUSH_MB` | `64` | CLI, daemon | Index rows, in MiB, the reference-resolution pass lets sit unflushed in memory between chunks; past it the largest memtables are flushed to disk, down to half the bound. Lower it to cut the pass's peak memory at the cost of more flushes; `0` never flushes between chunks. A value that is not a whole number is ignored with a warning. |
| `BASEMIND_PARSE_TIMEOUT_MS` | `5000` | CLI, daemon | Time after which parsing one file is abandoned. |
| `BASEMIND_MIN_FREE_MB` | `512` | CLI, daemon | Headroom a scan needs free on disk on top of its size estimate (1.5 times the index, plus the index rows, blobs and vectors of the files no file map lists yet; `upgrade --plan` uses the same estimate), or it refuses. |
| `BASEMIND_TESSDATA_DIR` | unset | CLI, daemon | Directory holding the `<lang>.traineddata` files OCR reads (`documents-ocr` builds). With it set, OCR downloads nothing: a missing file makes OCR unavailable, with a warning naming the file, and the rest of the document tier still runs. Unset: `[ocr] tessdata_dir` in the user settings file (below), else xberg resolves the file and downloads a missing one from a pinned revision, refusing a file whose SHA-256 differs from its pin. `basemind models prefetch --ocr eng` fills the directory ahead of use: it verifies the pinned SHA-256 and size before publishing, and moves a file that is not the pin aside as `eng.traineddata.unverified` instead of skipping it. A pinned file already in an operator-supplied directory is hashed; when it differs from the pin, both hashes are logged once and the file is still used (the operator chose the directory and may supply other trained data on purpose). A repository's `[documents.ocr] tessdata_dir` is ignored with a warning. |
| `BASEMIND_CACHE_BUDGET_MB` | `min(20 GiB, (cache size + free space) / 2)` | CLI, daemon | Budget for the cache in MiB, enforced by eviction (`0`: unlimited). Unset: `[cache] budget_mb` in the user settings file (below), else the default; the free space is that of the cache's volume. `basemind cache stats` reports `budget_warning` when a set budget is larger than the cache plus that free space. |
| `BASEMIND_CACHE_GRACE_MINUTES` | `360` | CLI, daemon | A workspace built this recently is not evicted for the budget. |
| `BASEMIND_WORKSPACE_MAX_INDEX_MB` | unset | CLI, daemon | Cap in MiB on one workspace's index (its views and its repository group's code index). A full scan charges every file's staged index rows, then the code-map rewrite, then re-measures after the resolve pass; when the total passes the cap it stops adding rows and ends partial, naming the cap and exiting `5` (`capped`). `index_status` reports the partial scan and the files in the code map, reads carry the partial notice, and a later scan with the cap raised reuses the files already indexed. The repository group's index is charged once to the group, not once per worktree. The budget pass also evicts a workspace over it first, and `cache stats` reports `workspace_caps`. `0` or unset sets no cap. Unset: `[cache] workspace_max_index_mb` in the user settings file. Operator setting only, never read from a repository's `basemind.toml`. Blobs are shared and outside the cap (ADR-0061). |
| `BASEMIND_WORKSPACE_MAX_VECTOR_MB` | unset | CLI, daemon | The same cap for one workspace's vector stores. A scan that finds the store past it writes no owed vector rows and leaves them owed for a later pass; it does not cut the code map or skip the resolve pass. Unset: `[cache] workspace_max_vector_mb` in the user settings file (ADR-0061). |
| `BASEMIND_BLOB_GC_GRACE_SECS` | `21600` | CLI, daemon | Age under which `basemind cache gc` keeps an unreferenced blob. |
| `BASEMIND_INDEX_CACHE_BYTES` | sized from the index | CLI, daemon | Block cache of an opened index, in bytes. |
| `BASEMIND_GREP_BLOOM` | on | CLI, daemon | False makes `code_grep` read every file instead of skipping those its trigram filter rules out. |
| `BASEMIND_DOCUMENTS_ISOLATE` | `thread` | CLI, daemon | `process` runs document extraction in worker processes, so a parser crash costs one document; `thread` runs it in this process. Operator-only: a repository's `[documents] isolate` is ignored. Unset: `[documents] isolate` in the user settings file. Any other value is an error. See `basemind manual documents`. |
| `BASEMIND_DOCUMENT_WORKERS` | `4` | CLI, daemon | Most extraction worker processes alive at once when isolation is `process`. A positive integer; unset: `[documents] workers` in the user settings file. |
| `BASEMIND_DOCUMENT_WORKER_MEMORY_MB` | `4096` | CLI, daemon | Address-space ceiling of one extraction worker, in MiB (`0` disables it). Applied as `RLIMIT_AS` on Unix; macOS rejects a finite limit and runs the worker without one; Windows uses a job object's process-memory limit. Unset: `[documents] worker_memory_mb` in the user settings file. Operator-only: the value in a repository's `basemind.toml` is ignored. A worker ended by the ceiling fails one document (`worker_limit`) and the scan continues. |
| `BASEMIND_DOCUMENT_WORKER_CPU_SECS` | `600` | CLI, daemon | CPU seconds one extraction worker may consume (`0` disables it). Applied as `RLIMIT_CPU` on Unix; Windows uses a job object's per-process user-time limit. Unset: `[documents] worker_cpu_secs` in the user settings file. Operator-only, and a worker ended by the ceiling fails one document (`worker_limit`). |
| `BASEMIND_DOCUMENT_WORKER_SANDBOX` | `auto` | CLI, daemon | Whether an extraction worker sandboxes itself: `auto` applies every layer the platform offers and logs the ones it lacks, `require` makes a worker without every layer refuse its documents, `off` disables the sandbox. Landlock and seccomp on Linux, a Seatbelt profile on macOS, a low integrity level and a job object on Windows; see [Isolating document extraction](documents.md#the-worker-sandbox). Unset: `[documents] worker_sandbox` in the user settings file. Operator-only. |
| `BASEMIND_EMBED_BACKGROUND` | on | CLI | False stops `basemind scan` from starting the background worker: the vectors it leaves owed wait for the hidden `embed-worker` command, a later scan or the daemon, and the scan builds the git-history index itself before it returns. |
| `BASEMIND_GIT_DELTA_CACHE_BYTES` | `8388608` | CLI, daemon | Git's delta-base cache per repository; `0` disables it. |
| `BASEMIND_BLAME_MAX_BYTES` | `1048576` | CLI, daemon | A larger file is not blamed. |
| `BASEMIND_BLAME_MAX_LINES` | `5000` | CLI, daemon | A file with more lines is not blamed. |
| `BASEMIND_GIT_CACHE_LOG_MAX_BYTES` | `268435456` | CLI, daemon | Disk budget of each git-cache directory; `0` disables eviction. |
| `BASEMIND_TRACE` | unset | CLI | With a build that has the `profiling` feature, the file a Chrome trace of the engine's spans is written to; `basemind manual trace-file`. Ignored by any other build. |

## Document overrides

Each overrides one `[documents]` key of `basemind.toml` for `basemind scan` and `basemind serve`,
like the matching `--documents-…` flag. Unset, the file's value applies.

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_DOCUMENTS_ENABLED` | the file's | CLI | `enabled`. |
| `BASEMIND_DOCUMENTS_MAX_CHARACTERS` | the file's | CLI | `max_characters`. |
| `BASEMIND_DOCUMENTS_OVERLAP` | the file's | CLI | `overlap`. |
| `BASEMIND_DOCUMENTS_EMBEDDING_PRESET` | the file's | CLI | `embedding_preset`. |
| `BASEMIND_DOCUMENTS_EMBED` | the file's | CLI | `embed`. |
| `BASEMIND_DOCUMENTS_LANGUAGE_AUTO_DETECT` | the file's | CLI | `language.auto_detect`. |
| `BASEMIND_DOCUMENTS_LANGUAGE_MIN_CONFIDENCE` | the file's | CLI | `language.min_confidence`. |
| `BASEMIND_DOCUMENTS_LANGUAGE_DETECT_MULTIPLE` | the file's | CLI | `language.detect_multiple`. |
| `BASEMIND_DOCUMENTS_RERANKER_ENABLED` | the file's | CLI | `reranker.enabled`. |
| `BASEMIND_DOCUMENTS_RERANKER_PRESET` | the file's | CLI | `reranker.preset`. |
| `BASEMIND_DOCUMENTS_RERANKER_TOP_K` | the file's | CLI | `reranker.top_k`. |
| `BASEMIND_DOCUMENTS_KEYWORDS_ENABLED` | the file's | CLI | `keywords.enabled`. |
| `BASEMIND_DOCUMENTS_KEYWORDS_MAX_KEYWORDS` | the file's | CLI | `keywords.max_keywords`. |
| `BASEMIND_DOCUMENTS_KEYWORDS_MIN_SCORE` | the file's | CLI | `keywords.min_score`. |
| `BASEMIND_DOCUMENTS_NER_ENABLED` | the file's | CLI | `ner.enabled`. |
| `BASEMIND_DOCUMENTS_SUMMARIZATION_ENABLED` | the file's | CLI | `summarization.enabled`. |
| `BASEMIND_DOCUMENTS_SUMMARIZATION_STRATEGY` | the file's | CLI | `summarization.strategy`. |
| `BASEMIND_DOCUMENTS_SUMMARIZATION_MAX_TOKENS` | the file's | CLI | `summarization.max_tokens`. |

## Plugin and packages

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_BIN` | unset | launcher, wrapper | Run this `basemind` binary instead of the one the plugin or package installs, whatever its version. |
| `BASEMIND_BINARY` | unset | launcher, wrapper | Older name of `BASEMIND_BIN`, read when that is unset. |
| `BASEMIND_PRUNE_AFTER_DAYS` | `14` | launcher | Days the plugin launcher keeps an unused version, and the blob sweep an older version's blobs after their last write. |
| `BASEMIND_GUARD` | `nudge` | hook | What the pre-tool hook does with a search the indexed tools answer: `nudge` advises once, `redirect` refuses `Grep` and `Glob`, `off` does nothing. |
| `BASEMIND_HOOK_STATUS_TIMEOUT` | `20` | hook | Seconds the session-start hook waits for the index status before it gives up. |
| `BASEMIND_GUARD_READ_MIN_LINES` | `80` | hook | With the `redirect-read` guard mode, the line count from which a whole-file read of an indexed code file is denied. |
| `BASEMIND_STATUSLINE` | `auto` | hook | Status-line layout: `full`, `compact`, `minimal`, or `auto` to pick by terminal width. |
| `BASEMIND_STATUSLINE_CONTEXT` | on | hook | False hides the status line's top line. |
| `BASEMIND_STATUSLINE_VERSION` | on | hook | False hides the plugin version on the status line. |

## Internal

Set by basemind for the processes it starts; an operator does not set them.

| Variable | Default | Scope | Effect |
|---|---|---|---|
| `BASEMIND_FORCE_VERSION` | unset | launcher | The version a re-executed launcher installs when the pinned release is not published yet. |
| `BASEMIND_AGENT_DEPTH` | unset | CLI | How deep in a chain of launched agents this process is. |
| `BASEMIND_LAUNCH_TOKEN` | unset | CLI | The credential a launched agent presents to its supervisor. |
| `BASEMIND_PARENT_AGENT_ID` | unset | CLI | The launching agent's id; removed before a daemon is spawned. |
| `BASEMIND_THREAD_ID` | unset | CLI | The launching thread's id; removed before a daemon is spawned. |

## Removed

`BASEMIND_DOCUMENTS_OUTPUT_FORMAT` and the `BASEMIND_LLM_*` variables (`BASEMIND_LLM_MODEL`,
`BASEMIND_LLM_API_KEY`, `BASEMIND_LLM_BASE_URL`, `BASEMIND_LLM_TEMPERATURE`,
`BASEMIND_LLM_TIMEOUT_SECS`, `BASEMIND_LLM_MAX_RETRIES`, `BASEMIND_LLM_MAX_TOKENS`) configure
settings that were removed. They are ignored, with a warning to unset them.

Logging follows `RUST_LOG`; `-v` and `-q` adjust it per command. `NO_COLOR` disables colour.

## User settings file

`settings.toml` in basemind's user configuration directory (`~/.config/basemind/` on Linux,
`~/Library/Application Support/basemind/` on macOS, under the account's home directory as the user
database names it) holds machine-wide settings every basemind process reads at start, the daemon an
MCP host spawns included. A variable naming the same setting wins over the file. A file that does not
parse, or holds an unknown key, is ignored with a warning.

```toml
[cache]
budget_mb = 8192   # as BASEMIND_CACHE_BUDGET_MB; 0 disables enforcement
workspace_max_index_mb = 2048   # as BASEMIND_WORKSPACE_MAX_INDEX_MB; a scan stops at it
workspace_max_vector_mb = 4096  # as BASEMIND_WORKSPACE_MAX_VECTOR_MB

[documents]
isolate = "process"   # as BASEMIND_DOCUMENTS_ISOLATE; "thread" is the default
workers = 4           # as BASEMIND_DOCUMENT_WORKERS
worker_memory_mb = 4096   # as BASEMIND_DOCUMENT_WORKER_MEMORY_MB; 0 disables the ceiling
worker_cpu_secs = 600     # as BASEMIND_DOCUMENT_WORKER_CPU_SECS; 0 disables the ceiling
worker_sandbox = "auto"   # as BASEMIND_DOCUMENT_WORKER_SANDBOX; "auto", "off" or "require"

[ocr]
tessdata_dir = "/opt/tessdata"   # as BASEMIND_TESSDATA_DIR
```

A running daemon reads the file when it starts: restart it (`basemind comms stop`) after an edit.
