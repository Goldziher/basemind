# Component conformance

A basemind component is an executable sidecar that speaks alef's framed stdio transport and
basemind's message protocol (ADR-0063). Every component — the in-tree `resolver-python`, a third
party's, one written by hand against
[`schemas/component-protocol.json`](../crates/basemind-component-protocol/schemas/component-protocol.json)
— is reached by the same host, so the contract that host relies on is checked the same way for all
of them.

`crates/basemind-component-conformance` spawns a component binary, hands it a generated
`component.json` and drives the frames `crates/basemind-component-protocol/src/producer.rs`
documents.

## What the suite guarantees

Each case runs in a process of its own, so a fault that leaves one connection unusable cannot change
the verdict of the next.

| Case | Asserts |
|---|---|
| `handshake` | The descriptor passes the rule alef's own handshake applies: a protocol alef speaks, an ABI it loads, the manifest's component id and version, the feature-set hash compared as decoded bytes (so an equivalent hex encoding passes and a malformed one fails), and every `provides` entry including the `basemind` contract; a `max_in_flight` it carries is a positive `u32`. The component's own `describe` then passes the identity and protocol rule the host applies before a call. |
| `unknown_method` | A call for a method the contract does not serve answers a nonzero status, and the connection still serves afterwards. |
| `short_payload` | A `call` payload too short to carry its header length answers a nonzero status; the connection stays usable. |
| `undecodable_header` | A call whose request header, or whose alef contract/method header, does not decode answers a nonzero status rather than an answer; the connection stays usable. |
| `second_describe` | `describe` sent again on one connection answers the component's own description, byte-identically, and the connection stays usable. |
| `garbage_frame` | A frame body that is not an envelope ends the child, nonzero, within the deadline. |
| `oversize_frame` | A frame declaring a length above `MAX_FRAME_SIZE` ends the child, nonzero, within the deadline. |
| `deterministic` | Two fresh processes answer the describe handshake and the same `Index` request with the same bytes, so a component cannot fold an address, a timestamp or a hash map's iteration order into an answer it repeats. |

Every read is bounded by a deadline (15 seconds by default, per launch), so a component that stops
answering fails one case instead of hanging the run.

The suite does not cover what a component *answers* — parity between a component and the engine
built into the core is its own check, documented below — nor its memory or CPU budget, nor the
release pipeline that signs its archive. See [`components-release.md`](components-release.md) for
that half.

## Parity with the engine

`resolver-python` is ty's module resolver as a component, and the same resolver is compiled into the
core under `code-intel-python`. `crates/basemind-component-resolver-python/tests/parity/` holds the
proof that the two agree: `fixture/` is a small Python tree covering a flat module, a `src/` layout
package, a regular package (relative imports, a relative climb and `from … import` read as a
submodule), a stub-only module, a miss, and a name both the repository root and `src/` hold, for
which `src/` wins. `answers.json` is the recorded table: one target per lookup, reviewed against
the fixture rather than derived from either resolver. `tests/parity.rs` drives the component binary
over the table and `crates/basemind-engine/src/intel/resolver_python_parity_tests.rs` drives the
in-process resolver over it; both compare against the file, so a change in either engine has to
justify one edit to the table.

`semantic`'s parity is asserted on the vectors themselves, which is why it lives beside the
embedder it compares against: `crates/basemind-component-semantic/tests/core_parity.rs` calls the
component's own library with the shared fixtures and compares every coordinate to the in-process
embedder by `f32::to_bits`. (It lives here, not in the engine's tests, because the helper depends on
the engine: an engine dev-dependency on the helper would unify the helper's features into the
engine's default test build.) The promised case is the dynamically quantized `fast` preset, which
both sides run one text at a time, on the CPU execution provider. It needs the preset's weights, so
it is `#[ignore]`d and downloads them on the first run:

```bash
cargo test -p basemind-component-semantic --features vector --test core_parity -- --ignored
```

The conformance suite itself needs no weights: it drives the handshake, the framing and the shared
protocol contract, not a model.

`semantic`'s vector operations are the engine's own store code behind a wire (ADR-0065), so their
parity is asserted where both paths are reachable:
`crates/basemind-component-semantic/tests/vector.rs` writes one fixture twice — through the engine's
`LanceBackend` and through the component's `VectorUpsert` — and asks both directories the same
questions. For the code, memory and document stores it compares the recorded state, the hit keys,
their order, the distances on the wire and the delete counts, so a second implementation of the row
mapping, the predicates or the version rules fails a test rather than shipping:

```bash
cargo test -p basemind-component-semantic --features vector --test vector
```

## Running it against a binary

```bash
cargo run -p basemind-component-conformance --bin basemind-component-conformance -- \
  target/debug/basemind-component-resolver-python resolver-python 0.0.0
```

The arguments are the binary, the component id and the version it was built as. The id defaults to
the binary's name without alef's `basemind-component-` prefix, and the version to `0.0.0`, which is
what every in-tree component crate is pinned to. Each case prints `ok` or `FAIL` with what it
observed, and the exit status is 1 when any case fails, so a pipeline can gate on it.

From a Rust test, the same suite is a function:

```rust
let outcomes = basemind_component_conformance::run(
    std::path::Path::new(env!("CARGO_BIN_EXE_my-component")),
    &basemind_component_conformance::Identity::new("my-component", env!("CARGO_PKG_VERSION")),
);
assert!(outcomes.iter().all(|outcome| outcome.ok), "{outcomes:?}");
```

`Session` is public for a component with more than the shared contract to prove: it exposes the
handshake, a normal `call`, and the raw framing (`send_frame`, `send_call_with_header`,
`describe_raw`, `answer`, `ended`) the cases use, so an engine-specific check can live in the
component's own crate.

## The fault component

`basemind-component-fault` is a second binary in the same crate, and it is test-only: it answers
nothing useful and is never packaged into a release. `BASEMIND_COMPONENT_FAULT` selects its
behaviour — `ok` (the default), `crash`, `hang`, `leak`, `garbage`, `lie_identity`, `lie_protocol`,
`protocol_v5`.
An environment variable is the channel because alef starts a sidecar with its environment cleared to
an allowlist that does not name it, so an installed component can only ever run `ok`; only a test
that spawns the binary itself, or one whose host passes the variable through, can ask for a fault.
`BASEMIND_COMPONENT_FAULT_ID` overrides the component id it describes itself as, so a host test can
run two of them in one supervisor under two installed identities.

`crates/basemind-component-conformance/tests/suite.rs` runs the whole suite against it and then
asserts each fault's host-visible outcome — a payload that does not decode as a `Response`, an
identity or protocol version the host's rule refuses, a connection that ends, a call that misses its
deadline, a resident set that grows. A case that stopped firing would fail there rather than pass
because it examined nothing.

`src/components/host/fault_tests.rs` drives the same binary through the real helper supervisor:
a crash fails only the call in flight and the fresh child serves the rest of the batch, a hang is
killed at its deadline, a leak is killed at its ceiling, and a sibling component keeps answering
while another one restarts. Those tests are `#[ignore]`d because they spawn processes, and they fail
rather than pass when `BASEMIND_COMPONENT_FAULT_BIN` does not name the built binary; CI sets it.
