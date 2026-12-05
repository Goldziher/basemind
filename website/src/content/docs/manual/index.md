---
title: Manual
description: The offline manual compiled into the basemind binary, one page per topic, with the same text as basemind manual.
---

basemind indexes a repository once (`basemind scan`) and answers questions about it from that index:
where a symbol is defined, who calls it, what changed, what the documents say. An agent asks through
the MCP tools; a script or a human asks through the CLI. Every MCP tool has a CLI command that runs
the same body and takes the same arguments, so this manual names both.

These pages are the same text as the manual compiled into the binary: `basemind manual <topic>` works
offline, with no index and no daemon.

## Topics

| Topic | Read it for |
|---|---|
| [Code navigation](/manual/code/) | Outlines, symbols, bodies, text and meaning search, references, files and the analysis commands. |
| [Reference resolution](/manual/resolution/) | What the `resolution` grade on a reference means, and when to trust `total`. |
| [Git history](/manual/git/) | History, blame and diffs from the git-history index. |
| [Document search](/manual/documents/) | Searching PDFs, Office, HTML, Markdown, config and data files. |
| [Shared memory](/concepts/memory/) | Durable notes shared across sessions and agents (`basemind manual memory`). |
| [Agent messaging](/manual/agents/) | Messaging other agents: threads, inboxes, identity, the daemon. |
| [Indexing and freshness](/manual/indexing/) | Scanning, freshness, notices, the daemon and the cache. |
| [Paging and budgets](/manual/paging/) | `limit`, `cursor`, token budgets and how a cut result says so. |
| [Tool call budgets](/manual/tool-call-budgets/) | Latency, result-size, paging and cancellation budgets of every tool call. |
| [Using the CLI from a script](/manual/cli/) | `--root`, JSON, exit status, partial and unresolved answers. |
| [Setup](/manual/setup/) | Onboarding, the MCP server, grammars, hooks, cache and admin commands. |
| [Data and uninstall](/start/uninstall/) | Where basemind keeps its data on each platform, and how to remove it (`basemind manual data`). |
| [Exit codes](/manual/exit-codes/) | What each CLI exit status means. |
| [Environment variables](/reference/environment/) | The `BASEMIND_*` variables an operator sets and the user settings file. |
| [Deployment](/reference/deployment/) | A CI job, a container image or a long-running server: data home, comms directory, caps, sizing. |
| [Tracing spans](/manual/tracing/) | The `tracing` spans of a scan and how a subscriber reads latency from them. |
| [Profiling a scan](/manual/profiling/) | Profiling a slow scan with the `profiling` build profile and `samply`. |
| [Chrome trace file](/manual/trace-file/) | Writing a Chrome trace with `BASEMIND_TRACE` and reading it in Perfetto. |
| [Worktree seeding](/manual/worktree-seed/) | Reusing an indexed worktree's file map for a new one. |
| [Observability](/reference/observability/) | Exporting spans and metrics as OpenTelemetry (the `otel` build feature). |
| [Troubleshooting](/manual/troubleshooting/) | What to check when a tool is missing, empty or failing. |

## Where to start

1. `basemind status` shows whether this workspace has an index; `basemind scan` builds one.
   `basemind overview` then gives the repository's shape in one call: languages, top-level layout,
   build manifests and their entry points, the largest and most-imported files, HTTP routes, naming
   conventions and recent commits (`--sections` picks some, `--limit` sizes each list).
2. `basemind code outline <path>` before opening a file, `basemind code symbols <name>` to find a
   definition, `basemind code refs <name>` for its call sites, `basemind git log` for history.
3. Add `--json` to any query command for the response the MCP tool returns, and to `scan` or
   `rescan` for the `index_rescan` response.
4. `basemind <command> --help` lists a command's flags, then when to use it, what it returns, an
   example and what to call next; this manual covers each area in depth.
   `basemind scan --help-json` (any command) prints the same definition as JSON: positional counts,
   each flag's names and aliases, and whether it takes a value. It runs nothing.
