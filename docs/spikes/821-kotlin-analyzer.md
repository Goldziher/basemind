# Spike 821: kotlin-analyzer as an embedded Kotlin resolver

Desk evaluation, no measurements. Sources: the GitHub repository page and its crate listing, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Repository | `bash-spbu/kotlin-analyzer` |
| Licence | Apache-2.0 (LICENSE file and repository sidebar) |
| Activity | 153 commits listed; last-commit date, contributor list and release list not visible on the page; 6 stars, 0 forks |
| Self-reported status | "stable"; README names ktor, nowinandroid, kotlinconf-app and eight private Spring Boot monorepos as tested |
| crates.io | No crate named `kotlin-analyzer` (the registry returns 404). The workspace has a `kotlin-analyzer` crate that is not published |
| Workspace crates | `base-db`, `classfile`, `debugger`, `hir-def`, `hir-ty`, `hir`, `ide`, `intern`, `jdwp`, `kotlin-analyzer`, `project-model`, `syntax`, `vfs` |
| Shape | A language server, CLI and MCP server in the style of rust-analyzer; no documented library API |
| Build model | Gradle (or Maven) runs once to export the project build model; Android needs the SDK (`ANDROID_HOME` or `sdk.dir`); Gradle 9.x with the Kotlin DSL is the tested toolchain |
| Untested per README | Kotlin/JS, Wasm, Native; JDK 8-17 and Kotlin 1.x; Bazel, Amper, plain `kotlinc`; Linux and Windows editor use |

## Fit with the engine rules

- **Publishability.** The engine crate cannot take git dependencies and the candidate is not on crates.io, so it fails the #797 consumption rule today.
- **Build step.** The documented path needs a Gradle or Maven export. The issue's decision rule requires no build step, so the analysis would have to run from source roots only. Whether `project-model` can be fed source roots without a classpath is not answerable from the README; it needs a source read.
- **Data flow.** If adopted it would sit behind `code-intel-kotlin` and feed `FileResolvedRefs` and the cross-file join like the other engines. The HIR layers (`hir-def`, `hir-ty`) suggest whole-project salsa state, which does not fit the per-file resolution cache without a project-level stage.
- **Weight.** A full rust-analyzer-style stack (`hir-ty`, `classfile`, debugger and JDWP crates) is large. Which crates a resolver-only dependency would need is unknown, and the debugger crates cannot be avoided if the workspace is consumed as one unit.
- **Overlap.** scip-java ingest (#814) already covers Kotlin when the user builds an index.

## Risks

- Young project with a single small audience (6 stars); API stability unknown.
- Gradle/Maven coupling contradicts the no-build default.
- Not publishable without the maintainers splitting out and releasing the analysis crates.

## Recommendation

Do not adopt now. Rely on scip-java (#814) for precise Kotlin. Revisit if the maintainers publish a library crate that analyses from source roots. A measured spike would be worth running only then, against the #797 gate (at most 1 wrong in 40 sampled edges).

## Not established

Precision, coverage, time, peak RSS, build delta and binary growth were not measured. Commit cadence, contributors and the crates' internal API were not read.
