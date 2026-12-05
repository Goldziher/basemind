---
status: accepted
date: 2026-12-05
amends: ["0047"]
---

# ADR-0060: Symbol-granularity hotspots — per-symbol churn, percentiles, no composite score

- **Deciders:** the repository owner
- **Related:** amends ADR-0047 (the analyses are daemon-answered CLI commands; `git hotspots` is
  CLI-only); ADR-0018, ADR-0031, ADR-0039. Issue #587.

## Context

`git hotspots` ranks whole files (ADR-0047 §1): commits and authors in a window, lines, symbol
count, the longest function and importers, with a file reported when two or more of those signals
are in that signal's top 10%. A long flat function and a short tangled one in files of the same size
rank alike, and a file's churn says nothing about which of its functions the commits changed.

`code outline` already carries `{lines, params, max_nesting, cyclomatic}` per function-like symbol
(`src/extract/mod.rs`, `SymbolMetrics`, `EXTRACT_EPOCH` 16), so the complexity side needs no scan or
blob change. Change per symbol does: the window walk knows a file's commits, not a symbol's.
`git log --symbol` already answers that walk with a normalized body fingerprint, seeded one commit
before the inspected span and bounded by `LOG_WALK_MAX`.

Issue #587 asks whether an opt-in composite sort should exist, or whether the file command's "no
composite score" rule stays absolute.

## Decision

1. **One more granularity, not a new command.** `git hotspots` takes `--granularity file|symbol`,
   default `file`. `file` keeps today's output and order byte for byte. The engine reads the string
   in `run_hotspots` and dispatches to `run_file_hotspots` (moved out unchanged) or
   `run_symbol_hotspots` (`src/engine/git/hotspots_symbol.rs`). It stays CLI-only; no MCP tool or
   argument is added.
2. **Population.** Every function-like symbol — one whose outline carries `SymbolMetrics` — of an
   indexed file in scope that a commit in the window touched. No scan-time change and no
   `EXTRACT_EPOCH` bump: the facts are already persisted.
3. **Six raw factors.** `commits` (commits in the window whose content changed the symbol's body,
   its introduction included; the normalized fingerprint `git log --symbol` uses), `authors` (the
   distinct authors among them), `lines`, `params`, `max_nesting` and `cyclomatic` (the outline).
4. **Churn is a bounded walk.** For each file the walk reads at most `SYMBOL_COMMITS_MAX` (50) of
   the newest commits of the window touching it, and compares every function-like symbol's
   fingerprint with that of the commit's own first parent, read even when the walk skipped it, so a
   commit outside the window does not hand its change to the next one kept. That bounds the outlines
   to at most 100 distinct revisions per file (50 commits plus their parents, memoized; normally
   the neighbouring commit is already read), and the outline cache deduplicates content. When a file's window history is longer, `truncated_reason` is `symbol_history_cap`, the
   answer is `truncated`, and a note names how many files were cut. Renames are not followed: a file
   moved inside the window counts its earlier commits under the path it had then.
5. **Selection and order.** A symbol is reported when at least two of its six factors are in that
   factor's top 10%, the rule files use, over the symbols considered. Rows sort by how many factors
   coincide, then churn, cyclomatic, lines, path and line. Symbols with no churn (their file's
   history did not change their body) are still ranked; percentiles are the share of the *other*
   symbols with a lower value over the other symbols, a whole percentage, so a tied maximum reads
   below 100 and a shared value does not read as extreme.
6. **No composite score.** The file command's rule stands, absolutely: every number is raw, and the
   coincidence count is not a score but the sort key files already use. An opt-in weighted sort
   would need a weight set no data in this repository justifies, would be machine-tuned, and would
   make two installs disagree.

## Consequences

- `basemind git hotspots --granularity symbol` answers on a warm index from the index and git
  blobs only: one blob read per commit and per parent the walk visits (at most 100 revisions per
  file, memoized) plus the tree-sitter parse of each distinct content, so the cost is bounded by
  the touched files' recent history, not by the size of the tree.
- The file answer is unchanged, and `code explain`'s `hotspot` call keeps it.
- No persisted format changes and no schema bump.
- A symbol whose name is reused (a method `new` in two containers) is told apart by occurrence
  order, as `git log --symbol` tells it apart; inserting one above another reassigns churn between
  them. A symbol moved to another file reads as new.
- Percentiles count the whole symbol population, including symbols no row reports; that is what
  makes them comparable across windows.

## Alternatives considered

- **A new `git symbol-hotspots` command** — rejected: it answers the question `git hotspots` asks
  at another granularity, and `--granularity` keeps one window parser, one scope filter and one
  limit.
- **Storing churn per symbol in the index** — rejected: it goes stale with every commit and every
  window, and the walk is bounded.
- **Line-range churn from the commit diff instead of the fingerprint** — rejected: line shifts
  across revisions need a mapping that the fingerprint walk already avoids, and it would not match
  `git log --symbol`.
- **An opt-in composite sort** — rejected as in decision 6.
- **Fingerprinting every symbol in every commit of the window across the whole repository** —
  rejected: unbounded work; the per-file cap plus the window's own commit cap is the bound.
