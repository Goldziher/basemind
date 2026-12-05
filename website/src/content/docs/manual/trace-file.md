---
title: Chrome trace file
description: "Writing a Chrome trace of a slow scan with BASEMIND_TRACE and reading it in Perfetto."
---

This page is the same text as `basemind manual trace-file`, which a binary prints offline.

A slow scan is easier to read as a timeline than as a log. A build with the `profiling` Cargo
feature writes the engine's spans (`basemind manual tracing`) to a file in the Chrome trace event
format, which Perfetto and `chrome://tracing` load.

## Writing one

Build with the feature (it is not part of `full`) and name the file in `BASEMIND_TRACE`:

```bash
cargo install basemind --features profiling --locked
BASEMIND_TRACE=/tmp/scan-trace.json basemind scan
```

The variable is read when the command starts. Unset or empty, nothing is written; a build without
the feature ignores it. A file that cannot be created is reported as a warning and the command runs
unprofiled.

The file is finished when the command returns, whether the scan completed, was cancelled or failed.
A second Ctrl-C aborts the process at once and leaves the file unfinished, as does `kill -9`. A
long-lived process such as the comms daemon finishes it only when it exits.

## Reading it

Open `https://ui.perfetto.dev` and load the file, or open `chrome://tracing` in a Chromium
browser. Each thread is a track named after the thread. The `scan` span covers the pass, the
`scan_phase` spans under it are the phases in order, and the `scan_lane` spans are the optional
lanes. Work handed to the worker pool appears on the worker threads' tracks. The widest phase is
where the time went; `basemind scan` prints the same split per phase.

## What it records

The file is independent of `RUST_LOG` and `-v`: it holds the spans of `basemind` and
`basemind_engine` at `debug`, whatever the stderr verbosity, and stderr is unchanged by it. It holds
span names, start times, durations and thread names. It holds no span field, no source location
and no event, so it carries no path, symbol name or query text.
