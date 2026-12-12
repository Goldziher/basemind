# Spike 822: java-analyzer as an embedded Java resolver

Desk evaluation, no measurements. Sources: the GitHub repository page and crates.io, read on 2026-12-12.

## Facts

| Item | Finding |
|---|---|
| Repository | `l0ng-ai/java-analyzer` |
| Licence | Workspace declares `MIT OR Apache-2.0`; the VS Code extension is MIT |
| Activity | 594 commits on `main`; dates, contributors and release version not visible on the page |
| Shape | A language server binary (plus `java-analyzer dap` debugger) that "reimplements the front half of a Java compiler": parsing, name resolution, type inference, flow analysis. No library API is documented |
| JDK | README: "A JDK must be installed"; JDK and dependency files are read as data; Maven or Gradle can be invoked to resolve dependencies. Source levels 8 to 25 |
| crates.io | The registry has a crate named `java-analyzer` (0.1.0, 2024-07-04, no repository), which predates this project and is unrelated to it. The project itself is installed with `cargo install --git` |
| Self-reported | 1.2 ms p95 completion on the JDK benchmark, zero errors across 5.15 million lines, 97% of javac-reported errors detected, 0.42 s (spring-petclinic) to 1.73 s (resilience4j) project checks on an 8-core Linux machine; methodology is in `docs/measurements.md`, which was not read |

## Fit with the engine rules

- **Publishability.** Not on crates.io under its own name, so it cannot be an engine dependency. The decision rule requires crates.io consumption.
- **JDK at run time.** The decision rule requires no JDK at run time. The README states a JDK must be installed, so the default shape fails that criterion unless a stub-only mode exists, which the page does not mention.
- **Shape.** A compiler-front-end design resolves whole projects with a shared symbol table. That would need a project stage, not the per-file `FileResolvedRefs` cache.
- **Overlap.** The cheaper first step is fixing the `java.tsg` degradations (#799); scip-java (#814) is the build-backed option. caffeine-ls is excluded for GPL-3.0.

## Risks

- About three weeks old (per the issue); the claims are self-reported and cover compile-error detection, not reference-edge precision.
- Licence is permissive and compatible, but a NOTICE or third-party file was not checked.
- A JDK dependency at run time conflicts with basemind's single-binary distribution.

## Recommendation

Do not adopt now. Improve `java.tsg` (#799) and rely on scip-java (#814). Reopen only if a crates.io release with a JDK-free source mode appears; the 58/60 precision gate on the jsoup, gson, jackson-core and commons-lang samples would then apply.

## Not established

Precision on the 60-edge samples, time and peak RSS on a 5k-file project, build delta, and whether a no-JDK mode exists were not measured or read.
