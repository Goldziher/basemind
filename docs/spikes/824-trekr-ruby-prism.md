# Spike 824: trekr over ruby-prism as an embedded Ruby resolver

Desk evaluation, no measurements. Sources: the trekr repository page and the crates.io API, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| trekr | `dpep/trekr`, MIT, crate `trekr` 0.11.1 (updated 2026-11-24), 465 downloads, 1,257 commits |
| Shape | A CLI and LSP (`trekr --lsp`); Prism-parsed files go into a local store at `~/.local/share/trekr/trekr.db`; no library API is documented |
| Resolution | `--def` follows Ruby constant lookup (lexical scopes, ancestors, top level); method calls walk a receiver ladder (`self`, constants, typed locals, Sorbet signatures, Rails associations); references are `confirmed`, `possible` or `excluded`, with unresolvable receivers returned as ranked "residue" |
| Self-reported | Right definition ranks first 81% on discourse and 64% on mastodon against 51% for ruby-lsp; 98% of Rails constant references resolve; methodology in `docs/COMPARISON.md` (not read) |
| Needs at run time | The `rbs` gem of the app's Ruby for core signatures; git for large-repo caching |
| Stated gaps | `Class.new` and `Struct.new` bodies, `refine`, `class_eval` strings from other files, Slim, route helpers (residue only); a first index needs about twice the final store size in free disk |
| ruby-prism | 2.3.0 (2026-12-11), MIT, 32 versions, about 439k downloads, repository `ruby/prism`; default feature `vendored` builds the C parser through `ruby-prism-sys`; no MSRV declared |

## Fit with the engine rules

- **Publishability.** `trekr` is on crates.io but is a binary-oriented crate; whether the resolver is exposed as a library is not documented. `ruby-prism` is published and maintained by the Ruby core team.
- **Parser option.** The strongest reusable piece is `ruby-prism`: a vendored C parser needs a C compiler on every release target, which the issue's decision rule makes a gate (the prism build must work on each target). The C build is the part most likely to cost cross-compilation effort.
- **Own rules.** An in-house resolver on `ruby-prism` would mean writing constant lookup and a receiver ladder ourselves, a project well above the 500-line scale of the HCL spike. Rubydex (MIT, Shopify) is the source trekr borrowed semantics from and would be a second candidate; it was not evaluated.
- **Data flow.** Ruby constant resolution is whole-project (ancestors, autoloaded names), so it needs an index stage feeding the cross-file join; `module_ruby.rs` already produces the file edges.
- **Overlap.** scip-ruby (#816) is the Sorbet-based option.

## Risks

- The self-reported figure is rank-1 accuracy against ruby-lsp, not a wrong-edge rate; the gate is at most 1 wrong in 40.
- A Rails-heavy design (associations, Sorbet signatures) may over-fit the benchmark repositories.
- Local store and `rbs` dependency do not match basemind's cache model.

## Recommendation

Do not adopt trekr itself. Defer. If the Ruby gap becomes a priority, a measured spike should use `ruby-prism` directly with an in-house constant resolver, after confirming that the vendored C build works on every release target. Until then rely on scip-ruby (#816).

## Not established

Precision, time, peak RSS, build delta and binary growth were not measured; the repository's architecture and comparison documents were not read.
