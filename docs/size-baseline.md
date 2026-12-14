# Size baseline

The component split (ADR-0063) is sized against measurements, not estimates. This page records the
measurements and the gate built from them (#844).

## How to reproduce

```bash
scripts/measure-size.sh --features slim   # stripped bytes and .text of one feature set
scripts/measure-size.sh --no-features     # the same for a build with no features at all
scripts/check-core-size.sh --record       # record a triple's ceiling (measurement + 10%)
scripts/check-core-size.sh                # the CI gate
```

`measure-size.sh` builds `basemind` with exactly the named feature set (default `slim`), strips a
copy the way the release archive is stripped, and prints the file bytes plus the text section
(`Section __text` on Mach-O, `.text` on ELF). Re-recording a triple is a deliberate commit that
says why the ceiling moved.

## The core (`slim`)

`slim` is `comms` + `code-intel-js` + `code-intel-stack` + the component host: everything that
answers without a model or a heavy engine. Release profile as shipped, stripped.

| Triple | Stripped | `.text` | Ceiling (measured + 10%) |
|---|---:|---:|---:|
| `aarch64-apple-darwin` | 50,853,464 (48.5 MiB) | 30,469,872 (29.1 MiB) | 55,938,810 |
| `aarch64-unknown-linux-gnu` | 42,842,792 (40.9 MiB) | 30,499,080 (29.1 MiB) | 47,127,071 |

The `full` release binary for comparison, measured on the same machine and day: 299,179,896 bytes
(285.3 MiB) on `aarch64-apple-darwin`, `.text` 145,343,524 (138.6 MiB). The slim core is 17% of that
file size and 21% of its text.

Both text sections sit 29.1 MiB into the arm64 `ld64` 128 MB branch range: 23% of the limit the
`[profile.release.package."*"]` comment in `Cargo.toml` exists to stay under.

## Per-feature

Each row is `scripts/measure-size.sh --features "<set>"` (the `none` row with `--no-features`) on a
clean release build of `0.35` on `aarch64-apple-darwin`, measured 2026-12-10. The two ends come first: a build with no features at
all, and `slim`. Every other row is the `slim` core plus exactly one tier, so its difference from
the `slim` row is what that tier costs a build that carries no other. A tier's own dependencies are
included in its delta — `documents` pulls `intelligence` and `tokenizer` — which is the number a
component has to beat to pay for itself. The `documents`, `memory` and `code-search` rows were
measured while each still implied `intelligence`; since ADR-0064's slices the three carry only the
collection and the preset metadata (`embed-presets`), the extraction and embedding stacks are the
`intelligence` tier, and a component answers them when it is installed, so those rows are a one-off
rather than a standing gate.

| Feature set | Stripped | `.text` | Over `slim` (file / text) |
|---|---:|---:|---:|
| `none` | 31.7 MiB | 18.4 MiB | −16.8 / −10.7 MiB |
| `slim` | 48.5 MiB | 29.1 MiB | — |
| `slim,intelligence` | 73.6 MiB | 47.0 MiB | +25.1 / +18.0 MiB |
| `slim,documents` | 262.0 MiB | 127.7 MiB | +213.5 / +98.6 MiB |
| `slim,documents-ocr` | 279.7 MiB | 136.0 MiB | +231.2 / +107.0 MiB |
| `slim,documents-heic` | 281.3 MiB | 136.9 MiB | +232.8 / +107.8 MiB |
| `slim,documents-ner` | 262.2 MiB | 127.8 MiB | +213.7 / +98.7 MiB |
| `slim,code-search` | 222.1 MiB | 109.0 MiB | +173.6 / +80.0 MiB |
| `slim,memory` | 221.4 MiB | 108.6 MiB | +172.8 / +79.6 MiB |
| `slim,tokenizer` | 55.8 MiB | 32.0 MiB | +7.2 / +2.9 MiB |
| `slim,code-intel-python` | 51.6 MiB | 30.0 MiB | +3.1 / +0.9 MiB |
| `full` | 285.3 MiB | 138.6 MiB | +236.8 / +109.5 MiB |

What the rows say:

* **`documents` is the core's cost centre.** One document tier — xberg's format stack on top of the
  vector store `intelligence` already pulls — is 4.4× the `slim` core by itself. Every other tier
  is a rounding error beside it, and it is why a document component is the largest single win
  available to the split.
* **`code-search` and `memory` are almost the same build.** Both are LanceDB and Arrow plus one
  index on top: +173.6 and +172.8 MiB over `slim`, and `full` carries both for only ~5 MiB more
  than the `documents-ocr` row, because the shared half is paid once.
* **`intelligence` is the vector-store floor** (+25.1 MiB) that `documents`, `code-search` and
  `memory` each build on, so a component that moves one of them out must move the store too or
  the core keeps paying it.
* **`tokenizer` costs +7.2 MiB** for the real o200k tables.
* **`code-intel-python` costs +3.1 MiB** (`.text` +0.9): ty, ruff and their salsa pin. `slim` does
  not carry it, so that is what a build that wants ty's Python resolution pays, and what the
  `resolver-python` component keeps out of the core rather than a saving a `slim` build already
  had. It is small next to a language grammar set or a model — the component split's size argument
  is about the document and vector tiers, not this one.
* **`documents-ner` adds 0.26 MiB** over `documents`: the ONNX runtime is already linked by the
  document stack, so the entity model is nearly free in a build that has documents at all.
* **A no-feature build is 31.7 MiB**, so `slim`'s `comms` + two code-intel lanes cost 16.8 MiB —
  the price of the daemon, MCP and the JavaScript and C-family resolution lanes.

## Attribution (`slim`, `aarch64-apple-darwin`)

`cargo bloat --release --no-default-features --features slim --crates` over the same build (`full`
runs out of memory at this size, which is why the issue names `nm` instead; for the core
`cargo bloat` is enough). `.text` 29.1 MiB; the file is 56.1 MiB before stripping.

| Crate | `.text` | Share |
|---|---:|---:|
| `basemind` | 4.7 MiB | 16.0% |
| `basemind-engine` | 4.2 MiB | 14.4% |
| `std` | 3.8 MiB | 12.9% |
| `serde_core` | 1.2 MiB | 4.1% |
| `rmcp` | 1.0 MiB | 3.4% |
| `tokio` | 0.9 MiB | 3.2% |
| `jsonschema` | 0.9 MiB | 3.0% |
| `gix` | 0.8 MiB | 2.9% |
| unknown | 0.8 MiB | 2.7% |
| `aws_lc_sys` (rustls crypto) | 0.7 MiB | 2.3% |
| `serde_json` | 0.6 MiB | 2.2% |
| `agent_client_protocol_schema` | 0.5 MiB | 1.7% |
| `oxc_parser` | 0.4 MiB | 1.5% |
| `basemind_agents` | 0.4 MiB | 1.4% |
| `lsm_tree` | 0.4 MiB | 1.4% |
| 275 more | 9.1 MiB | 31.2% |

C code (tree-sitter's parsers, mimalloc) lands in the crate that links it or in `[Unknown]`; it has
no separate row here because `cargo bloat` already attributes it through the linking crate.

## The gate

`scripts/check-core-size.sh` builds `slim`, strips a copy and compares it to
`benchmarks/core-size.json`. The `core-size` job in `ci.yaml` runs it on `ubuntu-24.04-arm` for every
PR. A triple with no baseline prints a candidate and passes, so the first run on a new architecture
is a recorded measurement, not a false failure; a baseline whose `features` differ from the run is
refused.

The release workflow should run the same script on each shipped `slim` archive before upload once
the release default moves to `slim`; today it ships `full`, which this gate deliberately does not
measure.
