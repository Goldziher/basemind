# basemind-engine-tower

`tower` adapters for [`basemind-engine`](../basemind-engine). The engine's seams are synchronous
traits and the engine crate names no async runtime; this crate adapts a `tower::Service` to them so a
host gets timeout, retry, rate limit, concurrency limit and load shedding as layers.

- `ServiceEmbedder<S>` turns a `Service<EmbedRequest, Response = EmbedResponse>` into an `Embedder`.
  It blocks on a supplied multi-thread runtime handle (`new` refuses a current-thread one); a timeout or load-shed error of the service becomes a
  retryable `RetrievalError` (`is_retryable`), which a scan logs before it carries on.

Not yet here: `ServiceReranker` (needs the reranker trait) and `EngineService` over `Workspace::call`.

It is a workspace of its own and is never published; CI builds and tests it in a separate job.

```sh
cargo test --manifest-path crates/basemind-engine-tower/Cargo.toml
```
