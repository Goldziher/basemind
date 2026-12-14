# Spike 799: stack-graphs archived upstream, maintain-only plan

Desk evaluation of the plan in the issue; registry and repository facts read on 2026-12-14. No build or run.

## Facts

| Item | Finding |
|---|---|
| `github/stack-graphs` | Archived; last push 2025-09-09; README states "no longer supported or updated by GitHub"; Apache-2.0 |
| crates.io | `stack-graphs` 0.14.1 and `tree-sitter-stack-graphs` 0.10.0, both last published 2024-12-13; 409k and 50k downloads |
| `tree-sitter/tree-sitter-graph` | Not archived on GitHub, but its last push is 2024-12-11 and `tree-sitter-graph` 0.12.0 (2024-12-11, 569k downloads) is the last release. Effectively dormant |
| In-repo | Forks under `crates/stack-graphs`, `crates/tree-sitter-stack-graphs`, `crates/tree-sitter-graph`, `crates/lsp-positions`; eight `.tsg` rulesets (bash, csharp, go, hcl, java, proto, python, starlark) |
| Measured weaknesses (from the issue) | Python memory 0.47-3.8 GB vs ty 60-254 MB; about 40% of tsg-only Python edges wrong in a sampled set; Java degraded on 60 of 139 files of a JSON library; Proto cross-file 0/96 |

## Assessment of the plan

The plan has five rules: keep the forks working, no new rulesets, replace per language when a measured engine passes the #797 gate, shrink the surface as languages leave, and keep the `ImportEdge`/`ExportEdge` contract into `xfile.rs`.

- **The maintenance position is sound.** Upstream will not move, so the forks are the only path. Vendoring is already done; the cost is owning the stitcher, DSL and rulesets.
- **Dependency risk is the tree-sitter ABI.** Grammar bumps in `tree-sitter-language-pack` can break the DSL. The fixture suite (`stackgraph_fixture_tests.rs`) must run on every pack upgrade; that is a CI rule, not a measurement.
- **Bash has no replacement,** so one ruleset can keep four crates alive. Moving Bash to tree-sitter `locals` is a defensible end state but needs a measured comparison on a shell corpus.
- **Superseded in part by #859.** The "no new rulesets" rule is replaced by a scored gate there. This page treats #799 as the policy record and #859 as the work ranking.
- **The replacement table depends on spikes.** Of its rows, Python (ty), Proto and Starlark have concrete crates; Java rests on #822, whose desk evaluation recommended against adoption, so Java stays on tsg or scip-java. Go and C# depend on opt-in SCIP ingest.

## Verdict: adopt (as policy), with the final deletion deferred

Adopt maintain-only now: document provenance and policy, add the CI check that flags new `.tsg` files (or applies the #859 gate), keep the replacement table current, remove a ruleset only after a replacement passes the gate on the same corpus. Defer deleting the forks until no ruleset is left; given Java, Go, C#, HCL and Bash, that is not near.

## Could not be measured here, and the measurement to run

1. **Fork delta from upstream.** `git diff --stat` between each fork and the last upstream tag (`stack-graphs` v0.14.1 etc.) to show how much divergence the project already owns.
2. **Footprint of the stack feature.** Clean release build with and without `code-intel-stack`: wall time, binary size delta (`size` / `ls -l`), crate count from `cargo tree`. This is the gain from eventual removal.
3. **Per-ruleset sweep.** The #837 harness over a public corpus per language: failure rate, degraded-file rate, peak RSS. Several rulesets (go, csharp, hcl, starlark, bash) have never been swept.
4. **ABI canary.** Run the tsg fixture suite against the next `tree-sitter-language-pack` release candidate and record failures.
5. **Bash alternative.** Compare tsg and `locals` on a shell corpus with a 40-edge fixed-seed precision sample.
