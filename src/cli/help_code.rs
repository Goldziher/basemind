//! Long help (`--help`, after the options) of the `basemind code` and `basemind git` commands.
//!
//! Each text has the same four parts: `When to use:`, `Returns:`, an `Example:` command line and
//! `Next:`. `tests/cli_parity/help.rs` walks the command tree and fails on a command without them
//! or on an example or a quoted command the CLI does not accept. `-h` stays the one-line summary.

/// `basemind code outline`.
pub const CODE_OUTLINE: &str = "\
When to use: before opening a file, to learn what it defines and where.

Returns: the file's symbols (kind, name, signature, 1-based `line` / `end_line`) and its imports.
A Markdown, config or data file is a document: the answer says so and points at document search.

Example:
  basemind code outline src/main.rs

Next: `basemind code read <path> --symbol <name>` for one body.";

/// `basemind code symbols`.
pub const CODE_SYMBOLS: &str = "\
When to use: you know a name and need its definition, without grepping.

Returns: matching definitions with path, line span, kind and signature, the exact name first,
then prefix and substring matches; `--fuzzy` adds subsequence matches last.

Example:
  basemind code symbols open_store --kind function

Next: `basemind code read <path> --symbol <name>` for the body, `basemind code refs <name>` for
its call sites.";

/// `basemind code read`.
pub const CODE_READ: &str = "\
When to use: you need one symbol's source or a line span, not the whole file.

Returns: the body of `--symbol` (add `--line` or `--kind` when several definitions share the
name), or the lines `--line`..`--end-line`. A body over 128 KiB is cut at a line end and flagged
`truncated`; `stale` means the file changed since the scan and was read as it is now.

Example:
  basemind code read src/main.rs --symbol main

Next: `basemind code refs <name>` for its call sites, `basemind git blame <path> --symbol <name>`
for who changed it.";

/// `basemind code grep`.
pub const CODE_GREP: &str = "\
When to use: you are looking for exact text: an identifier, a string literal, an error message.

Returns: each hit as `<line>: <text>` under its `# <path>` and enclosing `## <symbol>` headers.
The pattern is literal unless `--regex`; `--path` is a substring of the path, never a glob;
`--context N` (0-10) adds the lines around each hit.

Example:
  basemind code grep \"cache_root(\" --path src/

Next: `basemind code read <path> --line <n>` around a hit.";

/// `basemind code search`.
pub const CODE_SEARCH: &str = "\
When to use: you know what the code does but not what it is called.

Returns: pointers (path, line span, symbol), not bodies, ranked by meaning and by words, and the
lanes that ran. Needs a build with the `code-search` feature.

`--near-path` with `--near-symbol` or `--near-line` moves hits in the target's file five rank
positions up and hits in the files importing it two, and each boosted hit says why in `evidence`.
`--snippet-lines <n>` (clamped to 40) adds that many source lines to a hit, charged to
`--max-tokens`; a file edited since the scan gets none. Both are CLI and engine only: the MCP tool
is at its schema byte ceiling.

Example:
  basemind code search \"retry with backoff\"

Next: `basemind code read <path> --line <n> --end-line <m>` for a hit.";

/// `basemind code refs`.
pub const CODE_REFS: &str = "\
When to use: you need the call sites, implementations or importers of a name, or a file's
importers and the import cycles.

Returns: rows matching the whole identifier (`--match substring` widens it), each call site with
its `resolution` grade. `--relation importers --path <file>` walks the file import graph and
`--relation cycles` lists import cycles; neither takes a name.

Example:
  basemind code refs open_store

Next: `basemind code read <path> --line <n>` for a site, `basemind manual resolution` for the
grades.";

/// `basemind code callers`.
pub const CODE_CALLERS: &str = "\
When to use: several definitions share a name and you want the callers of the one in a file.

Returns: the call sites of that definition with their resolution grades, the same rows as
`code refs <name> --path <path>`.

Example:
  basemind code callers src/store.rs open

Next: `basemind code explain <path>:<line>` for a briefing on a caller.";

/// `basemind code implementations`.
pub const CODE_IMPLEMENTATIONS: &str = "\
When to use: you need the types that implement a trait, interface or base class.

Returns: each implementing type with its path and line, the same rows as
`code refs <name> --relation implementations`.

Only a unique definition's language family is applied without a pin; a name with
several definitions is answered across every family. Add `--path <file>` (and
`--line` when several definitions there share the name) to
`code refs --relation implementations` to scope the rows to one definition's family.

Example:
  basemind code implementations Drawable

Next: `basemind code outline <path>` on an implementing file.";

/// `basemind code dependents`.
pub const CODE_DEPENDENTS: &str = "\
When to use: you need the files that import a module by its import name.

Returns: the importing files, the same rows as `code refs <module> --relation importers`.

Example:
  basemind code dependents tokio::sync

Next: `basemind code impact <path>` for everything that depends on a file, transitively.";

/// `basemind code definition`.
pub const CODE_DEFINITION: &str = "\
When to use: you are at a reference and need the definition it binds to (go to definition).

Returns: the definition's path and line span; `--column` picks the occurrence when the name appears
more than once on the line.

Example:
  basemind code definition src/main.rs 42 open

Next: `basemind code read <path> --symbol <name>` on the definition.";

/// `basemind code find`.
pub const CODE_FIND: &str = "\
When to use: you know part of a file's name or path but not where it lives.

Returns: matching paths, code and documents alike, a query with one typo included. With no query
it lists indexed files; `--min-lines` lists code files of at least that many lines, largest first.
`--indexed true|false|any` picks files whose contents are indexed, list-only files
(lockfiles, archives), or both.

Example:
  basemind code find readme

Next: `basemind code outline <path>` on a code file.";

/// `basemind code files`.
pub const CODE_FILES: &str = "\
When to use: you want the indexed files under a directory or of one language.

Returns: the indexed paths, the same rows as `code find` with no query.

Example:
  basemind code files --path src/mcp/

Next: `basemind code outline <path>` on a file.";

/// `basemind code chunk`.
pub const CODE_CHUNK: &str = "\
When to use: you have a `code search` hit and want the indexed chunk it ranked, not the file.

Returns: the chunk's text. With neither `--chunk-id` nor `--byte-start`, a file with one chunk
prints it and a file with several lists their ids.

Example:
  basemind code chunk src/store.rs --byte-start 0

Next: `basemind code read <path> --line <n>` for the surrounding lines.";

/// `basemind code impact`.
pub const CODE_IMPACT: &str = "\
When to use: before changing a file, a symbol or a branch, to see what depends on it.

Returns: the files that import the target, transitively up to `--depth` levels (default 1, at most
5), each with its depth and whether it sits in an import cycle. The target is a file, a symbol
(`--symbol`), a change (`--diff <rev>`, `--diff A..B`) or the uncommitted changes (`--changed`).
Each impacted file is bucketed prod, config, test or external with counts, and `order` says what to
change first. With `--diff A..B --symbols`, each changed symbol carries the callers, importers and
tests of the index its revision holds. `--fail-above <n>` exits 1 when more than `n` files are
impacted.

Example:
  basemind code impact src/store.rs --depth 2

Next: `basemind code explain <path>` on a dependent file.";

/// `basemind code cycles`.
pub const CODE_CYCLES: &str = "\
When to use: auditing the import graph, or checking that a new import would not close a cycle.

Returns: import cycles, smallest first, each with an import chain that closes it; with
`--check <from> <to>`, whether `from` importing `to` would close one, and the chain it would close.

Example:
  basemind code cycles --path src/engine/

Next: `basemind code explain <path>` on a file in a cycle.";

/// `basemind code explain`.
pub const CODE_EXPLAIN: &str = "\
When to use: you need to understand one symbol or file in a single call.

Returns: for a symbol, its definition, doc, body (60 lines or fewer), callers, callees, importers
and last commits; for a file, its outline, imports, importers, calls in and out, hotspot rank,
last commits and owners. The answer stays within `--max-tokens` (default 6000) and lists the
sections it cut with the call that continues each.

Example:
  basemind code explain src/store.rs

Next: `basemind code read <path> --symbol <name>` for a body the briefing left out.";

/// `basemind code safe-delete`.
pub const CODE_SAFE_DELETE: &str = "\
When to use: before deleting a function, type or constant, to learn what the deletion breaks.

Returns: a verdict (`safe`, `unsafe`, `unverified`), the definitions, and the proven call sites in
production code, in tests and in code from other roots. A site that only shares the name is listed
as `unverified` and is not counted as breakage. The verdict is never `safe` while the index is
stale or still building, the resolve pass is unfinished or the call-site list was cut short.
Only calls are checked: a read of a constant or a use of a type is not a call site, so it is not
listed and does not make the verdict `unsafe`; the compiler reports such leftovers at build time.
Writes nothing.

Example:
  basemind code safe-delete parse_config

Next: `basemind code refs <name>` to read the call sites.";

/// `basemind code rename-plan`.
pub const CODE_RENAME_PLAN: &str = "\
When to use: before renaming a function, type or constant, to get the edit list.

Returns: the edits (every definition and every proven call site, by path and line), the sites that
only share the name (`unverified`, to check by hand), definitions of the new name already in a file
the rename touches (`collisions`), and `complete`, which is false while the index is stale or
building, the list was cut short, or a call is reached through an import (the import declaration is
not an edit; update it by hand). Only calls are listed: a read of a constant or a use of a type is
not, and the compiler reports such leftovers at build time. The plan is never applied.

Example:
  basemind code rename-plan parse_config load_config

Next: apply the edits, then `basemind code refs <old-name>` to confirm nothing is left.";

/// `basemind code signature-check`.
pub const CODE_SIGNATURE_CHECK: &str = "\
When to use: before changing a function's parameters or return type, to learn which callers break.

Returns: a verdict (`unchanged`, `breaking`, `no_callers`, `unverified`), each definition with its
indexed signature and whether it differs from the new one (whitespace aside), and the proven call
sites in production code, in tests and in code from other roots. A site that only shares the name is
listed as `unverified` and is not counted as breakage. The verdict is never `unchanged` or
`no_callers` while the index is stale or still building, the resolve pass is unfinished, the
call-site list was cut short or a definition has no indexed signature. The comparison is textual: a
differing signature is treated as breaking for every proven caller, and implementors of a trait or
interface method are not listed. Writes nothing.

Example:
  basemind code signature-check parse_config \"fn parse_config(path: &Path, strict: bool)\"

Next: `basemind code refs <name>` to read the call sites.";

/// `basemind code context`.
pub const CODE_CONTEXT: &str = "\
When to use: starting a task and you want the code to read in one call instead of a search, an
outline and several reads.

Returns: the best search hits for the task (seeds) with the callers of the top seeds, graded by how
the call site resolved, and the definitions their bodies call. The top seeds carry their source,
the next tier and the callers their declaration line, the rest a pointer; the whole pack stays
within `--token-budget` (default 6000). `budgeted`, `truncated_reason` and `omitted` say what the
budget cost; `notice` is set, and no `etag` given, while the index is not settled. `--estimate`
sizes the seeds without reading source and leaves their callers and callees out;
`--if-none-match <etag>` answers `unchanged` when the pack is the one you hold. `--symbol <name>`
seeds the pack with the definitions of that exact name and skips the search. The search needs a
build with the `code-search` feature.

Example:
  basemind code context \"retry a failed upload with backoff\" --token-budget 4000
  basemind code context --symbol load_config

Next: `basemind code explain <path>:<line>` on one item of the pack.";

/// `basemind code path`.
pub const CODE_PATH: &str = "\
When to use: you need to know how one function reaches another, or why it does not.

Returns: up to `--routes` (default 3) shortest call routes, each step with the grade of the edge
into it (`same_file` or `imported`; only proven edges are followed). When there is none, the
unfollowed calls where the chain dies, those that would link the two sides first, each a
`name_only` binding, `dynamic_dispatch` on an unbound receiver or an `external` symbol; a bound
the search hit is named in `truncated_reason`.

Example:
  basemind code path main::run store::open --max-depth 8

Next: `basemind code refs <name>` on a boundary call to see its call sites.";

/// `basemind code deadcode`.
pub const CODE_DEADCODE: &str = "\
When to use: looking for files, definitions or imports nothing uses, before deleting them.

Returns: files no entry point reaches, symbols nothing else names and imports that resolve to
nothing, each with a confidence tier (`high`, `medium`, `low`) and its reason, plus coverage per
language. A finding is a lower bound on use: definitions are judged by name, for Rust, Go, Python,
JavaScript, TypeScript, TSX and Java only, and `symbols_not_judged` lists the indexed languages
left out. `--fail-on-dead-code` exits 1 for CI.

Example:
  basemind code deadcode --tier high

Next: `basemind code refs <name>` to confirm a finding before deleting it.";

/// `basemind code tests`.
pub const CODE_TESTS: &str = "\
When to use: you changed a file or symbol and need the tests to run, or want to know which tests
cover it.

Returns: the test files that reach the target through imports and call sites, nearest first. Each
carries its route (`import` or `call`), the grade of the weakest edge on it (`imported`,
`same_file`, `path_match`, `name_only`; only the first two are proven), its framework and a
command that runs it; `run` lists the distinct commands. The walk goes five levels unless
`--depth` says less. `--changed` and `--diff` take the files a change touches.

Example:
  basemind code tests src/store.rs

Next: `basemind code untested` for the symbols no test reaches.";

/// `basemind code untested`.
pub const CODE_UNTESTED: &str = "\
When to use: finding where tests are missing, or what to cover first.

Returns: the symbols of production files no test file reaches through the import graph, the most
imported first (`fan_in` is the number of files importing the symbol's file), with counts of tested
and untested files. Reach is per file, not per symbol.

Example:
  basemind code untested --path src/engine --limit 20

Next: `basemind code tests <path>` on a file to see what already reaches it.";

/// `basemind code contracts`.
pub const CODE_CONTRACTS: &str = "\
When to use: finding which client calls reach a gRPC service, which `rpc` has no caller, and which
generated-stub client has no service in the repository, and which message topic has a producer but
no consumer or the reverse.

Returns: each `rpc` of the indexed `.proto` files as `grpc::pkg.Svc/Method` with the client calls
that reach it, the `rpc`s no call reaches (with the files that build a stub of the service), the
stub clients whose service no `.proto` file declares, and calls that match more than one contract
(listed with every candidate, none picked). Message topics are linked as `topic::<name>` from literal
names handed to Kafka-style and NATS-style send, publish and subscribe calls: `topic_links`,
`orphan_topic_producers`, `orphan_topic_consumers` and `ambiguous_topics` (wildcard subscriptions);
names that are not plain literals are skipped and counted in `counts.dynamic_topics`. `--check`
leaves the matched links out and exits 1 when anything else is listed, for CI.

Example:
  basemind code contracts --check

Next: `basemind code read <path> --line <n>` on the evidence of a finding.";

/// `basemind code migration check`.
pub const CODE_MIGRATION_CHECK: &str = "\
When to use: tracking a migration away from old calls, imports or identifiers.

Returns: per rule of `.basemind/migrations/<name>.toml` and per file, the remaining uses of the
old forms, the share migrated and the progress across runs. `--fail-on-remaining` exits 1 for CI.

Example:
  basemind code migration check

Next: `basemind code read <path> --line <n>` on a remaining use.";

/// `basemind git log`.
pub const GIT_LOG: &str = "\
When to use: you need history: recent commits, a path's commits, a message or author search, a
symbol's history, or one commit in full.

Returns: commits (sha, date, author, subject) newest first; `--rev` gives one commit with its full
message and changed files. A symbol's or a directory's history pages by window: follow
`next_cursor` until it is absent.

Example:
  basemind git log --path src/store.rs --symbol open

Next: `basemind git diff <path> --from <rev>` for what a commit changed.";

/// `basemind git blame`.
pub const GIT_BLAME: &str = "\
When to use: you need who last changed lines of a file, and in which commit.

Returns: blame hunks (lines, commit, author, date) for the file, a 1-based span (`--line`,
`--end-line`) or one symbol (`--symbol`), located as the file is at `--rev` (default HEAD).

Example:
  basemind git blame src/store.rs --line 120 --end-line 160

Next: `basemind git log --rev <sha>` for a hunk's commit.";

/// `basemind git diff`.
pub const GIT_DIFF: &str = "\
When to use: you need what is dirty in the working tree, or what changed in a file.

Returns: with no path, the working-tree status; with a path, its text hunks from `--from`
(default HEAD) to `--to` (default the working tree), or with `--structural` the symbols added or
removed. A diff stops at 200 hunks or 128 KiB and sets `truncated`.

Example:
  basemind git diff src/store.rs --from HEAD~1

Next: `basemind code read <path> --symbol <name>` on a changed symbol.";

/// `basemind git status`.
pub const GIT_STATUS: &str = "\
When to use: you need the staged, modified and untracked files.

Returns: the working-tree status, the same as `git diff` with no arguments.

Example:
  basemind git status

Next: `basemind git diff <path>` on a changed file.";

/// `basemind git recent`.
pub const GIT_RECENT: &str = "\
When to use: you want the latest commits.

Returns: recent commits newest first, the same as `git log` with no filter.

Example:
  basemind git recent --limit 10

Next: `basemind git show <rev>` for one commit in full.";

/// `basemind git touching`.
pub const GIT_TOUCHING: &str = "\
When to use: you want the commits that changed a file or, with a trailing `/`, a directory.

Returns: those commits newest first, the same as `git log --path <path>`.

Example:
  basemind git touching src/store.rs

Next: `basemind git show <rev>` for one commit in full.";

/// `basemind git search`.
pub const GIT_SEARCH: &str = "\
When to use: you remember words of a commit message, however far back.

Returns: commits whose message matches, the same as `git log --query <query>`.

Example:
  basemind git search \"fix race\"

Next: `basemind git show <rev>` for a match.";

/// `basemind git show`.
pub const GIT_SHOW: &str = "\
When to use: you have a commit and want its full message and changed files.

Returns: the commit, the same as `git log --rev <rev>`.

Example:
  basemind git show HEAD~1

Next: `basemind git diff <path> --from <rev>~1 --to <rev>` for a file it changed.";

/// `basemind git symbol-history`.
pub const GIT_SYMBOL_HISTORY: &str = "\
When to use: you want the commits that changed one function's or type's body.

Returns: those commits newest first, paged by window, the same as
`git log --path <path> --symbol <name>`.

Example:
  basemind git symbol-history src/store.rs open

Next: `basemind git show <rev>` for one of them.";

/// `basemind git blame-symbol`.
pub const GIT_BLAME_SYMBOL: &str = "\
When to use: you want who last changed each line of one symbol.

Returns: blame hunks for the symbol's line span, the same as `git blame <path> --symbol <name>`.

Example:
  basemind git blame-symbol src/store.rs open

Next: `basemind git show <rev>` for a hunk's commit.";

/// `basemind git diff-outline`.
pub const GIT_DIFF_OUTLINE: &str = "\
When to use: you want which symbols a file gained or lost since a revision.

Returns: the symbol-level diff of the file against the indexed working tree, the same as
`git diff <path> --structural --from <rev>`.

Example:
  basemind git diff-outline src/store.rs --rev HEAD~5

Next: `basemind code read <path> --symbol <name>` on an added symbol.";

/// `basemind git churn`.
pub const GIT_CHURN: &str = "\
When to use: you want the files that change most often.

Returns: the top `--top-k` files (default 20) by commit count over the last `--window` commits
(default 200). Each row carries `lines_changed` (lines added plus removed), `ownership` weighted
by those lines, and `old_path` when a commit in the window moved the file: its earlier commits
count under the new path. `--sort lines` ranks by lines changed instead of commits. `--mailmap
<path>` folds the emails one person committed under onto the one that person is known by, in
`ownership`. No git-history index for HEAD: the window is walked live and the answer sets
`partial`.

Example:
  basemind git churn --top-k 10 --sort lines

Next: `basemind git hotspots` to weigh change against size.";

/// `basemind git hotspots`.
pub const GIT_HOTSPOTS: &str = "\
When to use: looking for the files, or the functions, where frequent change meets size, the
likeliest to need care.

Returns: by default, per file, the commits and authors in the `--since` window (default `90d`),
lines, symbols, the longest function and importers, listing files with two or more of these in the
top 10% of the files changed in the window; each row also carries `lines_changed`, the lines the
window's commits added and removed (a moved file's earlier commits count under its newest path).
Rows rank by how many signals they share, then by commits, or by `lines_changed` with `--sort
lines`. `--mailmap <path>` folds the emails one person committed under onto the one that person is
known by, in `ownership` and `authors` (file rows only). With `--granularity symbol`, per function-like symbol
of those files, the commits that changed its body and their authors (a walk of at most the 50
newest commits touching the file, flagged when capped), lines, params, the deepest nesting and the
cyclomatic count, again listing the symbols with two or more factors in their top slice; each row
carries the percentile rank of every factor. Raw numbers, no score. The window ends at HEAD's commit
time unless `--until YYYY-MM-DD` or `--rev <revision>` ends it earlier. No git-history index for
HEAD: the window is walked live and the answer sets `partial`.

Example:
  basemind git hotspots --since 30d
  basemind git hotspots --since 30d --sort lines
  basemind git hotspots --since 30d --granularity symbol
  basemind git hotspots --since 30d --rev v1.0.0

Next: `basemind code explain <path>` on a hotspot.";

/// `basemind git symbol-diff`.
pub const GIT_SYMBOL_DIFF: &str = "\
When to use: you want to know which functions and types a branch or a range of commits added,
removed, renamed or changed, not which lines.

Returns: per changed symbol, how it changed (`added`, `removed`, `renamed`, `signature_changed`,
`body_changed`, `format_only`), its kind, and its line span on each side. Files git pairs with a
rename pair their symbols across it. Read from the blobs at the two revisions, so the working tree
does not matter.

Example:
  basemind git symbol-diff main --to HEAD --path src/

Next: `basemind code read <path> --symbol <name>` on a changed symbol.";

/// `basemind git cochange`.
pub const GIT_COCHANGE: &str = "\
When to use: you want the files that usually change together with one file, such as a schema and
its migration or a handler and its fixture.

Returns: per file, `support` (commits touching both), `confidence` (support over the commits touching
<path>), `lift` (above 1: together more often than chance) and `last_seen`, within the `--since`
window (default `90d`). Commits touching more than `--max-files` files (default 50) are skipped;
`generated` and `vendored` files are left out unless named with `--include-role`.

This is co-change, not dependency: two files can change together with no import between them, and
an import need not change together. Use `basemind code impact` for the import graph.

Example:
  basemind git cochange src/schema.sql --since 1y --min-support 3

Next: `basemind git touching <path>` for the file's commit history.";

/// `basemind git by-path`.
pub const GIT_BY_PATH: &str = "\
When to use: you want the commits that touched any path matching a pattern.

Returns: commits, newest first, whose changed paths match the regex, within the last `--window`
commits (default 200).

Example:
  basemind git by-path \"^src/mcp/\"

Next: `basemind git show <rev>` for one of them.";
