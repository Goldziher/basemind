# basemind-fuzz-crates

cargo-fuzz targets for the workspace crates that decode or interpret untrusted input: the component
protocol, the engine's tower adapters, `lsp-positions`, the stack-graphs crates and the `.tsg` rule
parser. The crate has an empty `[workspace]`, so it builds on its own and the main workspace excludes
`fuzz`.

## Targets

| Target | Surface |
| --- | --- |
| `component_protocol_codec` | `decode_request`, `decode_response` and `decode_describe` on arbitrary bytes; a decoded message re-encodes and decodes to itself |
| `component_protocol_sidecar` | `unpack_call` on arbitrary payloads, the header it yields decoded as a request, `pack_call` / `unpack_call` round trip and refusal of every cut inside the header |
| `tsg_parse` | the `.tsg` parser and checker (`tree_sitter_graph::ast::File::from_str`) on arbitrary text, against the Python grammar |
| `tsg_embedded_mutated` | the embedded `python.tsg` mutated by structured edits; a file that still parses is executed against a fixed source under a time limit |
| `tsg_stack_graph_build` | the embedded Python rules executed on arbitrary source, then partial path stitching under a time limit |
| `stack_graph_stitch` | stitching over arbitrary, usually cyclic, stack graphs under a phase budget; `StackGraph` has no serialised form in this tree, so graphs are built from structured input |
| `lsp_positions` | line, column, UTF-16 and grapheme conversions over arbitrary UTF-8 with arbitrary line and column picks |
| `engine_tower_classify` | arbitrary service error strings through `ServiceEmbedder`, which reaches the crate-private `classify` |

The `.tsg` targets use the Python grammar only: the other embedded rule files parse as rules but fail
the query check against it, so only `python.tsg` reaches the executor.

## Run

From the repository root, with a nightly toolchain and `cargo install cargo-fuzz`:

```sh
cargo +nightly fuzz run --fuzz-dir fuzz/crates <target> /tmp/basemind-fuzz/crates/<target> \
  -- -rss_limit_mb=2048 -timeout=5 -max_total_time=600
```

The first path after the target is the corpus; libFuzzer writes new inputs to it. List the targets
with `cargo +nightly fuzz list --fuzz-dir fuzz/crates`. Crashes land in `fuzz/crates/artifacts/<target>`;
reproduce one with `cargo +nightly fuzz run --fuzz-dir fuzz/crates <target> <artifact>`.

## Seed corpora

```sh
corpus=/tmp/basemind-fuzz/crates
mkdir -p "$corpus"/{tsg_parse,tsg_stack_graph_build,lsp_positions}
cp crates/basemind-engine/src/intel/tsg/*.tsg "$corpus/tsg_parse/"
cp tests/fixtures/tsg/python/*.py "$corpus/tsg_stack_graph_build/"
find tests/fixtures/tsg -type f -size -4k -exec cp {} "$corpus/lsp_positions/" \;
```

`component_protocol_*`, `stack_graph_stitch`, `tsg_embedded_mutated` and `engine_tower_classify`
take structured or byte input that needs no seeds.

Open findings from reading these crates are in `FINDINGS.md`.
