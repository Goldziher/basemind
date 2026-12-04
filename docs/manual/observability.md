# Observability

basemind can export the `tracing` spans of a scan, and a small set of metrics, as OpenTelemetry
data. The export is a compile-time feature of the binary, `otel`, off by default and not part of
`full`: a build without it contains no OpenTelemetry code, reads none of the variables below and
cannot be turned on by the environment. Build one with `cargo install basemind --features otel`
(add `full` for the whole tool).

With the feature, the export is active only when the environment configures it: an OTLP endpoint,
or the file exporter. With neither, nothing is read, queued or sent.

## Transports

- OTLP over HTTP with a protobuf body (`http/protobuf`), to a plain `http://` endpoint. There is no
  gRPC and no TLS in the binary; reach an `https` collector through a local collector or proxy. An
  `https://` endpoint or another `OTEL_EXPORTER_OTLP_PROTOCOL` is refused with a warning at start.
- A file of OTLP JSON Lines, for a run no collector can reach, or one the host collects after the
  fact.

## Variables

The standard OpenTelemetry variables are read, and no tool-specific ones except those of the file
exporter.

| Variable | Default | Effect |
|---|---|---|
| `OTEL_SDK_DISABLED` | false | `true` turns the export off. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | Base URL of the collector; spans go to `<url>/v1/traces`, metrics to `<url>/v1/metrics`. Setting it turns the export on. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | unset | The full URL of one signal, used as given. |
| `OTEL_EXPORTER_OTLP_PROTOCOL`, `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL`, `OTEL_EXPORTER_OTLP_METRICS_PROTOCOL` | `http/protobuf` | The only protocol supported. |
| `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `OTEL_EXPORTER_OTLP_METRICS_HEADERS` | unset | Request headers, `name=value` pairs separated by commas, values percent-decoded. |
| `OTEL_EXPORTER_OTLP_TIMEOUT`, `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT`, `OTEL_EXPORTER_OTLP_METRICS_TIMEOUT` | `3000` | Milliseconds one export may take. Shorter than the SDK default so a command never waits long on a collector. |
| `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER` | `otlp`, plus `file` when `BASEMIND_OTEL_FILE` is set | A comma list of `otlp`, `file` and `none`. `none` turns the signal off; `file` writes the file exporter's file; `otlp` needs an endpoint. A list that omits `file` while `BASEMIND_OTEL_FILE` is set warns at start. |
| `OTEL_SERVICE_NAME` | `basemind` | The `service.name` resource attribute. |
| `OTEL_RESOURCE_ATTRIBUTES` | unset | More resource attributes, `key=value` pairs separated by commas. `OTEL_SERVICE_NAME` wins over a `service.name` in it. |
| `OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG` | `parentbased_always_on` | `always_on`, `always_off`, `traceidratio`, `parentbased_always_on`, `parentbased_always_off` or `parentbased_traceidratio`; the argument is the ratio, 0 to 1. A `parentbased` sampler follows the sampled flag of `TRACEPARENT`. |
| `OTEL_BSP_MAX_QUEUE_SIZE` | `2048` | Spans queued for export; a span that finds the queue full is dropped and counted. |
| `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` | `512` | Spans in one export. |
| `OTEL_BSP_SCHEDULE_DELAY` | `5000` | Milliseconds between exports of a partly filled batch. |
| `OTEL_METRIC_EXPORT_INTERVAL` | `60000` | Milliseconds between metric exports. |
| `TRACEPARENT` | unset | A W3C trace context. The command's root span becomes its child, so a host that started `basemind` sees the run inside its own trace. A malformed value is ignored. |
| `BASEMIND_OTEL_FILE` | unset | Where the file exporter writes spans. The OpenTelemetry specification defines the file format but no variable for its path. |
| `BASEMIND_OTEL_METRICS_FILE` | `BASEMIND_OTEL_FILE` plus `.metrics` | Where the file exporter writes metrics. |
| `BASEMIND_OTEL_FILE_MAX_BYTES` | `67108864` | The size past which the file exporter drops what it would write. |

## Spans

The tree of one command is

```text
basemind <command>            parented from TRACEPARENT
  scan{workspace, view}
    scan_phase{phase}
      scan_lane{lane}
```

The root span is named after the command (`basemind scan`). Below it are the spans that the
tracing page of this manual lists, at `debug` level; the export sees them whatever `RUST_LOG` says,
and `RUST_LOG` still governs the stderr output alone.

Only those spans and only the fields of that page leave the process: `workspace` (a hash of the
repository path, never the path), `view`, `phase`, `lane`, `op` and `waited_ms`. Any other span, and any other
field of those spans, is dropped before export. The resource carries `service.name`,
`service.version` and what `OTEL_RESOURCE_ATTRIBUTES` adds.

## Metrics

Cumulative since the process started, exported on an interval and once at exit. Every attribute
takes one of a fixed set of values; none carries a path, a symbol, a query or a repository path.

| Metric | Type | Unit | Attributes | Recorded |
|---|---|---|---|---|
| `basemind.scan.phase.duration` | histogram | `s` | `phase` | Wall time of each phase a scan entered. |
| `basemind.scan.files` | counter | `{file}` | `state`: `scanned`, `unchanged`, `read`, `failed` | Files a scan visited; `read` is the files it read and extracted again. |
| `basemind.tool.call.duration` | histogram | `s` | `tool`, `outcome`: `ok`, `error` | Latency of each tool call. |
| `basemind.admission.wait.duration` | histogram | `s` | none | Time a tool call waited for admission. |
| `basemind.embed.batches` | counter | `{batch}` | none | Embedding batches run, one per model call. |
| `basemind.embed.batch.duration` | histogram | `s` | none | Wall time of each embedding batch. |
| `basemind.index.size` | gauge | `By` | none | The workspace cache directory after a scan. |
| `basemind.vector.size` | gauge | `By` | none | The repository group's vector stores after a scan. |

`telemetry.jsonl`, the local savings log, is unchanged and is not exported.

## The file exporter

Setting `BASEMIND_OTEL_FILE` alone, in a build with the `otel` feature, turns the file export on for
spans and metrics; no `OTEL_*` variable is needed. If `OTEL_TRACES_EXPORTER` or
`OTEL_METRICS_EXPORTER` is set it decides instead: it must list `file`, and a list without it warns
that the path is unused. The file holds OTLP JSON Lines: one `ExportTraceServiceRequest` (or `ExportMetricsServiceRequest`) per line, in
the encoding of the OTLP file exporter specification, so a collector's `otlpjsonfile` receiver
reads it. The file is appended to, so successive runs add lines.

- A batch is written in one call and flushed, so a reader never sees a partial line from a batch
  that completed. The exporter flushes on exit, after a failed or a cancelled command too.
- The size counts the bytes the file already holds. A batch that would pass `BASEMIND_OTEL_FILE_MAX_BYTES`
  (less 4096 bytes kept for the last record) is dropped whole and its spans are counted.
- When any span was dropped, by the cap or because the queue was full, the last line is an export
  request with no spans whose resource carries `basemind.otel.dropped_spans`, the count.
- `TRACEPARENT` parents the root span as it does for the network export.

## Failure

An unreachable or failing collector costs one warning on stderr per exporter, then nothing: the
command's exit status and output are the same as without the export. Spans wait in a bounded queue
and are dropped when it is full; each export gives up after the timeout; at exit the process waits
for at most twice the longest timeout, plus a second, for the last batch.
