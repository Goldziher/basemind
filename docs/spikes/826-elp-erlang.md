# Spike 826: ELP as an embedded Erlang resolver

Desk evaluation, no measurements. Sources: the GitHub repository page and crate listing, the ELP documentation site and the crates.io API, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Repository | `WhatsApp/erlang-language-platform` |
| Licence | Dual Apache-2.0 and MIT (README) |
| Activity | 4,265 commits, 441 stars, 79 forks; last-commit date and releases not visible on the page |
| Description | "A scalable, fully incremental, IDE-first library for the semantic analysis of Erlang code"; ships an LSP server, a linter and refactoring API, and the eqWAlizer type checker |
| Workspace crates | `base_db`, `hir`, `hir_expanded`, `ide`, `ide_db`, `ide_assists`, `ide_completion`, `ide_ssr`, `project_model`, `syntax`, `types_db`, `erlang_service`, `eqwalizer`, `elp`, `elp_log`, `ast_grep`. The directory names are `ide` and `base_db`, not `elp_ide` and `elp_base_db` as the issue says; package names may differ from directory names and were not confirmed |
| crates.io | The registry's `elp` crate (2.0.0, 2017, `ereichert/elp`) is unrelated; no ELP crates were found published |
| SCIP/LSIF | The pages read did not mention SCIP, LSIF or Glean export; this does not prove absence |
| OTP | The pages read did not state a run-time requirement. The `erlang_service` crate name indicates a bridge to a running Erlang/OTP service for parts of the analysis (macro expansion, parse transforms), consistent with the issue |

## Fit with the engine rules

- **Publishability.** Not on crates.io, a git workspace; the engine crate cannot take git dependencies. This alone fails the decision rule.
- **OTP-free subset.** The rule allows only the OTP-free subset. Separating it from `erlang_service` means feeding the analysis a project model without calling the service, which needs a source read of `base_db` and `project_model`; it is plausibly invasive.
- **Weight.** A full IDE stack (`hir`, `ide_*`, `eqwalizer`) with salsa-like incremental databases is the heaviest candidate in this batch.
- **Data flow.** Whole-project database; per-file `FileResolvedRefs` would need a project stage.

## Risks

- The upstream targets Meta's internal build and monorepo conventions; its internal crate APIs carry no stability promise.
- Requiring an Erlang/OTP installation conflicts with single-binary distribution.

## Recommendation

Do not adopt. Keep tree-sitter extraction for Erlang. As a cheap follow-up, check whether the `elp` CLI offers an index export that basemind could ingest in the style of the SCIP ingest (#813, #814, #816); the pages read do not confirm one. A `module_erlang.rs` for `-include` and `-include_lib` file edges would give file edges without any engine.

## Not established

Run-time OTP need, the existence of an export, crate package names, build cost, precision and RSS were not measured or confirmed.
