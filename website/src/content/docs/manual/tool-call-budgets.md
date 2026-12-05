---
title: Tool call budgets
description: "Latency, result-size, paging and cancellation budgets of every tool call."
---

This page is the same text as `basemind manual tool-call-budgets`, which a binary prints offline.

What every tool call is allowed to cost: how long it should take, how much it may return, how it
pages and what happens when the caller gives up. The same body answers the MCP tool and the matching
`basemind` command, so a budget holds for both.

The latency figures are budgets, the numbers a change must stay under on a repository of 100,000
indexed files and a warm in-RAM map (a laptop-class machine, local disk). They are checked by the
verb harness (`scripts/harden.sh`, `benchmarks/harden-baselines.json`), which records the measured
p50 and p95 of every verb on a real repository and flags a verb that moved past its baseline. A
first call after a restart, or while a scan runs, is outside them: it answers with a `notice` (see
`basemind manual paging`).

## Budgets per verb

| Tool | CLI | p50 | p95 | Default page | Hard cap |
|---|---|---|---|---|---|
| `code_outline` | `basemind code outline` | 5 ms | 25 ms | 500 symbols | 1000 symbols, 200 imports on the first page |
| `code_symbols` | `basemind code symbols` | 10 ms | 60 ms | 100 rows | 1000 rows |
| `code_symbols` with `fuzzy` | same, `--fuzzy` | 80 ms | 250 ms | 100 rows | 50,000 fuzzy candidates, then `scan_cap` |
| `code_read` | `basemind code read` | 3 ms | 15 ms | one body or span | 128 KiB, then `size_cap` |
| `code_grep` literal | `basemind code grep` | 150 ms | 800 ms | 100 rows | 1000 rows, 10 s sweep |
| `code_grep` regex | same, `--regex` | 600 ms | 3 s | 100 rows | 1000 rows, 10 s sweep |
| `code_refs` callers | `basemind code refs` | 20 ms | 120 ms | 100 rows | 1000 rows, 200,000 keys examined |
| `code_refs` importers, cycles | same, `--relation` | 50 ms | 250 ms | 100 rows | 1000 rows, depth 5, 5,000 nodes |
| `code_refs` definition | `basemind code definition` | 5 ms | 30 ms | one answer | none |
| `find_files` listing | `basemind code files` | 5 ms | 30 ms | 200 files | 5000 files |
| `find_files` with `query` | `basemind code find` | 25 ms | 90 ms | 200 files | 5000 files |
| `code_search` | `basemind code search` | 120 ms | 600 ms | 10 hits | 100 hits |
| `code context` | `basemind code context` (CLI only) | 250 ms | 1.2 s | one pack of 6000 tokens | 10 seeds, 3 expanded, 200 lines a body |
| `docs_search` | `basemind docs search` | 150 ms | 800 ms | 10 hits | 100 hits |
| `git_log` recent | `basemind git log` | 5 ms | 30 ms | 20 commits | 100 commits |
| `git_log` with `path` | same | 10 ms | 60 ms | 20 commits | 100 commits, 10,000 walked |
| `git_log` with `symbol` | same | 50 ms | 500 ms | 20 commits | 100 commits, resumable |
| `git_blame` span or symbol | `basemind git blame` | 30 ms | 250 ms | 100 hunks | 1000 hunks |
| `git_blame` whole file | same | 100 ms | 1 s | 100 hunks | 1000 hunks, then `too_large` |
| `git_diff` status | `basemind git diff` | 20 ms | 150 ms | 200 paths | 200 paths |
| `git_diff` of a file | same | 10 ms | 80 ms | 200 hunks | 128 KiB |
| `memory_save` | `memory_save` (MCP only) | 10 ms | 50 ms | one note | 4 MiB a note |
| `memory_search` by meaning | `basemind memory search` | 30 ms | 150 ms | 10 notes | 100 notes |
| `memory_search` read or list | same | 5 ms | 20 ms | one note, or a page | 1000 notes |
| `index_status` | `basemind status` | 1 ms | 5 ms | one answer | none |
| `index_rescan` of a few files | `basemind rescan` | 300 ms | 2 s | none | whole workspace without `paths` |
| `agent_post` | `basemind agent post` | 5 ms | 30 ms | one message | none |
| `agent_inbox` | `basemind agent inbox` | 3 ms | 15 ms | 20 messages | 100 messages, 16 KiB |
| `agent_threads` | `basemind agent threads` | 5 ms | 25 ms | 20 threads | 100 threads |

The agent verbs are served by the daemon; in a build without `comms` they answer that the daemon
hosts them.

## Result size

Every list is trimmed to `max_tokens` (default 6000) after it is ranked, so what a caller loses to the
budget is the tail. A list's first row is always returned, so a budget smaller than one row never
yields an empty page with a cursor pointing at the same row. A trimmed page sets `budgeted`; a page
that ended at `limit` returns only `next_cursor`. A `limit` over the cap is applied as the cap and the
answer says `limit_clamped`; `limit: 0` is refused. `basemind manual paging` lists the defaults and
the words a cut uses.

Bodies are bounded in bytes instead: `code_read` returns at most 128 KiB, cut after the last whole
line that fits, and `git_diff` at most 200 hunks or 128 KiB of text. A matched line in `code_grep` is
clipped to 400 bytes around the match.

## Paging

- A cursor continues only the call that returned it, with the same arguments; only `limit` and
  `max_tokens` may change. A cursor from before a rescan answers `cursor_invalidated` (or an error for
  `code_outline` and ranked searches): repeat without `cursor`.
- `code_search` and `docs_search` rank once per index generation and keep the ranking (16 entries,
  4 MiB, 120 s), so the pages after the first cost a slice, not a search. They stop at rank 100 and
  say `depth`.
- `code_symbols`, `code_grep` and `find_files` repeat their sweep on each page: a page costs the
  sweep up to its end, so walk a long list with a large `limit` and a narrow `path` rather than many
  small pages.
- `git_log` with `symbol`, or over a directory, reads commits in batches: an empty page with
  `next_cursor` is not the end.

## Admission and cancellation

Calls fall into three classes. Control calls (`code_outline`, `code_symbols`, `code_read`, `code_refs`
callers, definition and implementations, `find_files`, `git_*`, `memory_*`, `index_status`, `agent_*`)
take no slot and run on a blocking thread, so they stay responsive during a scan. Medium calls
(`code_grep`, `code_refs` importers and cycles) read the whole corpus and share a small lane. Heavy
calls (`index_rescan`, `code_search`, `docs_search`) allocate and embed and share a smaller one. The
lanes are sized from the core count (`BASEMIND_DAEMON_HEAVY_CONCURRENCY`,
`BASEMIND_DAEMON_MEDIUM_CONCURRENCY`). A call that waits more than `BASEMIND_DAEMON_QUEUE_WAIT_MS`
(2 s) for a slot is answered `server_busy` with a `retry_after_ms`: retry, do not narrow.

- `code_grep`, `code_search` and `docs_search` stop when the client cancels the request: their loops
  check the request's cancellation token between files, lanes and hits and return `cancelled`. They
  also give their lane slot up as soon as the caller stops waiting.
- `code_grep` has a wall-clock budget of 10 s. Past it the sweep stops after the step it is on and
  returns what it counted with `truncated_reason: time_budget` and a `next_cursor` that resumes at the
  first file not read, so a paging caller always advances.
- A heavy call that outlives 3 s is moved to a task the client can poll, and one that outlives 150 s
  is stopped with a deadline error (under the 180 s request deadline of the stdio relay).
- `index_rescan` is not cancelled: it finishes its write so the cache is never left half updated. It
  reports progress when the client sends a progress token.
- The short control calls run to completion; abandoning one costs a few milliseconds.

## What a slow call usually means

- `code_grep` over a budget: a regex with no literal part reads every file; add a literal, a `path` or
  a `language`. A literal pattern is checked against a per-file trigram filter first and opens only
  the files that can match.
- `code_refs` by name only: it scans call sites by name; pass `path` to pin one definition and answer
  from the resolution facts instead.
- `find_files` and `code_symbols` with `fuzzy`: the fuzzy sweep scores every candidate; add `path`
  or `language` first.
- `git_log` with `symbol`: it reads commits until the symbol's body changes; narrow with `path` or a
  `rev`.

## Measuring

`scripts/harden.sh` runs the verb pass of `tests/harden/verbs.rs` beside the scan pass. Per verb it
runs a table of golden queries against the repository's own index, asserts the exact paths, symbols
and lines, counts false positives and negatives, records the resolution classes `code_refs` answered
with, and records p50 and p95 over repeated calls. `scripts/harden_baseline.py` compares those with the
committed baselines for the machine class and prints a regression; see `docs/hardening.md`.

The same run holds a robustness pass: each tool is called against an empty, a stale and a populated
fixture, with bad arguments, binary, huge, non-UTF-8 and symlinked files, and during a rescan. Every call
must answer, with a `notice` where the answer is incomplete, or be refused with a typed error; a panic, an
untyped error or a timeout fails the run. The nightly job gates the timings: a percentile more than
`verbs.gate_pct` over the committed baseline fails it (`scripts/harden_baseline.py --gate-verbs`).
