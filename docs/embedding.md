# Embedding basemind

`basemind-engine` is the index and its operations without the command line, the MCP server or the
daemon. A program that wants a repository's code map, references, git history or document search
depends on it alone.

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
