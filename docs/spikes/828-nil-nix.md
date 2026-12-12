# Spike 828: nil as an embedded Nix resolver

Desk evaluation, no measurements. Sources: the GitHub repository page and crate listing and the crates.io API, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Repository | `oxalica/nil` |
| Licence | MIT and Apache-2.0, dual (README and sidebar) |
| Activity | 561 commits on `main`, 33 open issues, 6 open pull requests, packaged in nixpkgs; last-commit date, contributors and releases not visible on the page |
| Description | "An incremental analysis assistant for writing in Nix" |
| Workspace crates | `syntax`, `ide`, `nil`, `builtin`, `nix-interop`, `ssr`; the listing may be incomplete (a `def` crate, for example, was not shown) |
| crates.io | The registry's `nil` crate (0.15.0, `Noxmore/nil`, "Noxmore's Ixperimental Lutilities") is unrelated. nil is installed with `cargo install --git`; no publication was found |
| Library API | Not documented; the README covers installation and editor setup only |

## Fit with the engine rules

- **Publishability.** Not on crates.io, a git workspace. The decision rule requires a publishable form; one would need either the maintainer to publish `syntax` and `ide`, or a fork under another name. A fork is not recommended for a project we would then have to track.
- **Coverage.** Nix name resolution (`let`, `rec`, `with`, attribute sets, `import ./path`) is the fit the issue names. `with` is dynamic by nature and nil handles it by over-approximation, which affects the wrong-edge rate.
- **Data flow.** nil analyses a project through `import ./path` with a salsa database, a project stage instead of per-file facts.
- **Alternative.** A `module_nix.rs` that emits file edges for literal `import ./path` and `callPackage ./path` rows needs no engine and parallels `module_terraform.rs`.

## Risks

- Maintainer publication cannot be forced and the crate namespace is taken.
- The `nix-interop` crate suggests a run-time call to the Nix binary for some features; this was not confirmed.

## Recommendation

Do not adopt nil. Keep tree-sitter extraction for Nix and add `module_nix.rs` for `import ./path` file edges, as the decision rule says. If nil's `syntax` crate is later published, revisit.

## Not established

Precision, time, RSS, build delta, the `nix-interop` run-time behaviour and the crates' API were not measured or read.
