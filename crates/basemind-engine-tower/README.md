# basemind-engine-tower

`tower` adapters for [`basemind-engine`](../basemind-engine). The engine's seams are synchronous
traits and the engine crate names no async runtime; this crate adapts a `tower::Service` to them so a
host gets timeout, retry, rate limit, concurrency limit and load shedding as layers.

- `ServiceEmbedder<S>` turns a `Service<EmbedRequest, Response = EmbedResponse>` into an `Embedder`,
  and `ServiceReranker<S>` a `Service<RerankRequest, Response = RerankResponse>` into a `Reranker`.
  Both block on a supplied multi-thread runtime handle (`new` refuses a current-thread one). A
  timeout, a shed call or any other service failure becomes `RetrievalError::Embed`, which
  `RetrievalError::retryable` reports as retryable; a scan logs it before it carries on, and a
  search reports its rerank lane as unavailable.
- `EngineService` is a `Service<EngineCall>` over `Workspace::call`: the host supplies the lookup from
  a `WorkspaceId` to an open workspace, the operation runs on `spawn_blocking`, and dropping the
  future (a timeout layer firing) trips the cancellation check the operation polls. `DeadlineLayer`
  sets each call's deadline. `EngineServiceError::kind` classifies failures with
  `EngineError::kind`.

It is a workspace of its own and is never published; CI builds and tests it in a separate job.

```sh
cargo test --manifest-path crates/basemind-engine-tower/Cargo.toml
```
