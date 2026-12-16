# Spike 823: the cpp_ls crates as an embedded C/C++ resolver

Desk evaluation; the measurement harness is described under "Measured run". Sources: the GitHub repository page and the crates.io API, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Repository | `CppCXY/cpp_ls` |
| Licence | MIT |
| crates.io | `cpp_ls` 0.6.1, published 2026-12-11, 9 versions, none yanked, 90 downloads; five workspace crates are published |
| Activity | 2,451 commits, 8 stars, 1 fork, no GitHub releases listed; README cites 3,400+ tests |
| Crates | `cpp_parser` (lossless rowan CST with error recovery), `cpp_toolchain` (build description, compiler discovery, include resolution, preprocessor), `cpp_code_analysis` (index, scopes, type inference, completion, modules, diagnostics), `cpp_ls` (LSP server), `cpp_formatter`, `cpp_check` (`publish = false`) |
| Parser | Its own; not Clang or libclang |
| Build input | Works with `.cppls.toml`, a compilation database, or neither; a database gives exact flags when present |
| Stated gaps | Compiler-exact overload resolution and heavy template metaprogramming are not fully supported; only the first workspace folder is analysed; it queries the project's compiler for the standard library headers rather than shipping them |
| Library API | Not documented as stable |

## Fit with the engine rules

- **Publishability.** Unlike most candidates, the analysis crates are on crates.io, so the consumption rule is met in principle. Exact pinning of a 0.x crate that releases several times a week is the maintenance cost.
- **No-build default.** Operating without `compile_commands.json` matches the goal; precision without include paths and macros is the open question. Include resolution queries the system compiler, which is a run-time dependency on an installed toolchain.
- **Data flow.** `cpp_code_analysis` builds a project index with preprocessing across includes. Per-file `FileResolvedRefs` would need either an in-process project index (a stage, like the cross-file join) or per-file analysis that forgoes header context.
- **Weight.** Four or five crates (parser, preprocessor, analysis, rowan, salsa-like or index dependencies); their transitive tree was not inspected.
- **Overlap.** scip-clang (#813) is the precise path and needs `compile_commands.json`.

## Risks

- One author, active since 2025-05, pilot stage; API churn on every release.
- Heavy macros and templates are named gaps; the decision rule only requires C and template-free C++.
- Risk of the engine resolving a header-dependent name wrongly when headers are missing, so a wrong edge replaces an honest name match.

## Recommendation

The best candidate of the batch for a measured spike, because the crates are published and need no build. Run the measured spike (one Rust-only and one C project, 40-edge samples) before any adoption. Until then, keep scip-clang (#813) as the precise path. Adoption, if any, must degrade to name matches for files whose includes cannot be resolved.

## Measured run

The harness is opt-in and outside every Cargo feature and workspace member, so it changes no `Cargo.lock`. It drives the published `cpp_ls` 0.6.1 binary (which embeds `cpp_parser`, `cpp_toolchain` and `cpp_code_analysis`) over LSP stdio instead of linking the 0.x library API, which the evaluation notes is not stable. That measures the engine plus a thin protocol layer; if the gates pass, a follow-up embeds the crates directly.

```bash
cargo install cpp_ls --version =0.6.1 --locked
cargo build --release                      # optional: the basemind binary for the in-core baseline
scripts/hardening/measure_cpp_spike.sh /path/to/corpus /tmp/cpp-spike-out
scripts/hardening/cpp_ls_spike.py grade --sample /tmp/cpp-spike-out/sample.md   # after filling the grade column
```

The corpus defaults to `/tmp/tsg-corpora/cpp`; a `compile_commands.json` at its root is used by the server. Run it once on a C corpus and once on template-free C++ (the decision rule's scope). Environment: `CPP_LS_BIN`, `BASEMIND_BIN`, `CPP_SPIKE_MAX_FILES` (default 300 seeded files; 0 for all), `CPP_SPIKE_SEED`.

What it does: it opens the project, waits until no progress token is open and the server has been quiet for 5 s (index time), then asks `textDocument/definition` for every identifier use in the sampled files (comments, strings, `#include` lines and keywords are skipped). Answers that land in another project file are the cross-file edges. It prints index time, query time, peak RSS of the server process (sampled every 100 ms through `common.sample_pid`) and the cross-file edge count, and writes `edges.tsv`, a seeded 60-edge `sample.md` for grading, and `summary.json`. `baseline` scans the same seeded file sample with the in-core tree-sitter and stack-graph C/C++ resolution and collects its non-`name_only` cross-file edges; `compare` reports both counts and their overlap keyed on use file, use line, name and definition file. The counts are not a precision comparison: grade the `only_*` sides by hand.

### Decision gates

| Gate | Pass |
|---|---|
| Peak RSS | at most 1 GiB (1024 MiB) of server resident set on the corpus |
| Precision | at least 95% of the 60-edge sample graded `ok` (57 of 60) |
| Degradation | a file whose includes cannot be resolved yields no edge rather than a wrong one (look for header-dependent names in the sample) |

Report index time, query time and the edge counts next to the verdicts. A failed gate closes the spike with the numbers; a pass opens an adoption issue for an embedded integration with exact version pinning.

## Not established

Precision, time, peak RSS, build delta, transitive dependency tree and API shape of `cpp_code_analysis` were not measured or read.
