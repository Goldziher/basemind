# Tracing spans

The engine marks the phases and lanes of a scan with `tracing` spans, so a subscriber can compute
per-phase and per-lane latency from the span tree. Spans are built at `debug` level: the default
output (`info`) is unchanged, and `-v` or `RUST_LOG=basemind_engine=debug` turns them on (the
stderr format then prints the open spans before each event). Per-file work stays event-only; no
span is opened per file.

## What a span may carry

A field is a workspace key, a view name, a phase or lane name, or a count. No span carries a file
path, a symbol name, query text or source text.

## The tree of one scan

```text
scan{workspace, view}
  scan_phase{phase}           one per phase the pass enters, in order, as siblings
    scan_lane{lane}           each optional lane, under the phase that runs it
```

Work the scan hands to its worker pool (extraction, the resolve pass) runs under the span of the
scan that handed it over, so a worker's events and child spans are attributed to that scan. Two
scans of different roots running at once yield two separate trees.

## Spans

| Span | Level | Fields | Opened by |
|---|---|---|---|
| `scan` | debug | `workspace`, `view` | One scan pass (`scan`, `scan_with_cancel`, `scan_with_observer`). `workspace` is the workspace key of the root; `view` is `working`, `staged` or `rev-<sha>`. |
| `scan_phase` | debug | `phase` | Each phase the pass enters: `candidates`, `extract`, `purge`, `flush`, `resolve`, `lanes`. A cancelled or failed pass opens only the phases it reached. |
| `scan_lane` | debug | `lane` | Each optional lane: `resolve` (the resolve pass, under the `resolve` phase), `doc_batches` and `code_batches` (the vector lanes), `code_removals`, `doc_removals`, `embed_policy`, `bm25_stats`, `group_sweep`, `lance_maintenance`. An incremental scan (a watcher batch) opens its lanes without a `scan` root. |
| `git_history_build` | debug | none | One build or sync of the git-history index. |
| `embed_pass` | debug | none | One embedding pass: the guard `begin_embed_pass` returns, and `resume_embedding`. |
| `gc` | debug | none | Reserved for the cache garbage collector. |
| `op` | debug | `name` | Reserved for a named operation outside a scan. |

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

The `op` span's `name` is the tool name or the request method; like every span it carries no path,
symbol or query text.
## Export

A build with the `otel` feature can export these spans as OpenTelemetry data; the observability page
of this manual covers the variables, the metrics and the file exporter. The export sees the spans at
`debug` whatever `RUST_LOG` says, and carries no field beyond the ones in the table above.
