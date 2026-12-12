# Spike 827: hcl-edit with our own Terraform reference rules

Desk evaluation, no measurements. Sources: the crates.io API and docs.rs for `hcl-edit` 0.10.1, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Crate | `hcl-edit` 0.10.1, updated 2026-12-04 |
| Repository | `martinohmann/hcl-rs` (workspace shared with `hcl-rs`) |
| Licence | `MIT OR Apache-2.0` (the issue says Apache-2.0; the registry shows the dual licence) |
| Adoption | About 4.95 million downloads, 2.93 million recent: the most widely used candidate of this batch |
| Purpose | "Parse and modify HCL while preserving comments and whitespace" |
| API surface | `parser`, `structure` (HCL body, blocks, attributes), `expr`, `template`, `visit` and `visit_mut` modules, a `Span` trait and `Spanned` wrapper that attach byte spans to nodes; feature flags are documented on docs.rs but were not read |
| Not read | Transitive dependencies, MSRV, parse error recovery |

## Fit with the engine rules

- **Publishability.** Published and stable; this is the only candidate in the batch that meets the crates.io rule without qualification.
- **What it replaces.** `hcl.tsg` (stack graphs, archived upstream, #799) binds references within one file, and `module_terraform.rs` plus the module-directory join (RESOLVE_EPOCH 11, #861) already bind across the files of a module directory. A new engine would replace the within-file part only; the cross-file join is already ours.
- **Rule set.** The reference grammar (`var.x`, `local.x`, `module.m.output`, `data.t.n.attr`, `type.name.attr`, `each`, `count`, `self`) would be our code, the issue estimates at about 500 lines: collect declarations from `structure::Block` labels, walk expressions with `visit`, and classify traversal roots. Spans give the byte ranges that the facts need.
- **Data flow.** The engine would produce per-file `FileResolvedRefs` and an `unbound` list for the existing join, with no stage change: the same shape as the Bash and Starlark rules.
- **Cache.** A new engine means a new stamp and a `RESOLVE_EPOCH` bump when it ships, not in this spike.

## Risks

- Error recovery: `hcl-edit` is a strict parser; a syntax error in a `.tf` file may return no tree, where tree-sitter still extracts partial symbols. The fallback to name matching must stay.
- Dynamic blocks, `for_each` iterators and splat expressions need rules the tsg already approximates; parity would take longer than the estimate.
- Terraform-specific semantics such as `for` scoping and `try()` are out of the parser's scope.

## Recommendation

Proceed to a measured spike: this is the one candidate with a clear path. Parse the same sample the #799 evaluation used, implement declarations plus the reference roots, and compare wrong edges per 40 sampled against `hcl.tsg`. Adopt behind `code-intel-terraform` only if it beats tsg with at most 1 wrong in 40 and error-recovery behaviour is acceptable. Pin the exact crate version at that point.

## Not established

Dependency weight, build delta, parse speed, error behaviour, and precision were not measured; the 500-line estimate comes from the issue.
