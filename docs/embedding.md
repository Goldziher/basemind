# Embedding basemind

`basemind-engine` is the index and its operations without the command line, the MCP server or the
daemon. A program that wants a repository's code map, references, git history or document search
depends on it alone.

## The supported surface

`basemind_engine::api` is what an embedder may depend on: the engine and its configuration, the scan
entry points, the retrieval traits, `Workspace`, `Request`, `Response` and `Workspace::call`, the
parameter and result types of the operations (`api::types`), and the error types. It is documented
item by item and is the only part of the crate that docs.rs lists by default.

Every other top-level module is an internal that the `basemind` crate uses. It is crate-private, and
hidden from the documentation and from `cargo-semver-checks`, unless the `unstable-internals` Cargo
feature is on, and a release may change or remove it without notice. The `basemind` crate enables the
feature. `Store` exposes `root()`, `basemind_dir()` and `view()`, `Workspace` exposes `root()` and
`config()`, and their public fields are `pub` only with the feature.

## The recipe

1. Install the process-wide configuration once: `Engine::new(EngineConfig::new(DataRoot::new(dir)))`.
2. Scan into a `Store`: `scan(root, &mut store, &config, ScanSource::WorkingTree, EmbedMode::Inline,
retrieval_wiring::backend())`.
3. Open a `Workspace` over the store, the root, a `GitCache` and `OpenOptions`.
4. Ask a question: `workspace.call(request, &CallControl::none())`, where a `Request` is an
   operation's name and parameters (`{"op": "code_outline", "params": {"path": "src/lib.rs"}}` as
   JSON), or call the matching `Workspace` method with the parameter type directly.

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

Use `Workspace::index_revision_with_cancel(rev, &cancel)` with a `basemind_engine::api::ScanCancel`
when the host needs to cancel a revision scan. Cancellation is cooperative while waiting for the
store write lock, during inventory, between files, and at progress callbacks during a file's native
Tree-sitter parse. Later extraction stages such as query walks and nested macro parsing can finish
before the next check. Cancellation before the stale-file purge returns `EngineError::Cancelled`.
Once the purge starts, the scan finishes publication and returns its actual outcome.

If no index holds the requested revision, `change_impact` still answers and records this in `notes` as
`dependents of base symbols were not read: no index holds revision <sha>`. Index the revision and retry to include
those dependents.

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

The daemon and the CLI reach the same identities: `basemind serve` and the tool subcommands take
`--workspace-id`/`--group-id`, including `scan`/`rescan` and the detached `embed-worker`; a relay
session and a forwarded scan carry them in their hello / `Rescan` request, and the daemon's workspace
pool keys its hot map by the workspace id, so two workspaces at one root under different ids are two
entries with disjoint cache directories and locks. A command without them opens the root-derived
workspace, unchanged. The git-history index still keys by path.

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

## Requests and responses

A `Request` is an operation's name and its parameters, so a host that speaks JSON (an RPC layer, a
queue worker) needs no per-operation code: `{"op": "code_outline", "params": {"path": "src/lib.rs"}}`
deserializes into one, `Workspace::call(request, &control)` runs it, and the `Response` serializes
back. A Rust host calls the matching `Workspace` method with the parameter type from `api::types`
and gets the typed result. Both paths run the same operation body, so a cursor, a `max_tokens`
budget and an error mean the same on each.

`CallControl` carries the caller's cancellation and deadline; `CallControl::none()` runs to
completion. A failure is an `EngineError`, and `EngineError::kind()` returns an `ErrorKind` (the
`isError` codes of the MCP surface) with a retry flag, so a host classifies an error without
matching its variants. Error text names no absolute host path: a data-home path is written
`$BASEMIND_DATA_HOME/...` and a repository path repository-relative.

## Blob storage

The content-addressed blob cache (file maps, document records, resolution records, chunk sidecars)
sits behind `BlobStore`: `get`, `put`, `contains`, `delete`, `touch` and `list` over a `BlobTier`
and a content hash. `FsBlobStore` is the default, over the data home's blob directory.
`WorkspaceSpec::blob_store(SharedBlobStore)` makes a workspace read its blobs through another
implementation (an object store, a shared volume); `MemoryBlobStore`, behind the `test-support`
feature, serves tests. Blob writes and garbage-collection sweeps still address the filesystem cache,
so a read-through implementation must hold the blobs the index references.

## Source trees

A scan reads the work tree by default. `ScanSource::Custom(Arc<dyn SourceTree>)` takes the candidate
files and their bytes from the host instead: `list` returns each file's path and size, and `read`
returns a file's bytes or `None`. Nothing is read from the file system for those files, so a bare
repository's commit (`GitTreeSource`), a tree built in memory (`MemTreeSource`) or an archive is
indexed with no checkout. Content keys remain the blake3 of the bytes `read` returns.

## Events

`set_events(Arc<dyn EngineEvents>)` installs one process-wide sink and `clear_events()` removes it.
The engine then reports scan phases (`ScanPhase`, `ScanProgress`), files indexed in a lesser form
(`DegradedFile`), a workspace released while idle (`Evicted`), a call that waited for memory
admission (`CallQueued`) and cache sweeps (`Gc`) as values. A workspace event names its
`WorkspaceId`, so a host that scans several repositories tells them apart. No event carries a file
path, a symbol name or query text, and nothing leaves the process. `on_event` runs on the thread
that produced the event and may be called from several at once, so it must be quick and must not
block. With no sink installed an event costs one relaxed atomic load.

## Vectors and retrieval

A scan reaches the embedding and vector stack through `Retrieval`. `retrieval_wiring::backend()`
binds the build's stack (empty without the `documents` or `code-search` feature), and a host
replaces a part with `Retrieval::embedder`, `Retrieval::vectors` or `Retrieval::documents`. `Embedder`
embeds code chunks; `Reranker` (see above) reorders search hits.

`VectorBackend` is the backend-neutral vector store contract: `capabilities`, `upsert`, `delete`,
`present`, `nearest`, `lexical` and `maintain`, over a `VectorNamespace` (a host-chosen partition,
a `ModelId` and a dimension), a `Collection` (code, documents, memory), content-keyed `RowKey`s and
a typed `Filter`. `delete` takes the same `Filter` as a query because a memory row is located by
its `(scope, visibility, owner)` namespace, not by its key alone. No signature names a store, a
path or SQL text. An in-memory implementation is the reference the others are compared with.

`Retrieval::backend(Arc<dyn VectorBackend>)` makes a host's backend the one the engine's code,
document and memory searches and its scan writes all use; the engine then creates no
`code-lance/`, `lance/` or `memory.lance/` directory. `EngineBuilder::retrieval(Retrieval)` installs
that stack on every workspace the engine opens, and a scan run directly takes the same value. A
scan writes its code chunks (embedded with `Retrieval`'s `Embedder`) and its document chunks to the
backend, under the namespace its searches read: `Retrieval::partition(name)` sets that namespace's
partition instead of the repository group.

A build with `documents` and no `code-search` keeps the local document lane even when a host
backend is installed: host document vectors need `code-search` (the host embedder and the document
sink that writes them are wired in only then), so `docs_search` reads the local `lance/` store and
the scan keeps writing it. `Retrieval::documents` can still replace that lane with a host sink in
such a build.

`VectorCapabilities::host_collected` says the host removes dead rows itself: the engine's sweeps
then never call `delete`, so a store shared by several hosts never loses a key this process did not
see die. `VectorCapabilities::lexical` says the backend has a lexical lane; `docs_search` runs it
when it exists and reports `lanes_unavailable` only for a lane that did not run.

What remains local-only: the default `LanceBackend` maps its namespaces to the three directories
the engine has always kept, so the on-disk layout is unchanged, and its namespace partition must be
the repository group. The code and document BM25/full-text indexes and the memory `memory.lance/`
tables are LanceDB's; a host backend without a lexical lane serves only the vector lane. `maintain`
and the store-ownership bookkeeping are no-ops for a host backend; a host owns its maintenance. A
scan sweeps the rows of a document only once it saw that document's key drop (a removed file, a
changed content, a document that stopped being embed-eligible), because the trait cannot enumerate a
backend's rows; a host whose store outlives those keys collects them itself.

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

The primitives behind those limits are internals, available with the `unstable-internals` feature:
`permit_gate::PermitGate` (a counting gate with blocking, timed and try acquire, and no async
runtime), `lane_gate::Lane` (a bounded set of slots for expensive calls, with an overflow pool for
abandoned work) and `backpressure::FootprintGate` (admission by memory footprint, fed by the
`MemoryProbe` of the builder). The host owns the waiting: it retries `try_claim` when the release
hook fires, so the engine never blocks a runtime thread.

## Engine features

`basemind-engine` has no default features. The `api` module is the same with any of them.

| Feature | Adds |
| --- | --- |
| `tokenizer` | the real o200k token counter for savings estimates |
| `intelligence` | the shared base of the retrieval stack (vector store and embedding runtime) |
| `documents` | document search over PDF, Office, spreadsheets, email, HTML, XML, Markdown and notebooks |
| `documents-ocr`, `documents-ocr-paddle`, `documents-heic` | OCR, PaddleOCR and HEIC photos |
| `documents-ner` | named-entity filters for document search |
| `code-search` | embeddings and reranking over code chunks |
| `memory` | semantic search over memory notes |
| `code-intel-js`, `code-intel-stack`, `code-intel-python`, `code-intel` | reference resolution for JavaScript and TypeScript, for stack-graph languages, for Python, and all three |
| `code-intel-lua` | Lua reference resolution through the EmmyLua analyzer, selected by `[code_intel] lua_resolver` |
| `code-intel-solidity` | Solidity reference resolution through Slang's binding graph, selected by `[code_intel] solidity_resolver` |
| `code-intel-ruby` | Ruby reference resolution through `ruby-prism` and Zeitwerk autoload paths, selected by `[code_intel] ruby_resolver` |
| `comms` | the daemon-hosted code paths (shared outlines, scan queue); the daemon is in the `basemind` crate |
| `unstable-internals` | the internal modules, in the documentation and the semver checks |
| `test-support` | in-memory test doubles such as `MemoryBlobStore` |

## Semver policy

`basemind-engine` is released with `basemind` at the same version. The `semver-checks` CI job runs
`cargo-semver-checks` against the last crates.io release of each published crate; it reports and
does not yet block (a break not in `.github/semver/allowlist.txt` is printed and fails a step the job
tolerates). The compatibility promise covers `basemind_engine::api` and what it re-exports. Types
that may grow (`EngineEvent`, `BlobTier`, `ScanSource`, `PoolConfig`) are `#[non_exhaustive]`, so a
new variant or field is not a break. Every other top-level module is an internal and may change in
any release; the `basemind` crate reaches them through `unstable-internals`.

## tower adapters

`crates/basemind-engine-tower` adapts the engine's synchronous seams to `tower::Service`, so timeout,
retry, rate limit, concurrency limit, load shedding and metrics come from `tower` layers the host
chooses. `ServiceEmbedder` turns an embedding service into an `Embedder`, `ServiceReranker` turns a
rerank service into a `Reranker`, and `EngineService` goes the other way: the engine's operations
as a service, with `DeadlineLayer` to bound a call. A failed or timed-out model service is a
retryable `RetrievalError`. The engine itself names no `tower` or async-runtime type; the adapters
are a downstream crate and are not published (see the crate list in the README).
