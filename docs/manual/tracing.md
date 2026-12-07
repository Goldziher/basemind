# Tracing spans

The engine marks the phases and lanes of a scan, and every operation outside a scan, with `tracing`
spans, so a subscriber can compute per-phase, per-lane and per-operation latency from the span tree. Spans are built at `debug` level: the default
output (`info`) is unchanged, and `-v` or `RUST_LOG=basemind_engine=debug` turns them on (the
stderr format then prints the open spans before each event). Per-file work stays event-only; no
span is opened per file, and a wait for an admission slot is a field of the operation's span, not
a span of its own.

## What a span may carry

A field is a workspace key, a view name, an operation, phase or lane name, or a count. No span
carries a file path, a symbol name, query text or source text.

## The tree of one scan

```text
scan{workspace, view}
  scan_phase{phase}           one per phase the pass enters, in order, as siblings
    scan_lane{lane}           each optional lane, under the phase that runs it
```

## The tree of one operation

```text
op{op, workspace, view, waited_ms}
  scan{workspace, view}       when the operation scans (`index_rescan`, a watcher rescan)
  git_history_build           when it builds the git-history index
  embed_pass                  when it embeds
  gc                          when it sweeps the blob store
```

Every call of a tool or command (`code_grep`, `git_log`, `index_status`, `git churn`, ...) opens an
`op` span named after it, on the CLI and on the MCP server alike. The span follows the work across
every hop to a blocking thread, a spawned task or a background thread, so the spans the work opens
(including the scan's) are its children.

Work the scan hands to its worker pool (extraction, the resolve pass) runs under the span of the
scan that handed it over, so a worker's events and child spans are attributed to that scan. Two
scans of different roots running at once yield two separate trees.

## Spans

| Span | Level | Fields | Opened by |
|---|---|---|---|
| `scan` | debug | `workspace`, `view` | One scan pass (`scan`, `scan_with_cancel`, `scan_with_observer`). `workspace` is the workspace key of the root; `view` is `working`, `staged` or `rev-<sha>`. |
| `scan_phase` | debug | `phase` | Each phase the pass enters: `candidates`, `extract`, `purge`, `flush`, `resolve`, `lanes`. A cancelled or failed pass opens only the phases it reached. |
| `scan_lane` | debug | `lane` | Each optional lane: `resolve` (the resolve pass, under the `resolve` phase) with three children, `resolve_chunk` (one bounded compute chunk: cache lookups and resolution), `resolve_write` (staging that chunk's facts) and `resolve_warm` (one file resolved while extraction is still running, which only fills the per-file cache the pass then reads; it runs on its own threads, beside the `extract` phase and until the `resolve` phase begins), `resolve_catalogue` (the cross-file join, which loads re-export hops' facts from the catalogue; its two stitches are the children `resolve_xfile_stitch`, the binding join of JS/TS, Python and Java imports, and `resolve_module_stitch`, the file-level module edges of Rust, Go, proto, Starlark, Terraform, shell, Java and C#), `doc_batches` and `code_batches` (the vector lanes), `code_removals`, `doc_removals`, `embed_policy`, `bm25_stats`, `group_sweep`, `lance_maintenance`. An incremental scan (a watcher batch) opens its lanes without a `scan` root. |
| `git_history_build` | debug | none | One build or sync of the git-history index, including one the daemon runs for a client. |
| `embed_pass` | debug | none | One embedding pass: the guard `begin_embed_pass` returns, `resume_embedding`, and the background embedding worker. |
| `gc` | debug | none | One garbage-collection run: the daemon's maintenance sweep, `basemind cache gc` and an in-process blob sweep (`gc_blobs`). |
| `op` | debug | `op`, `workspace`, `view`, `waited_ms` | One named operation outside a scan. `op` is the tool or command name or one of the operations below; `workspace` is the workspace key of the root; `view` is set for an operation that reads or writes one named view; `waited_ms` is the whole milliseconds the call waited for an admission slot, and is absent when it did not wait. |

### Operations

| `op` | Opened by |
|---|---|
| a tool or command name | Every `code_*`, `git_*`, `memory_*`, `find_files`, `docs_search`, `index_status`, `index_rescan` call and every CLI-only command (`git_churn`, `code_explain`, `overview`, ...), on the CLI and the MCP server. |
| `rescan` | `Workspace::rescan`, and a daemon-hosted workspace's rescan. View `working`. |
| `resume_embedding` | `Workspace::resume_embedding`. View `working`. |
| `publish_store`, `publish_store_if_changed` | A daemon-hosted workspace publishing a store another process wrote. |
| `warm` | The in-RAM map preload. |
| `gc_blobs` | `Workspace::gc_blobs`; its sweep is a `gc` span below it. |
| `watch_rescan` | One filesystem-watcher batch, in `serve`, in the daemon and in `basemind watch`. View `working`. |
| `rebuild` | The full scan a freshly opened daemon-hosted workspace owes. View `working`. |
| `scan_forward` | `basemind scan` handing its scan to the running daemon. View `working`. |
| `git_history_sync`, `git_history_read` | A git-history request a client sends the daemon. |
| `embed_worker` | The background embedding worker; its `embed_pass` is a child. |

### Admission waits

A call that has to wait for a slot records the wait on its `op` span as `waited_ms`, and as a
`debug` event with the same field: waiting for one of the daemon's rescan slots, for a heavy or
medium lane of the MCP server, for the blob-GC gate a sweep holds, and the parking of a scan
worker in the memory footprint gate. A call that was admitted at once records nothing.

### Stack-graph resolve counters

After the resolve pass the engine can report how the stack-graph engine handled its Python and Java
files, as one `debug` event with the fields `stackgraph` (files it resolved), `fallback_large` (files
over 512 KiB or minified, sent to the tree-sitter locals engine), `fallback_budget` (files whose build
was abandoned for the time, step, path or phase budget and fell back) and `slot_wait_ms` (milliseconds
workers queued for the memory-weighted admission). The event carries no paths. The counters come from
`intel::stackgraph::take_stats`, which resets them.

The resolve pass also writes one `info` event, `resolve stage memory`, at each stage boundary
(`chunks_driven`, `chunks_done`, `chunks_released`, `xfile_stitch_done`, `xfile_released`,
`module_stitch_done`, `pass_done`). Its fields are `stage`, `rss_mb` (the memory footprint the OS
charges the process), `peak_rss_mb`, `resident_mb` (estimated heap of the cross-file facts the stage
holds, when it holds any), `admission_mb` (admission weight of the stack-graph builds in flight) and
`allocator_committed_mb` (bytes the allocator holds from the OS, live or freed).

The names and fields are constants of the engine's `spans` module; its tests pin them.

A build with the `profiling` feature can write these spans to a trace file: `basemind manual trace-file`.

## Propagation

A trace context is a W3C `traceparent` string; this build carries it opaquely and a build with the
`otel` feature turns it into the parent of a span. It crosses these boundaries:

- **Environment.** A command started with `TRACEPARENT` set parents its root span on it. The embedding
  worker a scan starts inherits the variable, so its spans join the scan's trace. The comms daemon is
  long-lived and serves every session, so it is started without `TRACEPARENT` and `TRACESTATE`.
- **MCP.** A `tools/call` request whose `_meta` holds a `traceparent` has its `op` span parented on it;
  a request without one opens a root span. The request's `tracestate` is not read.
- **Comms protocol.** A request forwarded to the daemon carries the `traceparent` of the span current in
  the client as an optional field of the `call` envelope. The daemon parents the `op` span that serves
  it on that value, so a tool call and the daemon's work share one trace. The field is omitted when
  there is none, and the protocol version is unchanged.

The resolve pass also logs one `debug` event, `resolve pass: per-file cache`, with `files`, `hits` and
`misses`: the files it covered, those served from the persisted per-file resolution cache and those
the engines recomputed. Files with identical content, language and JS/TS dialect inside one chunk resolve once and the twins count as hits. It carries no path. Per-file resolution stays event-only.

A working-tree scan logs one more `debug` event before the pass, `resolve pass: mode`, naming how the
phase runs. `mode = skipped` means nothing indexed changed under the state the last completed pass
recorded, so no pass ran; `mode = incremental` re-resolves only the changed and removed files and
their importers (with `changed` and `removed` counts); `mode = wholesale` re-resolves every file and
carries a `reason`: `first_scan`, `probes_incomplete` (the import-probe rows do not cover every
importer), `interrupted` (a change to the indexed set was never followed by a completed pass),
`no_state` (no pass recorded what it ran under, or its record is for another view or root),
`precise_changed` (`precise_resolution` differs from the last pass's), `config_changed` (a file
named like a manifest or compiler config, such as `package.json`, `tsconfig*.json`, `pyproject.toml`,
`Cargo.toml` or `go.mod`, was added, removed or its content changed), `inputs_changed` (a path a
resolver read last time differs now: a config under any name or location, a file it probed for, a
directory listing, an ignore file), `inputs_unbounded` (the last pass read more paths than the record
can hold, so the inputs cannot be checked and every scan runs wholesale until a pass fits),
`resolver_changed` (another resolver version or build) or `too_many_changes` (more than a quarter of
the indexed files changed). The same value is `ScanReport.resolve_mode`. The event carries no path.

The `op` span's `op` field is the tool name or the request method; like every span it carries no path,
symbol or query text.

## Export

A build with the `otel` feature can export these spans as OpenTelemetry data; the observability page
of this manual covers the variables, the metrics and the file exporter. The export sees the spans at
`debug` whatever `RUST_LOG` says, and carries no field beyond the ones in the table above.

## Engine events

A library host that wants state changes as values rather than spans implements
`events::EngineEvents` (`fn on_event(&self, event: &EngineEvent)`) and gives an engine its own sink
with `EngineBuilder::events`; every workspace, scan and admission gate opened under that engine
reports to it. A host that installs one process-wide with `events::set_events` reaches every path
outside an engine and every engine built without a builder sink; `events::clear_events` removes it.
The builder's sink wins over the process default: `set_events` after an engine is built does not
change that engine's sink, while an engine that set none follows the process default as it changes.
With no sink installed the engine builds no event and pays one atomic load. The sink is called on
the thread that produced the event, and must be quick and must not block or panic. Nothing is
exported: the events are handed to the host's own code, and no event carries a path, a symbol or
query text. Every event that belongs to a workspace names it with its `WorkspaceId`: by default the
key of the `workspace` span field. The two process-scoped events, MCP call admission and a cache
sweep, go to the process default.

`EngineEvent` is `#[non_exhaustive]`, so a `match` needs a wildcard arm.

| Event | Fields | When |
|---|---|---|
| `ScanPhase` | `workspace`, `phase`, `state` (`Started`, `Finished`) | a scan pass enters a phase, and leaves it (the next phase starts, or the pass ends, including by error or cancel); `phase` is a `scan_phase` span's `phase` |
| `ScanProgress` | `workspace`, `scanned`, `total` | after each chunk of a scan's extract phase: `scanned` of the pass's `total` candidate files are done |
| `DegradedFile` | `workspace`, `reason` (`ParseErrors`, `ParseTimedOut`, `ExtractFailed`, `DocumentFallback`) | a file was indexed in a lesser form than it should have been; the event names no file |
| `Evicted` | `workspace` | the daemon released an idle workspace's in-RAM index; the index on disk is untouched |
| `CallQueued` | `heavy`, `waited`, `admitted` | work waited for an admission slot: a memory-footprint slot (`heavy` is true; `admitted` is false when the wait ran out and it was let through anyway), or a lane slot of the MCP call admission (`admitted` is true; `heavy` tells the heavy lane from the medium one). A call admitted at once emits nothing |
| `Gc` | `reclaimed_bytes`, `removed` | a cache sweep finished; `removed` counts orphaned blob files |
