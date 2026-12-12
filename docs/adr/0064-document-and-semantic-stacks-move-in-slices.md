---
status: proposed
date: 2026-12-11
---

# ADR-0064: The document and semantic stacks move out of the core in slices

- **Deciders:** Na'aman Hirschfeld
- **Related:** ADR-0063 (components are alef helpers), ADR-0025 (schema and store compatibility), #854, #855

## Context

ADR-0063 made a component an alef helper: an out-of-process sidecar the core verifies once and calls
over the framed stdio protocol. Two of the three stacks that dominate the binary are not components
yet, and the size baseline says exactly what they cost: `documents` adds 213.5 MiB and `code-search`
173.6 MiB to the `slim` core on `aarch64-apple-darwin` (`docs/size-baseline.md`), against 3.1 MiB
for the Python resolver that has already moved.

The first slice of each landed as a *seam*, not a move. `documents` computes the text of a document
outside the core (`crates/basemind-engine/src/extract/doc_component.rs`), and `semantic` computes
embeddings outside it (`crates/basemind-engine/src/embed_seam.rs`), but the core still owns the
document pipeline (xberg extraction, chunking, enrichment, embeddings, the Lance dataset) and the
vector store, behind the `documents` and `intelligence` feature gates. A `slim` build therefore
cannot scan documents at all: the helper answers text, and nothing in a `slim` core consumes it.

The constraint that makes this hard is that the helper is an *executable sidecar*, not a library:
alef fixes its deadline when the session opens, it streams one opaque payload per call, and it
cannot be interrupted mid-call (ADR-0063 point 4). The envelope of a helper call is bounded, and
every piece of state the pipeline needs — the Lance dataset, the embedding preset's model, the
chunker's configuration — belongs to one side of that boundary or the other, never both.

## Decision

Each stack moves in slices, and each slice keeps both paths answering until the core no longer links
the stack at all:

1. **Seam first, store second.** A slice adds the protocol message, the helper crate and a
   process-global seam with a per-store test seam, while the core keeps its own implementation as
   the fallback. The seam's parity test (helper answer equals the built-in answer) is the gate.
2. **The helper owns computation, the core owns orchestration until the store moves.** Extraction
   and embedding travel over the wire as data (text, vectors); chunking, enrichment and placement
   stay in the core so both paths store identical blobs. Moving the vector store (LanceDB,
   DataFusion, Arrow) is its own slice with its own decision, because the dataset's version and
   layout rules are ADR-0025's and a helper that owns datasets becomes resident state the daemon
   must schedule.
3. **A feature gate goes off in the slice that makes the component sufficient.** `documents` and
   `intelligence` stay as the built-in path until a `slim` build with the component answers the
   same queries with the same blobs; then the gate's in-core stack is what `slim` stops linking,
   and the fallback becomes the keyword lane, not the full pipeline.
4. **Budgets and parity are part of the slice.** Every helper ships with a measured archive and
   payload budget (`components/budgets.toml`), the conformance suite passes against its binary, and
   the parity fixture is recorded rather than derived.

## Consequences

Easier: the core's size falls in steps that can each be measured and reverted, and every step is
covered by a parity test that fails before a user sees a different answer. The daemon's scheduling,
memory ceiling and idle exit are already the component host's problem, so a moved stack inherits
them instead of growing its own.

Harder: the protocol grows a message per slice (version 4 today), and each bump must keep the
version-3 and version-4 producers readable while releases overlap. The wire carries data, not
chunks, so a helper's answer is re-chunked by the core — a cost that disappears when the chunker
moves. And a stack that is half moved is a stack with two places to fix a bug in.

Implications: `docs/size-baseline.md` re-records the gates as each stack leaves; the `documents`
feature gate's eventual removal is its own change; the vector store's slice needs an ADR of its own
for residency and dataset handover.

## Alternatives considered

- **Move each stack in one change** — rejected: a fully-moved stack has no fallback to compare
  against, so a divergence between helper and core would ship as a silent behaviour change rather
  than a failing parity test.
- **Keep both stacks in the core and ship `full` only** — rejected: the measured 387 MiB of the two
  tiers is the reason for the split, and a `slim` core that cannot read documents or search code by
  meaning is not a product.
- **Let the helper own the pipeline end to end** (chunking, enrichment and vectors in the helper) —
  rejected for now: it would move ADR-0025's dataset rules and the embedding preset's model lifetime
  into a sidecar the daemon has to keep resident, before the seam has proven the answers match.
