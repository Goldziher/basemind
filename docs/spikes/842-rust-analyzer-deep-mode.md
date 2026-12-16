# Spike 842: rust-analyzer (`ra_ap_*`) as an opt-in deep mode for Rust

Desk evaluation of the issue's design, plus registry and repository facts read on 2026-12-14. The measurements quoted from the issue were taken by the issue author's earlier prototype against `ra_ap_*` 0.0.369; nothing was rebuilt for this page.

## Facts

| Item | Finding |
|---|---|
| Upstream | `rust-lang/rust-analyzer`; pushed 2026-12-14; 17k stars; Apache-2.0 (crates are MIT OR Apache-2.0) |
| crates.io | `ra_ap_*` republished weekly; latest 0.0.370 (2026-12-07). Downloads: `ra_ap_hir` 2.1M, `ra_ap_ide` 1.8M, `ra_ap_load-cargo` 0.75M, `ra_ap_rust-analyzer` 0.38M |
| Stability | 0.0.x, breaking API changes every release; no semver promise |
| Toolchain | `rust-version = 1.98`, edition 2024 on `main` |
| salsa | `main` requires `salsa 0.28.6`; the issue records that `ty_python_core` pins `=0.28.5`, and two salsa copies cannot coexist in one build (#769) |
| Library fit | `load-cargo` + `ide` give `StaticIndex`, `goto_definition`, `find_all_refs`, `call_hierarchy`; this is the same path `rust-analyzer scip` uses |
| Cost (issue prototype) | ripgrep: 1.1-4 s load, 11-25 s full index, 0.66-1.0 GB RSS. 1,333-file snapshot: 214-378 s, 3.6-7.1 GB RSS. basemind's own scan: 6.5 s and 320 MB on ripgrep |
| Precision (issue prototype) | 80/80 sampled edges correct; name-only Rust callers about 7% precise |

## Fit with the engine rules

- **Consumption.** Published on crates.io with caret requirements, so it passes the no-git-dependency rule. Lockstep versions across the `ra_ap_*` crates need a CI check.
- **Default engine?** No. 1-7 GB and minutes on a large workspace break the default budget. The issue's own verdict (opt-in, config-gated, fallback to name-only) is the right shape.
- **Toolchain.** Needs `cargo`, sysroot and `rust-src` on the user's machine; build scripts and proc macros off by default because they run user code. That is a documented, detectable requirement, and `doctor` can report it.
- **Packaging.** In-process needs a ty release or pin that shares salsa with rust-analyzer; the issue also cites about 9 MB of `__text` and the `aarch64-apple-darwin` link limit. A helper binary (`basemind-rust-ra`, spawned by the daemon) avoids both and isolates memory and panics.
- **Maintenance.** Weekly breaking bumps cost about half a day each per the issue; keep all `ra_ap_*` use in one module with a golden-edge test as the gate.

## Verdict: adopt-behind-feature, helper-binary packaging first

Ship as `code-intel-rust-ra`, off by default, `rust_resolver = "name-only"` by default, as the issue designs. Prefer the helper-binary route unless the link-size check proves in-process is safe and the salsa pin is resolved. The precision gain (7% to near-total) justifies the opt-in mode; the cost forbids default-on.

## Could not be measured here, and the measurement to run

1. **Link size.** Build `full` with and without the feature on `aarch64-apple-darwin`; record `size -m` `__text` delta and whether the link succeeds. Decides in-process vs helper binary.
2. **salsa alignment.** `cargo tree -d -e normal` on a build that enables both ty and `ra_ap_*`; expect two salsa versions until ty moves. Also try the `main` of ty noted in the issue.
3. **Clean build delta.** `cargo build --release --features code-intel-rust-ra` on a clean target dir: wall time and `cargo tree -p basemind-engine --features code-intel-rust-ra | wc -l` new crates.
4. **Re-run cost on the current release.** Repeat the prototype on 0.0.370 (ripgrep and a 1,000+ file workspace): load, full index, peak RSS (`/usr/bin/time -l`), one-file-edit re-resolve time with a warm host. Confirm the under-30 s and under-1 GB ripgrep bar.
5. **Precision gate.** Fixed-seed 40 edge sample on each of two corpora, read each edge in source; gate is at most 1 wrong in 40, plus 100% of golden fixtures.
6. **Coverage under feature sets.** Resolved percentage with default vs all Cargo features (the issue saw 69% vs 95%); decide whether to default to all features when the RSS budget allows.
7. **Platforms.** Run on Linux x86_64 and Windows: path and `cargo metadata` behaviour, and sysroot discovery.

## Measuring the helper

`resolver-rust` landed as the opt-in resident helper, so the measurements above that concern cost are taken on it, not on an in-process build: `scripts/hardening/measure_ra_deep.sh <repo>` drives the helper over its real transport and reports, apart, the peak resident set while the first lookup loads the Cargo workspace (initial indexing) and the resident set the helper keeps once it has answered (what `[components.limits] memory_mb` and the 1 GB bar are about). Record the numbers here with the `ra_ap_*` release and the repository commit.
