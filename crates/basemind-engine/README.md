# basemind-engine

The engine behind [basemind](https://github.com/Goldziher/basemind): a local index of a repository's
code (tree-sitter symbols, references, imports), git history, documents and agent memory, and the
synchronous operations that query it.

The crate has no command line, no MCP adapter and no daemon. The `basemind` crate puts those on top of
it; a program that wants the index without them depends on this crate alone.

```toml
[dependencies]
basemind-engine = { version = "0.34", features = ["code-search"] }
```

## Features

| Feature                                                   | Adds                                                              |
| --------------------------------------------------------- | ----------------------------------------------------------------- |
| `code-search`                                             | semantic search over code chunks (embeddings and a vector store)  |
| `documents`, `documents-ocr`, `documents-heic`, `documents-ner` | text extraction from PDFs, Office files, email, HTML, images   |
| `memory`                                                  | the shared memory notes store                                     |
| `code-intel-js`, `code-intel-stack`, `code-intel-python`  | import-resolved navigation (`code-intel` enables all three)       |
| `comms`                                                   | the daemon-hosted code paths (shared outline cache, scan queue)   |
| `test-support`                                            | helpers that tests of dependent crates use                        |

The crate never depends on `rmcp`, `clap` or `hyper`.

## Layout

- `store*`, `index`, `scanner*`, `extract`, `git*`, `config`: the on-disk stores and the scan pipeline.
- `embeddings`, `lance`, `scanner_docs*`: the retrieval layer, behind the features above.
- `engine`: `Workspace`, the caches it reads through and its operations, each failing with an
  `EngineError`.

## The supported surface

`basemind_engine::api` is what an embedder may depend on; every other top-level module is an internal,
crate-private and hidden from the documentation unless the `unstable-internals` feature is on. The
guide is [`docs/embedding.md`](../../docs/embedding.md); `crates/engine-embed` is the recipe as a
program.

## One call over the operations

`engine::api` holds `Request`, `Response` and `Workspace::call`: a request names an operation (the
tool's own name, such as `code_outline` or `git_log`) and carries its parameters; the response holds
the operation's own result type, which serializes as the tool answers it. `call` runs the same
`Workspace` method the MCP adapter and the CLI run, on the calling thread.

```rust
use basemind_engine::engine::api::{CallControl, Request};

let request: Request = serde_json::from_str(r#"{"op": "code_outline", "params": {"path": "src/lib.rs"}}"#)?;
let response = workspace.call(request, &CallControl::none())?;
```

Every operation the MCP surface and the CLI reach is in the table, including `code_search`,
`docs_search`, `code_chunk` and the memory operations. A build without the feature that backs one of
them answers that call with `EngineError::feature_missing`, as the tool does. The operation's
parameter type implements `Operation`, which names its result type: a Rust host with the parameters
can build the request with `request()` and read the answer with `take()`. Every answer type
deserializes from the JSON its `Serialize` writes, and `Response` derives `Deserialize` too; the
field-shaped answers rebuild the same typed value, while an answer written as rendered rows
(`code_symbols`, `code_grep`, `code_refs`, `code_search`, `docs_search`, `git_log`, `git_blame`,
`git_by_path`, `code_explain`) reads back through its rows.

## License

MIT
