---
status: proposed
date: 2026-12-06
---

# ADR-0061: A workspace byte cap bounds the scan, and the code map is what it cuts

- **Deciders:** the repository owner
- **Related:** ADR-0028 (one content-keyed index per repository group), ADR-0036 (the group
  index), ADR-0054; issue #562.

## Context

The per-workspace byte caps (`BASEMIND_WORKSPACE_MAX_INDEX_MB` /
`BASEMIND_WORKSPACE_MAX_VECTOR_MB`, `[cache] workspace_max_index_mb` /
`workspace_max_vector_mb` in `settings.toml`) only ordered the cache sweep's victims: a workspace
over its cap was evicted first, but nothing stopped a single large repository from growing past it
during a scan, before any sweep ran. A cap that only steers eviction cannot bound growth.

The scan already commits index rows per file and holds a staged-byte ledger for each worker. The
work that remains is to compare that ledger against a measured starting point and stop.

## Decision

1. **A full pass enforces the index cap at the drive.** It measures the workspace's index bytes once
   before the walk (`views/` plus the repository group's code index), then charges every file's
   staged index rows to a running total. When the total passes the cap, no further candidate is
   started; the files already committed stay committed, the stale purge and the resolve pass are
   skipped, and the pass returns with `ScanReport::cap_hit`.
2. **The code map may be cut, and the cut count is coverage.** A scan whose index cap is reached
   stops adding code-map rows and ends partial. That is the only useful meaning of an index cap: the
   alternative — cut only vector rows and the resolve pass, keep indexing symbols — does not bound
   the index. The partial record names the cap and the setting that raises it, `index_status` reports
   the measured bytes, the cap and the files left out, and every read over the cut index carries the
   existing `index_rebuilding` notice. Its `done` is the number of this pass's candidates the file
   map holds, not the number this pass touched: a pass that starts already over the cap indexes
   nothing, and recording `0/total` would hide the files an earlier cut did keep. A later pass with a
   higher cap reuses the files already indexed (they read `Unchanged`) and continues from there.
3. **The index cap outranks the rest of the pass; the vector cap declines only its own flush.** The
   drive charges each file's staged rows, then the code-map rewrite is charged as one growth step,
   then the resolve pass runs and the workspace is re-measured. Any of the three can take the pass
   over the cap; when it does, the pass records itself partial and writes no owed vector rows. A
   vector cap is narrower: it is an already-exceeded check at the final vector lane, so it leaves the
   owed rows owed but never cuts the code map or skips the resolve pass. The vector stores are
   written by the background embedding pass, so the scan can only decline to add rows, not bound a
   store it does not fill.
4. **The group index is charged once to the group.** The group index is shared by the group's
   worktrees, so a pass measures it once for the workspace it scans and charges this pass's growth
   to that one total, rather than adding the shared bytes again for every worktree.
5. **No cap, no cost.** With neither cap set (the default) no measurement runs, no ledger is
   allocated, and the per-file path pays nothing. `cache stats` and the scan report are unchanged.

## Consequences

A capped workspace ends its scan earlier and reads a knowingly incomplete index with a notice,
instead of growing without bound until the next sweep. The operator sees the cap and the omitted
count in `index_status`, and raising the cap resumes without re-extracting the files already kept.
Removing a cap does not force a rebuild; the next pass fills in what a previous cut left out.

The cap is a stop, not a prioritisation: within one pass the files are still processed in walk
order, so a cut may leave a differently-sized slice than a smarter order would. The overshoot is
the rows of the files already in flight when the cap trips — at most one per scan worker, because
the check runs before a worker claims its next file — plus whatever the code-map rewrite and the
resolve pass write before the re-measurement records the pass partial. It is not the whole corpus.
Incremental (watcher) passes are not capped; the next full pass enforces the cap, and a watcher
batch is small by construction.

A cap stop is its own exit status (`5`, `capped`), distinct from `1` (runtime error), `2` (usage) and
`130` (Ctrl-C): the files already indexed are committed and the remedy is to raise the cap, not to
retry a transient failure.

## Alternatives considered

- **Cap only vectors and the resolve pass.** Rejected: neither is the growth the index cap exists
  to bound, so a large repository would still fill the group index.
- **Refuse the scan outright when over the cap.** Rejected: it would leave the workspace with no
  index at all, where a partial one still answers the questions about the files it covers.
- **Enforce a hard stop before each file using the file's size.** Rejected as the primary
  mechanism: source size says little about index rows. The staged-byte ledger is the number the
  writer actually produced, and it is already maintained.
