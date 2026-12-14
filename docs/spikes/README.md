# Evaluation spikes: embedded resolver engines

These are desk evaluations. They are built from the public repository pages, crates.io and docs.rs, read on 2026-12-12. Nothing was built or run: there are no timings, memory figures, precision samples, binary sizes or dependency trees here. Every spike lists what it did not establish; the measured work in each issue's method section is still to be done before any adoption.

Each spike belongs to the parent tracking issue #797. The gate in #797 is at most 1 wrong edge in 40 sampled, no build step for a default engine, and consumption from crates.io (the engine crate takes no git dependencies). The resolution grades the engines feed are described in [`docs/manual/resolution.md`](../manual/resolution.md).

| Issue | Candidate | Language | Published on crates.io | Recommendation |
|---|---|---|---|---|
| [821](821-kotlin-analyzer.md) | kotlin-analyzer | Kotlin | No | Do not adopt; rely on scip-java (#814) |
| [822](822-java-analyzer.md) | java-analyzer | Java | No (the registry name is another project) | Do not adopt; fix `java.tsg` (#799), rely on scip-java |
| [823](823-cpp-ls.md) | cpp_ls crates | C, C++ | Yes | Run a measured spike; scip-clang (#813) stays the precise path |
| [824](824-trekr-ruby-prism.md) | trekr, ruby-prism | Ruby | Yes (trekr is binary-oriented) | Defer; rely on scip-ruby (#816) |
| [825](825-oak-r.md) | oak, arity | R | oak no; arity yes | Do not adopt; keep tree-sitter |
| [826](826-elp-erlang.md) | ELP | Erlang | No | Do not adopt; consider include file edges |
| [827](827-hcl-edit.md) | hcl-edit | Terraform, HCL | Yes | Run a measured spike against `hcl.tsg` |
| [828](828-nil-nix.md) | nil | Nix | No | Do not adopt; add `module_nix.rs` file edges |

Facts the pages did not show (last-commit dates, contributor counts, dependency lists) are marked as not established rather than guessed.

## Additions

| Issue | Page | Recommendation |
|---|---|---|
| [842](842-rust-analyzer-deep-mode.md) | rust-analyzer `ra_ap_*` deep mode | Adopt behind a feature, helper-binary packaging first |
| [799](799-stack-graphs-archived-plan.md) | stack-graphs archived upstream | Adopt maintain-only policy; defer fork removal |
| [859](859-ruleset-vs-engine-plan.md) | ruleset-versus-engine plan | Adopt with changes: measured gate over score |

## Repository facts read on 2026-12-14

| Repository | Last push | Licence | Stars |
|---|---|---|---|
| `bash-spbu/kotlin-analyzer` | 2026-12-03 | Apache-2.0 | 6 |
| `l0ng-ai/java-analyzer` | 2026-12-13 | none detected by GitHub | 69 |
| `CppCXY/cpp_ls` | 2026-12-14 | MIT | 9 |
| `jolars/arity` | 2026-12-14 | MIT | not read |
| `WhatsApp/erlang-language-platform` | 2026-12-13 | Apache-2.0 | 441 |
| `martinohmann/hcl-rs` | 2026-12-08 | Apache-2.0 | not read |
| `oxalica/nil` | 2026-07-26 | Apache-2.0 | 1,939 |

All seven are active within two weeks except `nil` (about five months). `java-analyzer` has no detected licence, which blocks adoption on its own. crates.io: `hcl-edit` 0.10.1 (5.0M downloads), `arity` 0.32.0 (727 downloads).
