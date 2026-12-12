# basemind-component-protocol

The wire vocabulary between the basemind core and its downloadable components (ADR-0063): a
component descriptor, session configuration, a resolve batch over raw file bodies, and per-file
facts that mirror `FileResolvedRefs`. The framed transport, lock, cache, packaging and signature
verification are [alef](https://github.com/xberg-io/alef)'s; this crate names only what the two ends
exchange. A component is an executable sidecar, so `call(header, body)` rides as one
`pack_call` payload under alef's `invoke_bytes("call", ..)`.

```rust
use basemind_component_protocol::{BasemindComponent, ComponentCallError};

struct PythonResolver;

impl BasemindComponent for PythonResolver {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        // encode_describe(&Describe { ... })
        todo!()
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        // decode_request(header), resolve the body ranges, encode_response(...)
        let _ = body;
        todo!()
    }
}
```

A component binary does not write the frame loop itself: `producer::serve_stdio(&PythonResolver)`
answers the handshake from the verified `component.json` alef installs beside the executable, then
dispatches calls to that trait. It speaks alef's protocol 2 (binary frames) to a host that offers
it and protocol 1 (JSON envelopes) otherwise.

The wire carries six kinds of work: per-file `Resolve` facts, one `Index` that names the corpus a
module resolver answers over (the repository's Python files), the module lookups the cross-file
stitch asks (`ResolveModule`: which file does this specifier, or this `from … import x` submodule,
name) with the repository-relative paths the component consulted, `Extract` (protocol 3): the
document tier's text, page counts and warnings for a batch of documents, one outcome per file —
extracted, declined, or failed with its reason, `Embed` (protocol 4): a batch of texts and the
model preset to vectorise them with, answered by one `f32` vector per text in request order, and
the vector-store operations (protocol 6, ADR-0065): `VectorUpsert`, `VectorSearch`, `VectorDelete`
and `VectorStats` against a dataset the `semantic` helper owns. Each names the dataset by its
absolute directory, model and dimension, so an index the core wrote opens in place and nothing
re-embeds. A batch's vectors travel in the frame body as concatenated little-endian `f32`s — the
header carries one row of identity per vector and the body exactly `rows × dim × 4` bytes — and a
body that is short, overrunning or at the 16 MiB frame cap is refused.

`schemas/component-protocol.json` is generated from the message types (`--features schemars`) and
is kept in step by `tests/schema.rs`.
