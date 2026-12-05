---
title: Analysis commands
description: "The CLI-only reports built on the index and git history: impact, cycles, dead code, change checks, test reach, contracts, migrations, hotspots, churn and co-change."
---

Besides the verb tools, basemind answers a set of analysis questions that have no MCP tool. Every
command below is **CLI only**: it runs as `basemind code <name>` or `basemind git <name>`, a daemon
answers it by name when one runs, and an MCP session lists it as an unknown tool. The reason is the
size of the agent surface: the 15 verb tools stay small and always loaded, and a script, a CI job or
an agent with a shell reaches these reports through the CLI. Add `--json` for the structured
response.

All of them are read-only and write nothing into the repository. Each one reads the index, so run
`basemind scan` first; a report from an index that is not ready says so (a `notice`) instead of
passing, and the CI gates below exit 1 in that case instead of judging nothing.

## Code analysis

| Command | Answers | Interface |
|---|---|---|
| `basemind code impact <target>` | Which files depend on a file, a symbol or a change, through the import graph. | CLI only |
| `basemind code cycles` | Which import cycles exist, or whether a new import would close one. | CLI only |
| `basemind code explain <target>` | One briefing on a symbol, a file or `path:line`. | CLI only |
| `basemind code context <task>` | The working set for a task under a token budget. | CLI only |
| `basemind code deadcode` | Unreachable files, unreferenced symbols and unresolved imports. | CLI only |
| `basemind code safe-delete <name>` | What deleting a symbol would break. | CLI only |
| `basemind code rename-plan <old> <new>` | The edit list of a rename. | CLI only |
| `basemind code signature-check <name> <signature>` | What a new signature would break. | CLI only |
| `basemind code tests <target>` | The test files that reach a file, a symbol or a change. | CLI only |
| `basemind code untested` | The symbols no test file reaches. | CLI only |
| `basemind code contracts` | gRPC services and message topics linked to their clients and consumers. | CLI only |
| `basemind code path <from> <to>` | The shortest call routes from one definition to another. | CLI only |
| `basemind code migration check` | The remaining uses of old forms a migration names. | CLI only |

### Impact and structure

`code impact` takes a file (`path` or `path:line`), a symbol (`--symbol`, pinned to one definition
with `--symbol-path` and `--symbol-line`), a change (`--diff <rev>` or `A..B`) or the uncommitted
changes (`--changed`). It walks importers up to `--depth` levels (default 1, at most 5) and buckets
each impacted file as `prod`, `config`, `test` or `external`. For a symbol it adds the callers, each
graded by how the call site resolved. `--fail-above <n>` exits 1 when more than `n` files are
impacted.

`code cycles` lists import cycles, smallest first, each with a chain that closes it. `--path` and
`--max-size` narrow the list, `--check <from> <to>` asks whether one new import would close a cycle,
and `--fail-on-cycle` exits 1 when a cycle is listed (a cycle among the modules of one Rust crate
fails only with `--strict`).

`code path <from> <to>` lists up to `--routes` shortest call routes over proven edges, each step
graded. When there is none, it names the calls where the chain dies.

### Understanding code

`code explain` answers in one call what takes a search, an outline and several reads: for a symbol, its
definition, body, callers, callees, importers and last commits; for a file, its outline, imports,
importers, calls, hotspot rank, history and owners. `--sections`, `--limit` and `--max-tokens` shape
it, and sections cut for the budget say which call continues each.

`code context` builds a working set for a task: the best search hits with their callers and callees,
bodies for the top ones, signatures and pointers for the rest, within `--token-budget` (default
6000). `--symbol` seeds it from one exact name; the search needs a build with the `code-search`
feature. See [Cargo features](/reference/cargo-features/).

### Checking a change before you make it

`code safe-delete`, `code rename-plan` and `code signature-check` report, for a symbol name, the
proven call sites in production code, tests and other roots. A site that only shares the name is
listed as unverified and never counted as breakage, and the verdict is never `safe`, `unchanged` or
`no_callers` while the index is stale or still building. Only calls are checked: a read of a
constant or a use of a type is not a call site, so the compiler remains the final check. The rename
plan is never applied.

### Tests and dead code

`code tests <target>` lists the test files that reach the target through imports and call sites,
nearest first, each with the grade of its weakest edge, its framework and a command that runs it.
`code untested` lists symbols of production files no test reaches, most imported first; reach is per
file, not per symbol. Which paths count as tests comes from `[scan] test_globs` and
`[scan.roles] test`; see [Configuration](/reference/configuration/).

`code deadcode` lists files no entry point reaches, symbols nothing else names and imports that
resolve to nothing, each with a confidence tier (`high`, `medium`, `low`) and a reason. Definitions
are judged by name for Rust, Go, Python, JavaScript, TypeScript, TSX and Java only; treat a finding
as a lower bound on use and confirm it with `basemind code refs`. `--tier` sets the lowest tier and
`--fail-on-dead-code` exits 1 for CI.

### Contracts and migrations

`code contracts` links each `rpc` of the indexed `.proto` files to the generated-stub clients that
call it, and message topics (literal names handed to Kafka-style and NATS-style calls) to their
producers and consumers. `--check` lists only the orphans and ambiguous matches and exits 1 when
there is one.

`code migration check` reads the rules of `.basemind/migrations/<name>.toml`, each naming old forms (a
`call`, `import`, `identifier` or `text` pattern), and reports the remaining uses per rule and file
and the share migrated across runs. `--fail-on-remaining` exits 1 for CI. Each run is recorded in
the workspace cache, never in the repository.

## Git analysis

| Command | Answers | Interface |
|---|---|---|
| `basemind git hotspots` | Where frequent change meets size. | CLI only |
| `basemind git churn` | Which files change most often. | CLI only |
| `basemind git cochange <path>` | Which files change in the same commits as one file. | CLI only |
| `basemind git symbol-diff <base>` | Which symbols two revisions add, remove, rename or change. | CLI only |
| `basemind git by-path <regex>` | Which commits touched a path matching a pattern. | CLI only |

The verb tools `git_log`, `git_blame` and `git_diff` are the MCP side of git history; see
[Git intelligence](/capabilities/git-intelligence/).

- **`git hotspots`** lists, per file, the commits and authors in the `--since` window (default
  `90d`), lines, symbols, the longest function and importers, for files with two or more of these in
  the top 10% of the files changed in the window. It reports raw numbers and no score. `--until` or
  `--rev` ends the window earlier.
- **`git churn`** ranks the top `--top-k` files (default 20) by commit count over the last `--window`
  commits (default 200), with `lines_changed` and line-weighted ownership. `--sort lines` ranks by
  lines changed.
- **`git cochange`** lists, for one file, the files that changed in the same commits, with `support`,
  `confidence`, `lift` and `last_seen` within `--since`. It measures co-change, not dependency: use
  `code impact` for the import graph.
- **`git symbol-diff <base> [--to <rev>]`** lists the symbols that were added, removed, renamed or
  changed (`signature_changed`, `body_changed`, `format_only`) with their line spans on each side, read
  from the blobs at the two revisions.
- **`git by-path <regex>`** lists commits, newest first, whose changed paths match the regex, within
  the last `--window` commits.

## Where to read more

- [Code navigation](/manual/code/) and [Git history](/manual/git/) in the manual describe every flag
  and field of these commands.
- [Reference resolution](/manual/resolution/) explains the grades (`same_file`, `imported`,
  `name_unique`, `name_only`, `path_match`) that the call-site reports use.
- [CLI reference](/reference/cli/) lists the whole command tree and the [exit codes](/manual/exit-codes/).
