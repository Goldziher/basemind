# Spike 825: the oak crates (or arity) as an embedded R resolver

Desk evaluation, no measurements. Sources: the GitHub repository pages and the crates.io API, read on 2026-12-12.

## Facts

| Item | oak (posit-dev/ark) | arity (jolars/arity) |
|---|---|---|
| Licence | MIT (repository) | MIT |
| Location | The `ark` workspace has `oak_semantic`, `oak_ide`, `oak_db`, `oak_scan`, `oak_index_vec`, `oak_core` and others. No `air_r_parser` directory is in this workspace, so that parser comes from another repository | Crates `arity` (CLI), `arity-parser`, `arity-formatter` |
| crates.io | `oak_semantic` returns 404: unpublished | `arity` 0.32.0 (2026-11-25), 726 downloads; `arity-parser` and `arity-formatter` are published for reuse |
| Activity | Ark has 5,101 commits, 71 open issues | 1,491 commits, 49 stars, distributed on CRAN, crates.io, npm, PyPI, Homebrew |
| Shape | Language-server internals of an R kernel (`ark` is a Jupyter kernel that also serves LSP and DAP); part of the analysis uses an R process (`oak_r_process`, `harp`, `libr`) | A language server, formatter and linter modelled on rust-analyzer (salsa, rowan); go to definition, references, rename, symbols and call hierarchy are listed |
| Library API | None documented | Only the parser and formatter are documented as embeddable; the language server and linter as libraries are not documented |

## Fit with the engine rules

- **Publishability.** The decision rule needs a crates.io candidate. oak is out until it publishes. arity qualifies only for its parser; the resolver crates are not documented as libraries and are not described as published separately.
- **Run-time R.** oak's workspace shows an R-process bridge; the OTP-like "needs the language runtime" question applies. Whether `oak_semantic` is pure is unknown without reading the source.
- **What arity's parser gives.** `arity-parser` offers a lossless CST, which could underpin an in-house R scope resolver, but the engine already has a tree-sitter R grammar, so the parser alone adds weight without capability.
- **Data flow.** R name resolution relies on `library()`, `source()` and package namespaces; a cross-file stage would be needed beyond the per-file cache.

## Risks

- oak is version 0.1.0 by the issue's account and sits inside a kernel workspace, so extraction costs are high.
- arity's resolver quality and its coupling to its own salsa database are unread.
- R's dynamic evaluation (`eval`, non-standard evaluation, `with`) bounds what any static edge can prove.

## Recommendation

Do not adopt either. Keep tree-sitter extraction for R and revisit when oak publishes. If an earlier answer is wanted, run a short source read of `arity`'s analysis crate boundaries to decide whether it can be consumed without the CLI; no code change is warranted before that.

## Not established

Precision against the 1-in-40 gate, time, RSS, build delta, and the dependency trees of both candidates were not measured. Source files of both were not read.
