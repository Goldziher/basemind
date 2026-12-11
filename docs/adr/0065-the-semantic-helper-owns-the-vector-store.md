---
status: proposed
date: 2026-12-11
---

# ADR-0065: The semantic helper owns the vector store

- **Deciders:** Na'aman Hirschfeld
- **Related:** ADR-0064 (the stacks move in slices), ADR-0063 (components are alef helpers), ADR-0025 (schema and store compatibility), #854

## Context

ADR-0064 fixed the order for moving the retrieval stacks out of the core: the seam first, then
the store, then the feature gate off. The seam is merged — `semantic` computes embeddings out of
process and a failure degrades one batch (`crates/basemind-engine/src/embed_seam.rs`) — but the
datasets still live in the core. `slim` therefore links LanceDB, DataFusion and Arrow, which the
size baseline prices at +173.6 MiB (`docs/size-baseline.md`), and the `intelligence` gate cannot
come off while `code-search`, `memory` and `docs_search` read the store in process.

The dataset is not a cache. ADR-0025's rules — the Lance version, the dataset layout, the
store-version handover and the no-re-embed guarantee — are what a release promises a user who
upgrades; a helper that opens a dataset must obey exactly those rules, and a core that no longer
links LanceDB cannot check them itself.

The constraint that shapes the decision is residency. A helper is an executable sidecar alef
spawns, keeps alive, reaps on idle and kills at its deadline and memory ceiling (ADR-0063). One
dataset per workspace can be open by one writer at a time; the daemon already owns that lock for
the workspace's Fjall index, and the vector store would add a second long-lived child holding
file handles on the same repository.

## Decision

The `semantic` helper owns the Lance datasets of the workspaces it serves:

1. **One helper per daemon, one dataset handle per workspace.** The helper opens a workspace's
   dataset on the first vector operation for that workspace and keeps it until the helper exits;
   the daemon spawns one `semantic` child (the host already keys a session by component) and never
   a second writer for the same dataset.
2. **The dataset opens in place.** The helper uses the same Lance version the core links today, so
   an index written by 0.36.0 opens unchanged and nothing re-embeds. The helper checks the
   dataset's recorded format before it serves a row and refuses, naming the version, when the
   dataset is newer than it reads.
3. **The protocol carries the operations, not the rows.** `VectorUpsert`, `VectorSearch`,
   `VectorDelete` and `VectorStats` travel over the component protocol, vectors in the frame body
   under the same 16 MiB cap as the other batches, and the core never holds a Lance type.
4. **The core keeps the keyword lanes as the fallback.** Without the helper, `code-search`,
   `memory` and `docs_search` answer from the lexical index with their existing notices; the
   `intelligence` gate's in-process store stays until the helper's parity is proven, then leaves.
5. **Residency is the host's, not the store's.** The helper's `memory_mb` and `idle_exit_secs`
   come from `[components.limits]`; the daemon reaps the child like any other, and a reaped child
   reopens the dataset on the next operation rather than losing it.

## Consequences

Easier: `slim` stops linking LanceDB, DataFusion and Arrow — the 173.6 MiB tier becomes a
download — and the dataset's version rules live with the only code that reads the format, so a
Lance bump no longer touches the core's build.

Harder: a dataset write now depends on a child process being alive, so the daemon's restart budget
and the helper's crash recovery become part of the write path; two processes can no longer share a
dataset handle, so a second daemon for the same repository is refused by the same lock the index
already uses. A release that changes the dataset format must ship the helper and the core together
or the helper refuses an index it cannot read.

Implications: `intelligence`'s gate comes off in the slice that proves identical rankings and a
p50 within 2 ms of the in-process path (#854); `docs_search`'s keyword lane (the ungated path)
becomes the fallback, not a temporary; `docs/components-release.md` gains the dataset version's
place in the release order.

## Alternatives considered

- **Keep the store in the core and ship `full` only** — rejected: it is the 173.6 MiB tier the
  split exists to remove, and `slim` would still link Arrow for a feature a component can carry.
- **Move only the embedding computation** — rejected as sufficient: it is done, and the store
  still drags LanceDB in; the size does not move.
- **An external vector database** — rejected: basemind is offline-first, and a network service is
  neither a component nor a dependency a single-machine tool may require.
- **A helper per workspace** — rejected for now: alef keys a session by component, and one child
  per workspace would multiply the memory ceiling for a machine that scans many repositories.
