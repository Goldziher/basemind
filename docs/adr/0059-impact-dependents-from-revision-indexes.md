---
status: proposed
date: 2026-12-05
---

# ADR-0059: `code impact` reads each changed symbol's dependents from the index of its revision

- **Deciders:** the repository owner
- **Related:** ADR-0047 (the analysis commands; the file-level import graph), ADR-0057 (`code impact`
  callers graded by resolution), ADR-0058 (`code impact` buckets and order)

## Context

`basemind code impact --diff A..B --symbols` lists the symbols two revisions differ in, read from the
revisions' git objects. It does not say who depends on each symbol. A caller or importer is an
indexed fact — the call-site rows and the file-level import graph — not something a blob outline can
answer.

One index holds one revision. A symbol present at the head revision exists only in that revision's
index; a removed symbol exists only in the base revision's. The working view is also not stable: its
index may hold an earlier commit, and a scan made while the work tree was dirty holds uncommitted
content, so reading it would make the same two commits answer differently on a dirty checkout.

## Decision

1. Every `ChangedSymbol` carries `dependents`: the `side` (`head` for a symbol present at the head
   revision, `base` for a removed one), the `revision` commit of the index the answer came from, the
   direct `callers` (file and line), the one-hop `importers` of the file defining the symbol, the
   `tests` among them (the `test` path role), and `truncated`.
2. The index source is the workspace's own index when its provenance holds the symbol's commit and
   the work tree was clean at scan time, else the `rev-<sha7>` view when it exists. When neither
   holds the commit, the symbol gets no dependents and `notes` names the revision and the
   `basemind scan --rev <sha>` call that provides it.
3. File content behind the index is read from the revision's git objects through `RevSource`, never
   from the working tree, so a dirty work tree cannot move a caller's line or fail a stale check. A
   dirty work tree adds one note saying dependents come from the index.
4. Callers come from the existing `code_refs` callers query restricted to the resolutions that make
   a site a caller, importers from the existing file-level import graph, and tests are those paths
   carrying the `test` role. Nothing re-walks call sites or imports. The query is read page by page
   (a page holds name-scan hits, some of which resolve elsewhere) until the caller list reaches its
   cap or the scan runs out, so a caller is never dropped because a page of non-caller hits filled
   the limit; a fixed page bound keeps a name with far more non-caller than caller sites finite.
   One answer lists dependents for at most 500 changed symbols, 200 callers and 200 importers each,
   and `truncated` says a caller or importer list stopped at its cap or page bound.
5. `code impact` stays CLI-only: `dependents` are fields of the engine's `ChangeImpact` answer, and
   no MCP tool argument or `tools/list` entry changes.

## Consequences

- A revision view is scanned for content, not resolved: `scan --rev` writes call rows and outlines but
  no file-edge rows. Callers and tests still list for a removed symbol; importers are listed when the
  answering index has resolved edges (a working-view index), and a note says when it holds none.
- A head or base revision that no index holds answers without dependents rather than with a stale or
  mixed answer.
- The work-tree status cache is invalidated once per `--symbols` answer, so the dirty note reflects
  the checkout rather than the watcher's last batch.
- Reading another view of the group is allowed while this process holds the workspace write lock:
  the group handle is already open, so the read takes no lock and writes nothing.

## Alternatives considered

- **Read the working index for both sides.** Rejected: it holds one revision, and a dirty scan would
  change the callers a fixed pair of commits reports.
- **Reconstruct base call sites from the head index plus the base blobs of changed files.** Rejected:
  it duplicates the refs walk, and a caller file changed between the revisions could carry call sites
  the head rows do not.
- **Scan a missing revision view on demand in the query.** Rejected: the query holds the workspace
  store, and a full scan inside it blocks every reader for its duration.
