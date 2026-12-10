# Size baseline

The component split (ADR-0063) is sized against measurements, not estimates. This page records the
measurements and the gate built from them (#844).

## How to reproduce

```bash
scripts/measure-size.sh --features slim   # stripped bytes and .text of one feature set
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

The `full` release binary for comparison (`0.34` cut, from the CHANGELOG): 290.2 MB on
`aarch64-apple-darwin`, `__text` 122.0 MB. The slim core is 17% of that file size and 24% of its
text.

Both text sections sit 29.1 MiB into the arm64 `ld64` 128 MB branch range: 23% of the limit the
`[profile.release.package."*"]` comment in `Cargo.toml` exists to stay under.

## Per-feature

Each row is `scripts/measure-size.sh --features <set>` on a clean release build. The `full` row is
the shipped `0.34` measurement; the rest are recorded as they are taken. A feature set the release
does not ship is measured to know what a component would remove, never to gate it.

| Feature set | Triple | Stripped | `.text` |
|---|---|---:|---:|
| `slim` | `aarch64-apple-darwin` | 48.5 MiB | 29.1 MiB |
| `slim` | `aarch64-unknown-linux-gnu` | 40.9 MiB | 29.1 MiB |
| `full` | `aarch64-apple-darwin` | 290.2 MB | 122.0 MB |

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
