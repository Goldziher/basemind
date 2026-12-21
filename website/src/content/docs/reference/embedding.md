---
title: Embedding basemind-engine
description: Use the index and its operations from your own Rust program through basemind-engine, without the CLI, the MCP server or the daemon.
---

## Depend on it

```sh
cargo add basemind-engine --features code-search
```

The crate has no command line, no MCP adapter and no daemon, and never depends on `rmcp`, `clap` or
`hyper`. It has the same retrieval, document and code-intel features as the `basemind` binary and no
default features: see [Cargo features](/reference/cargo-features/#the-basemind-engine-crate).

## The supported surface

`basemind_engine::api` is what an embedder may depend on: the engine and its configuration, the scan
entry points, the retrieval traits, `Workspace`, `Request`, `Response` and `Workspace::call`, the
parameter and result types of the operations (`api::types`), and the error types. It is documented
item by item and is the only part of the crate that docs.rs lists by default.

Every other top-level module is an internal that the `basemind` crate uses. It is `pub`, but it is
hidden from the documentation and from `cargo-semver-checks` unless the `unstable-internals` Cargo
feature is on, and a release may change or remove it without notice. The `basemind` crate enables the
feature.

## The recipe

1. Install the process-wide configuration once: `Engine::new(EngineConfig::new(DataRoot::new(dir)))`.
2. Scan into a `Store`: `scan(root, &mut store, &config, ScanSource::WorkingTree, EmbedMode::Inline,
retrieval_wiring::backend())`.
3. Open a `Workspace` over the store, the root, a `GitCache` and `OpenOptions`.
4. Ask a question: `workspace.call(request, &CallControl::none())`, where a `Request` is an
   operation's name and parameters (`{"op": "code_outline", "params": {"path": "src/lib.rs"}}` as
   JSON), or call the matching `Workspace` method with the parameter type directly.

## One call over the operations

`engine::api` holds `Request`, `Response` and `Workspace::call`. A request names an operation (the
tool's own name, such as `code_outline` or `git_log`) and carries its parameters; the response holds
the operation's own result type, which serializes as the tool answers it. `call` runs the same
`Workspace` method that the MCP adapter and the CLI run, on the calling thread.

```rust
use basemind_engine::engine::api::{CallControl, Request};

let request: Request = serde_json::from_str(r#"{"op": "code_outline", "params": {"path": "src/lib.rs"}}"#)?;
let response = workspace.call(request, &CallControl::none())?;
```

`code_search`, `docs_search`, `code_chunk` and the memory operations are not in it yet: their
signatures depend on a build's features.

`basemind-engine` is the index and its operations without the command line, the MCP server or the
daemon. A program that wants a repository's code map, references, git history or document search
depends on it alone.

## Changes against a base revision

`change_impact` (`Workspace::change_impact("A..B")`, also `A...B`) lists the symbols a change touches and,
with their dependents, who still calls what it removed or reshaped. The head side is read from the
workspace's own index when it holds that commit cleanly; the base side is read from a revision view, which a
host with no work tree to scan (a bare mirror) and no CLI to run `basemind scan --rev` builds with
`Workspace::index_revision`:

```rust
let base = workspace.index_revision("origin/main")?; // a sha, a ref or any expression git resolves
let impact = workspace.change_impact("origin/main..HEAD")?;
```

`index_revision` is the same pass as `basemind scan --rev <rev>`: the commit's blobs are read from the object
database. It differs in one way: it runs `EmbedMode::Deferred`, so it writes the code map and the document text
but no vectors, because `change_impact` reads only the code map and a model load would be paid for nothing.
A revision view indexed this way is not served by semantic search until a scan of it embeds. It holds the
store write lock while it runs, so reads block, and it returns the scan's `ScanReport`. It fails with
`EngineError::Unavailable` when the workspace is read-only, hosted by a daemon or not in a git repository, and
with `EngineError::InvalidArgument` when the revision does not resolve.

Without it, `change_impact` still answers, but its `notes` say `dependents of base symbols were not read: no
index holds revision <sha>`; index the revision and ask again.

## Identity

A workspace is kept under a name in the data home: its cache directory, lock and `status.json` by
a `WorkspaceId`, its group index and memory notes by a `GroupId`. Both default to a hash of the
root, which is wrong for a host whose paths are not stable (containers and CI runners that mount
different repositories at one path, an index built where the checkout lives elsewhere). Such a host
passes its own ids with `WorkspaceSpec::workspace_id` and `WorkspaceSpec::group_id`; an id is 1 to
128 characters of `[a-z0-9._-]`, and an invalid one fails with `InvalidArgument` before any
directory exists.

- Two repositories opened at one path under different ids use disjoint directories and never purge
  each other's rows.
- The same id opened at two paths reuses one index and does not rebuild it; the cache directory's
  marker records the last root it was opened at.
- A caller-supplied `GroupId` must be unique among the engines that share a data home: two engines
  that supply the same one share one group index and one memory store.
- `index_status` reports `workspace_id`, `group_id` and `last_root`.

## The write lock

A workspace store holds an exclusive write lock, by default an advisory `flock` on its cache
directory. A host where `flock` is unreliable passes its own `WorkspaceLock` with
`WorkspaceSpec::lock(SharedLock::new(lock))`: it is acquired once when the workspace opens (and once
more when a read-only store is upgraded for a scan), released when it drops, and a refusal fails the
open with the store-busy error. The lock must still exclude a second process; the index database
holds its own exclusive lock, so a lock that grants twice does not make a second open succeed.

Every operation is synchronous. Run it on a blocking thread from an async runtime.

`crates/engine-embed` is this recipe as a program that CI builds and runs on every platform the
binaries ship for; it imports from `basemind_engine::api` only.

## Pools and gates

A host that serves many repositories from one process bounds its resources itself. `PoolConfig`
holds the numbers: workspaces kept hot (`hot_cap`), read stacks kept warm (`warm_read_stack_cap`),
how long an idle read stack lives (`read_stack_idle_ttl`), concurrent scans (`scan_slots`) and
concurrent read-stack builds (`build_slots`). Its defaults are the daemon's, every `with_*` setter
raises zero to one, and the engine reads no environment variable for them.

The daemon's `scan_slots` and `build_slots` are process-wide and the first pool built decides them:
one gate serves every workspace in the process, so a later pool with different counts runs its work
under the first pool's counts. A host that needs a different bound supplies it to the first pool it
builds, or runs a second process. This is the contract until the pool moves into the engine (#559),
which can own one gate per pool.

## Seams on the engine

`Engine::builder()` takes the parts a host supplies, and every workspace opened with
`Workspace::open(&engine, spec)` uses them:

- `token_estimate(Arc<dyn TokenEstimate>)` sets how a `max_tokens` budget costs a list item
  (`estimate_bytes(bytes)`; the default `BytesPerFour` is bytes / 4). A client that budgets in another
  unit gets `budgeted` and `next_cursor` that agree with its budget.
- `reranker(Arc<dyn Reranker>)` replaces the cross-encoder of `code_search` and `docs_search`;
  `NoReranker` skips the stage. `Reranker::rerank` receives a `RerankControl` and returns
  `RetrievalError::Cancelled` once the caller has cancelled.
- `memory_probe(Arc<dyn MemoryProbe>)` supplies the footprint gate's memory numbers.

## Adapting async services

`basemind-engine-tower` adapts a `tower::Service` to the engine's synchronous seams, so a host gets
timeout, retry, rate limit, concurrency limit and load shedding as layers. It is a workspace of its
own and is never published.

- `ServiceEmbedder` and `ServiceReranker` turn a `Service` into an `Embedder` and a `Reranker`. Both
  block on a supplied multi-thread runtime handle. A timeout, a shed call or any other service
  failure becomes a retryable `RetrievalError::Embed`.
- `EngineService` is a `Service` over `Workspace::call`: the operation runs on `spawn_blocking`, and
  dropping the future (a timeout layer firing) trips the cancellation check the operation polls.
  `DeadlineLayer` sets each call's deadline.

## Launching agents

`basemind-agents` is the provider layer of the cross-harness agent launch: a trusted `LaunchConfig`
from the operator, a `LaunchRequest` that a model may choose, and a `Supervisor` that applies a
`LaunchPolicy` (off by default). The crate has no MCP tool, no CLI and no daemon wiring. See
[the `agent_launch` tool](/reference/mcp-tools/#agent_launch-agent_stop--launching-agents).
