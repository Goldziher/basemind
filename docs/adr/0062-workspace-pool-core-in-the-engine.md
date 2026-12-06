---
status: accepted
date: 2026-12-06
amends: ["0039"]
---

# ADR-0062: The hot-workspace pool core lives in the engine

- **Deciders:** the repository owner
- **Related:** amends ADR-0039 (the two-crate table); ADR-0042 (concrete types over traits),
  ADR-0050 (one engine configuration per process), ADR-0024 (daemon and process model)

## Context

The bounded pool of hot read-write workspaces is what makes the daemon a multi-repository host: it
keeps each workspace's writer `Store` open behind its own lock, scans through it, and evicts the
least-recently-used entry past `hot_cap`. It lived entirely in `basemind`'s `comms` layer
(`src/comms/workspace_pool.rs`), beside the daemon's transport concerns. An embedder that serves
several repositories from one process therefore had to copy the pool or depend on the whole binary.

Only the pool's configuration record (`crate::pool_config::PoolConfig`) had moved into
`basemind-engine`. ADR-0039's crate table still placed the whole pool in `basemind`, and ADR-0042
requires the pool to be reached as a concrete type, so the split cannot hide the core behind a
trait object.

## Decision

1. **The synchronous core is `basemind-engine`'s.** `engine::workspace_pool::WorkspacePool` owns the
   map keyed by workspace id, the LRU eviction, the writer-store entries and their borrowed index
   handles, the serialisable status rows, `get_or_open`, `rescan`/`hosted_rescan`, the idle cluster
   sweep and the `Evicted` event. `WorkspaceTarget` (root plus store identity) moves with it; the
   `basemind` crate re-exports it at its old path.
2. **The transport shell stays in `basemind`.** `comms::workspace_pool::WorkspacePool` is a newtype
   over the engine pool whose `Deref` exposes the core, plus the hosted read stacks
   (`tokio::sync::Mutex` slots, the build gate, the host's git history), the
   `tokio::sync::Notify` the cleanup task waits on, the per-connection guard, and the daemon wiring.
   It plugs into the core through two seams, `HostedStacks` (live-connection pin, warm-stack trim,
   eviction notice) and `CleanupSignal`; the core's public items name neither tokio nor rayon.
3. **The core keeps concrete types** (ADR-0042). The shell reaches the pool by value; only the two
   host seams above are trait objects, because the engine cannot name the shell's async types.
4. **The bounds are `EngineConfig`'s.** A new `EngineConfig::pool: PoolConfig` field exposes
   `hot_cap`, `warm_read_stack_cap`, `read_stack_idle_ttl`, `scan_slots` and `build_slots` to the
   host. The CLI is the one place that reads `BASEMIND_WARM_READ_STACKS` and fills it; the engine
   reads no environment variable (ADR-0050).
5. **The crate table is amended.** `basemind-engine` now also holds the pool core; `basemind` holds
   its transport shell and the daemon in front of it. ADR-0039's rows and dependency rules are
   otherwise unchanged.

## Consequences

- An embedder takes `basemind-engine` and gets a multi-repository writer pool, with no dependency on
  the binary, the MCP adapter or the daemon's socket types.
- The core and the shell can evolve on their own clocks: the core is synchronous and testable without
  a runtime, and the shell owns every async and transport detail.
- The pool's writer entry still opens through the engine's store-open path: `Store::open_with_identity`
  under `LockHolder::Daemon`, which delegates to `Store::open_with_lock` with the default shared
  lock. `Workspace::open` is a different, wider path — it builds a config, git cache and history,
  settles a boot-scan plan and opens under `LockHolder::Serve` — and a daemon writer entry needs
  none of that, so `Workspace::open` is not the pool's open and unification onto it is left to a
  later step, not implied here.
- `scan_slots` and `build_slots` remain process-wide and the first pool built fixes them; the core
  holds the numbers, the host's gates stay in the binary.

## Alternatives considered

- **Leave the pool in `basemind` and publish it as a library feature.** Rejected: it still drags
  rmcp, the daemon and the MCP adapter into an embedder's graph.
- **Move the read stacks into the engine too.** Rejected: they are asynchronous by construction
  (`tokio::sync::Mutex`, the watcher task, the rmcp session), and ADR-0039 forbids tokio in the
  engine layer.
- **Reach the core through a trait object everywhere.** Rejected by ADR-0042: a second read path
  through a boxed trait buys nothing a concrete newtype with `Deref` does not, and it would hide the
  pool's methods from the daemon's tests.
