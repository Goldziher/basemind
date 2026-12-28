# Upgrading an existing index

basemind keeps its index in a machine-global cache (`BASEMIND_DATA_HOME`, default
`~/.local/share/basemind`): per-workspace views, LanceDB tables and git history under
`cache/workspaces/<key>/`, and one content-addressed blob store under `cache/blobs/v<schema>/` shared
by every workspace. An upgrade never asks you to wipe it. This page says what happens to the old shape and what
is cleaned up.

## Updated document and code parsers

The next scan re-extracts documents once with xberg 2 and code once with
tree-sitter-language-pack 2.3.0. The updated queries cover Go calls, C enumerators, Dart locals
and Starlark loads. The same scan recomputes cached resolution facts once with the updated oxc,
Mago and Slang parsers.

## A Python resolver mode

`[code_intel] python_resolver` (`stackgraph`, `hybrid`, `ty` or `ruff`; default `stackgraph`) picks the engines that
resolve Python names, and the resolve cache key carries it. The answers do not change under the default mode. Changing the mode re-resolves the
Python files again and leaves every other language's facts alone. `hybrid` and `ty` need a build with the
`code-intel-ty` feature and `ruff` needs `code-intel-python`; other builds resolve every mode as `stackgraph`.

## A `name_unique` resolution grade

A `code_refs` callers page for a pinned definition (`path`) grades a call site that is matched by name
alone `name_unique` instead of `name_only` when the index holds exactly one definition of the name. The
`resolution` field is an additive value: a consumer that matches on `name_only` should also match
`name_unique`, and the `resolution` filter accepts it. `code impact --follow-name-unique` follows such
callers when walking beyond the first level; by default they are listed and not followed.

## Java import rows

Java files now carry import rows in their outline, so the import-text form of `code_refs` (`relation:
"importers"` with a `name`) finds Java importers. The next scan re-extracts the Java files once;
nothing is wiped.

## Constructor, component and generic-call uses

TypeScript, TSX, Java and Go files now record constructor calls, JSX components, Java method references and Go
generic calls as call sites, so `code_refs` callers, `code impact` and `code deadcode` report more uses than
before and a class that is only instantiated is no longer dead. The next scan re-extracts the files of these
languages once; nothing is wiped.

## Dead-code tiers use resolved references

`code deadcode` now decides the definitions of JavaScript, TypeScript, TSX, Python and Java by resolved
references first. A definition that no resolved reference binds to, whose name another identifier still
spells, was counted as used and went unreported; it is now reported at `medium`, with the number of such
identifiers in its reason. A definition that a resolved reference binds to stays used. Files without
resolution facts, other languages and a report made while the resolve pass is unfinished keep the
name-token judgement, so the result remains a lower bound on use. A JavaScript or TypeScript decorator
and a Java annotation cap the tier at `low` and are named in the reason, as a Python decorator already was.
`--fail-on-dead-code` gates on `high` by default, so a build gated that way does not newly fail on `medium`
findings; one run with `--tier medium` may. Nothing is rebuilt.

## Symbol history follows a signature

`git_log` with a symbol identifies the definition by its signature and by its container's qualified
name (the enclosing type or module) as well as its position among the same-named definitions. Two
same-signature methods in different containers are told apart, so a history that used to follow
whichever same-signature method came first can now list a different set of commits for an existing
method; the `symbol_id` a call pins is unchanged. Nothing is rebuilt.

## Symbol history follows renames

`git_log` with a symbol follows its file across a rename: a path's history used to end at the commit
that renamed the file, and now continues with the file's earlier commits (the rename commit itself is
not listed as an introduction). The cursor names the file the walk has followed back to, so paging is
stable across it. A definition moved to another file is followed with `follow_moves` (CLI
`--follow-moves`), off by default: it pairs a definition that appears with one that disappeared from
another file in the same commit, by an equal body fingerprint. Without it the history ends at the
move and the answer's `notes` names the file it came from. Nothing is rebuilt: the git-history index
is not consulted for rename pairs, which are detected on demand from the commit at the boundary.

## Structural symbol history

Symbol history in `structural` and `structural_loose` mode now counts an operator or keyword change
as a change to the symbol, and `structural` mode also counts a changed numeric literal in Java, C and
C++ and changed Go string contents (`structural_loose` ignores literal contents by design), so it lists
commits it used to skip. The default `normalized` mode is unchanged. Fingerprints are computed on demand;
nothing is rebuilt.

## Upgrading from 0.34 to 0.35

0.35 gives each persisted format a version of its own, so the release minor no longer wipes the blob
store. In order:

1. Update the plugin and the binary together, then restart every session. 0.35 reads the blob
   namespace (`cache/blobs/v34/`) and the file maps 0.34 wrote, and each release keeps its group index
   in its own directory (`cache/groups/<group>/v<minor>/` from 0.35 on), so a 0.34 and a 0.35 binary
   can run side by side without opening, wiping or refusing each other's index. The sweep reaps the
   older index once no process of that release runs and it has sat unwritten for
   `BASEMIND_PRUNE_AFTER_DAYS`. On a team, everyone who shares a checked-in `basemind.toml` upgrades
   before anyone adds a key new in 0.35: 0.34 rejects unknown keys.
2. Run `basemind upgrade --plan` to see what the first scan costs, then `basemind scan`. `BLOB_FORMAT`
   (34) is the value 0.34 had, so no blob is rewritten; `INDEX_FORMAT` is 42 (0.34 had 41), which the fresh group index below covers. The 0.35 group index is
   built fresh under `v35/` from the stored file maps. The extractors and the resolver changed what
   they emit (`EXTRACT_EPOCH` 35, `RESOLVE_EPOCH` 66), so each file is re-extracted and re-resolved
   once with no wipe, and `GIT_HISTORY_FORMAT` 49 rebuilds the git-history index. With
   `[code_search] embed = true`, the code-chunk vectors move to `cache/groups/<group>/code-lance/` and
   are written again from the cached chunks without embedding.
3. Expect the scan to return before the vectors and a first git-history index exist. A working-tree
   `basemind scan` hands both to a background worker (the daemon, or a detached `embed-worker`):
   `docs_search` answers by keyword and the history tools from the live walk until it finishes, and
   `index_status` reports `embeddings` and `git_history_build`. `BASEMIND_EMBED_BACKGROUND=false`
   keeps the work inline; `scan --staged`, `scan --rev` and `rescan` always embed as they go.
4. Update scripts that parse `git_log`: a list row is `{sha, author, date, subject}` with a 12-digit
   sha and names no files unless `files: true` (CLI `--files`) is passed, and the text block of
   `git_log`, `git_blame`, `code_symbols`, `code_refs`, `docs_search` and `code_search` is TOON, or
   compact JSON when that is shorter.
5. Check the scope of the index if you rely on test or fixture content. The default test, fixture and
   mock paths are wider, test data (`test_data/`, `__snapshots__/`, `*.snap`, `*.golden` and data files
   under a test, fixture or mock directory) is list-only, and the always-on exclude floor drops tool
   caches and lockfiles. `[scan] floor_allow` and a `!pattern` in `[scan] list_only` or `[documents]`
   lists re-include a path.
6. Embedders of `basemind-engine`: move to `basemind_engine::api`. `SharedEmbedder`, `LanceStore` and
   `DocStore` return `RetrievalError` (match it by variant or `retryable()`; `embeddings::is_load_failure`
   is gone), `Retrieval` is built with `Retrieval::none()` and its builders or `Retrieval::local()` and
   is no longer `Copy`, `Reranker::rerank` takes a `&RerankControl`, and `OpenOptions` and `ScanSource`
   are `#[non_exhaustive]`. Modules outside `api` are hidden unless `unstable-internals` is on and carry
   no compatibility promise. See `docs/embedding.md`.

## Upgrading from 0.33 to 0.34

0.34 bumps the release minor, replaces the MCP tools and the agent messaging protocol. In order:

1. Before anything else, check every boolean `BASEMIND_*` variable you set reads `1`, `true`,
   `yes`, `on` or `0`, `false`, `no`, `off` ([Environment variables](manual/environment.md)). An
   empty or blank value counts as unset and needs no change. Any other value now stops every
   command below with an error naming the variable (`BASEMIND_ALLOW_EXTRA_ROOTS` and
   `BASEMIND_ALLOW_DEPENDENCY_ROOTS` read it as a path list instead), and `false` now means false
   where it used to mean true (`BASEMIND_GRAMMAR_OFFLINE`, `BASEMIND_GIT_DISCOVER_PARENTS`).
2. Update the plugin and the binary together, then restart every session. The marketplace plugins,
   npm and pip run the binary their manifest pins. OpenCode's `basemind-opencode` package, Hermes and
   the status line run `basemind` from `PATH`, so update that binary too. On a team, everyone who
   shares a checked-in `basemind.toml` upgrades before anyone adds a key new in 0.34 (`[analysis]`
   `entry_points`, `[documents.dependencies]`): 0.33 rejects unknown keys, so a file that uses one
   stops loading for a teammate still on 0.33.
3. Run `basemind comms stop`, so the 0.33 daemon is replaced (see "Upgrading to agent comms v2").
   The single 0.33 daemon holds the workspace lock of every repository a 0.33 client touched, even
   through one call (`agents`, `memory put`) with `--root <repo>`, and the new `basemind scan` of
   that repository then fails with "already running against this repo ... stop it first". The old
   daemon keeps serving another repository through an upgrade only while it never touched the
   repository being upgraded; stop it before you scan one it did. The 0.34 `scan` is forwarded to
   the daemon, which reads its own environment, not yours (it warns when they differ): set
   `BASEMIND_*` variables such as `BASEMIND_MIN_FREE_MB` in the daemon's environment, or stop the
   daemon so the command starts one from yours.
4. Run `basemind scan`. The index is wiped and rebuilt at its first open, and the blob store moves to
   `cache/blobs/v34/`, so every file is re-extracted and every document re-embedded once (see "What
   changes on upgrade"). Run `basemind upgrade --plan` first to see what that costs, and rebuild one
   worktree at a time (see "Planning a rebuild").
5. Re-run `basemind init` (or `/bm-init`) in each repository that has a basemind rules block. A block
   written by 0.33 or earlier routes agents to `code` mode `outline` and the other retired tools;
   init replaces the block in place with the verb-tool routing. Pass `--yes` when running it
   without a terminal, or it only prints what it would change.
6. Replace `permissions.allow` entries in `.claude/settings.json` and `.claude/settings.local.json`
   that name a retired tool (`mcp__plugin_basemind_basemind__code`, `__git`, `__memory`, `__admin`,
   `__graph`, `__web`, `__shell`, `__workspace`, `__agents`) or the `mcp__plugin_basemind_basemind__*`
   wildcard, which also approves the tools that write. `basemind init --settings-target local` (or
   `shared`) does this: it removes those entries and lists each read-only tool, under both the plugin
   prefix and `mcp__basemind__`. `memory_save`, `index_rescan` and the agent tools keep asking.
7. Update scripts and prompts for the tool renames ("Tool mapping" below) and the `basemind agent`
   CLI ("Upgrading to agent comms v2").
8. If the daemon's HTTP front-end binds a non-loopback `BASEMIND_HTTP_ADDR`, it is now refused (the
   daemon log says why) unless `BASEMIND_ALLOW_HTTP_REMOTE=1` is set in the daemon's environment as
   well. The transport is plain HTTP, so the bearer token crosses the network in cleartext; prefer a
   loopback address reached through an SSH tunnel or a TLS reverse proxy.

## Upgrading to the verb tools (ADR-0018)

The release after 0.33 replaces the mode-dispatched MCP tools `code`, `git`, `memory` and `admin`
with 15 tools, one per job ([ADR-0018](adr/0018-mcp-verb-tools.md)). The change is breaking and has
no aliases: a call to an old tool name fails, and no tool takes a `mode` argument any more. The
`agents` tool is replaced by three deferred tools (see "Upgrading to agent comms v2"); the `workspace` tool is removed (see below). The plugin's skills, commands, hooks and rules ship in the same
release and the plugin downloads the matching binary, so update both together.

The tools are always loaded (`_meta["anthropic/alwaysLoad"]: true`): a host that defers MCP tools
needs no tool-search round trip, so call them directly. `tools/list` for them is about 20 KB (about
5k tokens), down from about 25 KB (about 6.3k tokens) for the four tools they replace.

### Tool mapping

| Old tool and mode | New tool |
| --- | --- |
| `code` `outline` | `code_outline {path}` |
| `code` `symbols` | `code_symbols {name}` |
| `code` `expand` | `code_read {path, symbol}` |
| `code` `grep` | `code_grep {pattern}` (literal; add `regex: true` for a regex) |
| `code` `semantic` | `code_search {query}` |
| `code` `chunk` | `code_read {path, line, end_line}` on the hit's span (CLI keeps `basemind code chunk`) |
| `code` `references` | `code_refs {name}` |
| `code` `callers` | `code_refs {name, path}` |
| `code` `implementations` | `code_refs {name, relation: "implementations"}` |
| `code` `dependents` | `code_refs {name, relation: "importers"}` |
| `code` `definition` | `code_refs {name, relation: "definition", path, line}` |
| `code` `find` | `find_files {query}` |
| `code` `files` | `find_files {}` |
| `memory` `documents` | `docs_search {query}` |
| `memory` `put` | `memory_save {key, value}` |
| `memory` `get` | `memory_search {key}` |
| `memory` `list` | `memory_search {prefix}` or `memory_search {}` |
| `memory` `search` | `memory_search {query}` |
| `memory` `delete` | CLI only: `basemind memory delete <key>` |
| `git` `recent` | `git_log {}` |
| `git` `touching` | `git_log {path}` |
| `git` `by_path` | `git_log {path: "dir/"}`; an arbitrary regex is CLI only: `basemind git by-path` |
| `git` `search` | `git_log {query}` / `git_log {author}` |
| `git` `show` | `git_log {rev}` |
| `git` `symbol_history` | `git_log {path, symbol}` |
| `git` `churn` | CLI only: `basemind git churn` |
| `git` `blame` | `git_blame {path, line, end_line}` |
| `git` `blame_symbol` | `git_blame {path, symbol}` |
| `git` `status` | `git_diff {}` |
| `git` `diff` | `git_diff {path, from, to}` |
| `git` `diff_outline` | `git_diff {path, structural: true}` |
| `admin` `status`, `repo` | `index_status {}` |
| `admin` `rescan` | `index_rescan {paths?}` (`full` is gone: `{}` is the whole workspace) |
| `admin` `cache_stats` / `gc` / `cache_clear` | CLI only: `basemind cache stats\|gc\|clear` |
| `admin` `telemetry` | CLI only: `basemind admin telemetry` |
| `workspace` `workspaces` / `worktrees` / `branches` | CLI only: `basemind workspace workspaces\|worktrees\|branches` |
| `workspace` `claim` / `release` | Removed, with the CLI commands: worktree claims enforced nothing and nothing read them |

### Renamed arguments

| Old | New | Where |
| --- | --- | --- |
| `path_contains` | `path` | `code_grep`, `find_files` (a prefix, or a glob when it holds `*`; no longer a substring) |
| `include_context` | `context` | `code_grep` (default off) |
| `line_start` / `line_end` | `line` / `end_line` | `git_blame` |
| `rev_old` / `rev_new` | `from` / `to` | `git_diff` |
| `entity_category` | `entity` | `docs_search` |
| `keywords_contains` | `keywords` | `docs_search` |
| `tag` | `tags` | `memory_search` (a list, like `memory_save`'s; a note carrying any of them passes) |
| `start_row` (responses) | `line` / `end_line` | every tool that reports a position |

### Removed arguments

- `mode`, on all 15 tools.
- `format` (`"toon"`): responses are JSON. `docs_search`'s `format` is the document format.
- The undocumented aliases (`q`, `needle`, `token_budget` and similar). Only the names in a tool's
  schema are accepted.
- `field` on commit search: pass `query` for messages or `author` for authors to `git_log`.
- `full` on `index_rescan`, and `basemind rescan --full`. `index_rescan {}` (`basemind rescan` with
  no path) already walks the whole workspace, and `full` beside `paths` silently discarded them.
- `ranges` on `code_grep`, `code_refs` and `code_read` (a 0.34 pre-release argument), and `code
  grep --ranges`, `code refs --ranges` and `code read --ranges`. To read the lines around each hit,
  pass `code_grep {pattern, context: N}` (`code grep --context N`, 0 to 10): it writes the N lines
  before and after each hit, overlapping windows once, in one call. For a call site of `code_refs`,
  grep its line with `context: N`, or read the span with `code_read {path, line, end_line}`.

### CLI changes

The group names are unchanged, and every MCP tool has a command. `--json` still prints the tool's
JSON.

| Before | Now |
| --- | --- |
| `code expand <path> <name>` | `code read <path> --symbol <name>` (`expand` stays as an alias of `read`), or `code read <path> --line <n> --end-line <m>` |
| `code grep <regex>` | `code grep <pattern>` is literal; add `--regex` |
| `code grep --path-contains <s>` | `code grep --path <s>` |
| `code files --path-contains <s>` | `code files --path <s>` / `code find [query] --path <s>` |
| `code references <name>` | `code refs <name>` (`references` stays as an alias) |
| `code semantic <query>` | `code search <query>` (`semantic` stays as an alias) |
| `code definition <path> <line> [--column]` | `code definition <path> <line> <name> [--column]` |
| `git blame <path> --line-start <a> --line-end <b>` | `git blame <path> --line <a> --end-line <b>` |
| `git diff <path> <old> <new>` | `git diff <path> --from <old> --to <new>` |
| `git search <query> --field author` | `git search <query> --author <name>` |
| `rescan --full` | `rescan` (no path is the whole tree) |
| `status`, `rescan [path…]`, `cache stats\|gc\|clear` | unchanged |

New commands mirror the tools: `code read`, `code search`, `code refs`, `git log` and a `git diff`
that takes no path for the working-tree status. The previous commands remain as shorthands (`code
callers`, `implementations`, `dependents`, `definition`, `find`, `files`; `git status`, `recent`,
`touching`, `search`, `show`, `symbol-history`, `blame-symbol`, `diff-outline`).

Removed flags: `--format` (including `--format toon`), `--l2`, `--path-contains`, `--no-context`,
`--line-start` / `--line-end`, `--field`, `--body-chars`, `--hash-mode`, `--no-embed`, `--no-files`,
and `--rerank` / `--rerank-top-k` on code search. Every list command takes `--limit`, `--cursor` and
`--max-tokens`.

### Behaviour changes

- **`path` is a prefix, or a glob when it holds `*`.** `code_grep`, `find_files`, `docs_search`,
  `code_symbols` and `code_search` read their `path` filter one way: a repo-relative prefix (`src/mcp/`), or a glob over the whole
  path when the value holds `*` (`src/**/*.rs`; `*` stays within one segment, `**` crosses `/`).
  `path_contains` was a substring, so `mcp` matched `src/mcp/tools.rs`; pass `src/mcp/` or
  `**/mcp/**`. A `docs_search` `path` without `*` is now a prefix: `docs/` where it was `docs/**`.

- **`changed` with a bare revision starts at its merge base.** `"changed": "main"` is the branch's
  own changes since it left `main`, committed or not, and no longer includes what `main` gained
  since. Pass `main..HEAD` for the tree-to-tree difference; `main...HEAD` is the branch's commits
  without the uncommitted changes.

- **`code_grep` is literal by default.** The pattern is plain text unless `regex: true` (`--regex`).
  A script that passed a regex must add the flag, or it searches for the regex source text.

- **Lines are 1-based everywhere**, in arguments and in responses (`line`, `end_line`, `column`).
  Outline, symbol and caller positions were 0-based `start_row` values before; subtract nothing when
  feeding a `line` to `code_read` or `git_blame`.

- **`code_refs` matches the whole identifier.** `open` no longer returns call sites of `open_store`.
  Pass `match: "substring"` for the previous behaviour.

- **Unknown arguments are rejected.** They used to be dropped, so a misspelled filter ran unfiltered
  and reported success. The error names the closest accepted argument and lists all of them.

- **Errors are tool results.** A failure the caller can fix comes back with `isError: true` and text
  naming the fix (a path that is not indexed, an empty index, a compiled-out feature) instead of a
  JSON-RPC error. An empty index is reported with a `notice` (`state: "empty_index"`), never as a
  plain empty list.

- **Errors carry a code.** Every `isError` result sets `structuredContent` to
  `{"error": <code>, "retryable": <bool>}` next to the unchanged text, so a client tells failures
  apart without parsing the message:

  | Code | Meaning | `retryable` |
  |---|---|---|
  | `invalid_argument` | the call cannot be answered as given; change the arguments | `false` |
  | `unavailable` | not available in this workspace, session or build | `false` |
  | `index_unavailable` | the index is empty, damaged or unreadable | `true` |
  | `busy` | another call or process holds what the call needs | `true` |
  | `cancelled` | the request was cancelled before it finished | `true` |
  | `internal` | a failure inside basemind the caller cannot fix | `false` |

  `retryable` says whether the same call, unchanged, can succeed later. The overload refusal says
  `busy` where it said `server_busy`: in its code, at the start of its text and as the message of
  the JSON-RPC error a resource read gets. It keeps `retry_after_ms`.

- **Error text names no host path.** A data-home path is written `$BASEMIND_DATA_HOME/…`, a
  repository path repository-relative and another path under the home directory `~/…`; the server
  log keeps the full text. A store or index that cannot be read, and an index a rescan cannot write
  (a full disk, a failed write), is `index_unavailable` and says to run `basemind doctor`
  (`basemind scan` rebuilds it), where it used to forward the library's message (`io error on
  <path>`, `corrupt blob at <path>`, `fjall error`) as `internal`. A rescan the daemon runs is
  worded the same way. A panic in a tool answers with a
  fixed message and the failure's reference in the log.

- **Default token budget.** Every list honours a default `max_tokens` of 6000 and sets `budgeted`
  when it trims; page with `next_cursor`, or raise `max_tokens`.

- **`git_diff` reads the working tree.** With no arguments it returns the status (staged, modified,
  untracked); with only `path` it diffs that file's working-tree content against HEAD. `to` defaults
  to the working tree and `from` to HEAD.

- **`find_files` lists documents.** Markdown, config and other document-tier files are returned
  together with code files, including on a long-lived server.

- **`index_status.cache_dir`** is basemind's cache directory. It used to report the tree-sitter
  grammar directory.

- **Results are inline.** A call is answered directly; `index_rescan`, `code_search` and
  `docs_search` become a server-side Task only when still running after 3 s. Fast calls are no longer
  returned as background tasks.

- **`limit: 0` is refused** by every tool that takes `limit`. It returned an empty page, with a
  cursor back to the same position where one was issued.

- **A filter that selects no file is an error.** `code_grep` with a `path` or `language`, and
  `find_files` with a `path` or `language`, that no indexed file passes return an error
  saying what would match (the indexed languages, or the rule `path` was read by;
  `code_grep` names `docs_search` when only documents match). While the index is still being built
  the empty page is returned with its `notice` instead. `git_log {path}` refuses a path that no
  commit reachable from HEAD touches and that is not on disk, for a file and for a directory.

- **`code_grep {regex: true}` anchors per line.** `^` and `$` match at every line, CRLF-aware, as
  in `grep`; they matched only at the ends of the file. No hit is reported past the last line. A
  line ends at `\n`, with a `\r` before it counted into the ending, as `code_read` numbers lines;
  a `\r` on its own is text inside its line.

- **Edited and deleted files.** `code_outline` and a `code_read` symbol read describe a file edited
  since it was indexed as it is now and set `stale: true`; a `code_grep` hit in such a file has
  `stale: true` and no `symbol`. `code_refs` with `path` (and `relation: "definition"`) answers
  from indexed positions only, so there an edited file is an error naming `index_rescan`. A file
  deleted since the scan gets one error from every tool, also naming `index_rescan`. No tool reads
  an indexed file whole once it has grown past `scan.max_file_bytes`.

- **`code_read` cuts at a line.** A body over 128 KiB ends after its last whole line that fits and
  `end_line` is the last line returned: read on from `end_line + 1`.

- **`git_blame {symbol}` reads the blamed revision.** The symbol's span, and a `line` passed to
  pick one of several, are those of the file at `rev` (default HEAD), not of the working tree. A
  blob over `scan.max_file_bytes` is refused: blame a line span instead.

- **A symbol's history pages past its window.** `git_log {path, symbol}` inspects one window of
  the commits touching the file per page and returns `next_cursor` while older commits remain. A
  page can be short or empty and still not be the last (`truncated_reason: "span_limit"`): follow the
  cursor until it is absent. A symbol the working tree no longer defines has its history read; a
  name that no inspected commit defines either is named in `unmatched` on each empty page and is an
  error on the last. `git_log` with a directory `path` pages the same way, 200 commits per page.
  A cursor of any `git_log` list (recent commits, a file's, a directory's or a symbol's history)
  is refused when the git-history index came up (or stopped answering) since it was issued,
  because the index and the live walk order commits differently: restart without `cursor`.

- **A moved file lists its source.** A commit's `files` (`git_log {}`, `git_log {rev}`) lists the
  source of a move as `deleted` beside its destination as `renamed`, so a directory's history holds
  the commit that moved its last file out. A git-history index built by an earlier version keeps
  the old file lists for the commits it already holds.

- **`code_refs` says how each call site was resolved.** The `resolved` flag is replaced by a
  `resolution` on every row: `same_file`, `imported`, `scope_resolved`, `elsewhere` (checked, binds
  to another definition), `name_only` (not checked) or `external` (no indexed definition). A row
  leaves out the page's `resolution_default`, and `resolution_counts` gives the rows per value. The
  free-text `resolution` is now `resolution_note`, and gains `no resolution facts for this
  definition`. Filter with `resolution`, e.g. `"same_file,imported"` for proven callers only.

- **Ranked searches are paged from one retrieval.** `code_search` and `docs_search` cut every page
  from one retrieval of 101 hits (100 can be paged), so a reranker scores up to 101 candidates,
  and a cursor issued before a rescan is refused. The ranked list is kept for up to two minutes, so
  a later page or a repeated call does not rank again. `truncated` says the ranking was cut.

- **`git_diff {}` is bounded.** Each status list is cut at 200 paths, in path order; a `path`
  ending in `/` returns the status under that directory, listing every untracked file on its own,
  with `is_clean` scoped to the directory. A directory that does not exist and has no changed path
  under it is an error, and so is a directory `path` without the trailing slash.
  `structural: true` returns `common` as a count, not a list.

- **`index_rescan {}` is the whole workspace.** The `full` flag is gone (see Removed arguments).

- **Telemetry keys are the tool names** (`code_grep`, not `code:grep`).

- **Annotations are exact per tool.** Everything is read-only except `memory_save` and
  `index_rescan`, so a host that gates on read-only can allow the rest. No tool is destructive.

### Response fields

Every cut is reported in the same words:

- A page that ends at `limit` is paging. `next_cursor` says there is more; nothing else is set.
- A page trimmed to the `max_tokens` budget also sets `budgeted`.
- A cut the caller did not ask for sets `truncated: true` and `truncated_reason`, with `omitted`
  counting the items left out where the count is known. Follow `next_cursor` when the response has
  one, otherwise narrow the call.

A client that read `truncated` as "there is another page" must read `next_cursor` instead. A false
`truncated` is left out on every tool, so a client that requires the field must default it to false.

Three fields keep their own names because they say something else: `skipped_files` (`code_grep`:
files that could not be searched), `limit_clamped` (`find_files`: an over-large `limit` was
lowered) and `too_large` (`git_diff`: a file over 4 MiB was not diffed).

| Tool | Before | Now |
| --- | --- | --- |
| `code_grep` | `truncated` on a `limit` cut, `truncation_reason` | `next_cursor` alone on a `limit` cut; `truncated`, `truncated_reason: "byte_budget"` when files were left unread |
| `code_grep` | none | `skipped_files` (files that could not be searched; not a cut), `stale` on a hit |
| `code_outline` | `imports_truncated` | `truncated`, `truncated_reason: "imports"`, `omitted` |
| `code_read` | `truncated` | `truncated`, `truncated_reason: "size_cap"`, `omitted_bytes`; `stale` on a symbol read |
| `code_symbols` | `truncated` on a `limit` cut, `total_is_partial` | `next_cursor` alone on a `limit` cut; `truncated`, `truncated_reason: "scan_cap"` when a fuzzy sweep stopped at its cap |
| `code_refs` | `total_is_partial` | `truncated`, `truncated_reason: "scan_cap"` (`total` is a lower bound; `next_cursor` resumes the scan) |
| `find_files` | `truncated` | removed: `next_cursor` says a listing goes on |
| `memory_search` listing | `truncated` on a `limit` cut | `next_cursor` alone on a `limit` cut; `truncated`, `truncated_reason: "scan_cap"` when `total` stopped counting (a lower bound) |
| `code_search` | none | `also_at` on a hit (other paths with the same content; `path` is the live one); `truncated`, `truncated_reason: "stale_chunks"`, `omitted` when ranked chunks no indexed file holds were dropped; a reranker that could not run is a `rerank` entry of `lanes_unavailable` |
| `docs_search` | `chunk_idx`, `distance`, `byte_start` / `byte_end`, per-hit `keywords` / `entities` / `summary` | `chunk`, `cite` (pages, section, headings inside the hit, lines, bytes), `context`, `also_at`, `title`, `lanes`, `score`; on the response `lanes_ran`, `lanes_unavailable`, `lexical_fuzzy`, `vector_mode`, `rerank`; `truncated_reason` (`depth`, `liveness_depth`). `scope` is gone; `format` and `path` filter before ranking (ADR-0029, ADR-0037) |
| `git_diff {}` | none | `truncated`, `truncated_reason: "path_cap"`, `omitted` (paths), `path` |
| `git_diff {path}` | `truncated`, `total_hunks` | `truncated`, `truncated_reason` (`hunk_cap`, `byte_cap`), `omitted` (hunks) |
| `git_diff {structural}` | `common` (a list) | `common` (a count) |
| `git_log {rev}` | none | `budgeted`, `omitted` (files left out of `files`) |
| `git_log {path, symbol}` | none | `budgeted`, `truncated_reason: "span_limit"`, `next_cursor` past the window, `unmatched` |
| `git_log {path: "dir/"}` | `truncated` at a fixed 200-commit window | `truncated_reason: "span_limit"`, `next_cursor` past the window, `unmatched` |
| `git_log {query}` | `partial` | `truncated`, `truncated_reason` (`unindexed_scan`, `scan_cap`) |

### Lean rows

The tools that locate (`code_symbols`, `code_grep`, `code_refs`, `find_files`, `git_log`,
`git_diff`) answer with what the shell would print and what they add to it, and nothing that
repeats per row or echoes the call (ADR-0034, ADR-0052). None of them carries `elapsed_us`
(`git_blame` keeps it); the CLI times the call when the response has none. A list gives `total` only
beside `next_cursor`. The CLI's `--json` output has the same shapes.

| Tool | Removed or changed | Now |
| --- | --- | --- |
| `code_symbols` | a row's `column` and `match`; a row's `path`, `line`, `kind`, `name` and `signature` fields; `total` without `next_cursor` | a row is the string `"<path>:<line>: <signature>"`, as `git grep -n` prints it, in rank order; a signature lacking the name, or none, is written `"<path>:<line>: <kind> <name>[; <signature>]"`; `stale` lists files edited since the scan |
| `code_grep` | `pattern`, `regex`, `total_files_matched`; a hit's `path`, `column` and `symbol.kind`; `context_before` / `context_after` | `hits` is `{"<path>": {"<symbol>": ["<line>: <text>", ...]}}`, grouped by innermost enclosing symbol (`""` outside every symbol); matches on one line are a row `"<line>:<col>,<col>: <text>"` (a clipped line writes its column `"<line>:<col>: ..."`); `context: N` (0-10 lines, an integer where it was a boolean) adds rows `"<line>- <text>"`, each written once; `stale` lists edited files, their rows under `""`; `total` (was `total_matches`) only beside `next_cursor` |
| `code_refs` | `name` and `match` echoes; a hit's `path`, and its `column` unless another call of the same callee is on its line; `callee` equal to `name`; `trait_name` equal to `name` | `hits` is `{"<path>": [hit, ...]}`; `importers` drops its `module` echo |
| `find_files` | `returned`; a file's `language`, `size_bytes`, `score`; `total` without `next_cursor` | `files` is a list of paths (with `min_lines`, `{"<path>": <lines>}`); files git tracks that are not indexed (images, fonts) are listed too |
| `git_log` lists | `short_sha`; `path` and `pattern` echoes; a search hit's `body`, `author_email`, `body_truncated`, `body_bytes`; a commit's `author_time_unix` | each commit is a row `{sha, author, date, subject}` (`sha` of 12 hex digits, `date` the author's UTC day as `YYYY-MM-DD`), in every list and search alike, which the text answer usually writes as the TOON table `commits[N]{sha,author,date,subject}:` with one row per commit, or as compact JSON when that is shorter, so a consumer must accept both forms (see [Text answers](#text-answers)); with `files: true` the recent list (`{}`) and a directory history put their files in a top-level `files: {"<sha>": {"<path>": "<change>"}}`, at most 8 entries a commit, the rest counted in `files_more: {"<sha>": <n>}`; `rev` still shows the whole commit with `author`, `author_email`, time, `body` and `files` |
| `git_log {path, symbol}` | `path` and `name` echoes; an entry's `short_sha`; `hash_mode`; `kind` when unset; `commits_inspected` without `next_cursor` | `history` rows are `"<sha> <summary>"`, with `[introduced]` or `[removed]` after the sha for those changes (`[modified]` when a changed commit's summary starts with `[`); no date (`git_log {rev}` has it); `kind` only when set |
| `git_blame` | `path`, `suspect_sha`, `name`, `kind`; a hunk's `commit_sha`, `short_sha`, `source_line` and per-hunk `author`, `time`, `summary` | `hunks` is `["<line>[-<end_line>] <sha12>[ <source_path>]", ...]`, adjacent hunks of one commit (and source path) merged, `limit` counting merged hunks; `source_path` is the rest of the row and may hold spaces; `commits` maps each sha to `{author, time, summary}` once (`time` is unix seconds); a symbol blame keeps `line` / `end_line`; `elapsed_us` kept |
| `code_refs` importers | `in_cycle` as a per-file flag; `truncated` on a walk stopped at `depth`; `total` without `next_cursor` | with `path`, `in_cycle` counts the listed importers sharing an import cycle with the file (`relation: "cycles"` with `path` lists it); only `scan_cap` truncates, and `deeper: true` says importers lie past `depth`; by name (`paths`), `total` only beside `next_cursor` |
| `git_diff {path}` | a hunk's `kind`; `present_at_from` / `present_at_to` when true | `present_at_from: false` (added) or `present_at_to: false` (deleted) only |
| `git_diff {}` | empty status lists | a list is present only when it holds a path |

Reading the rows:

- A `code_symbols` row splits at the first `:<digits>: `. A path that itself holds `:<digits>:`
  (legal on Unix) makes that split ambiguous, as it does for `git grep -n`; take the path from a
  listing (`find_files`) when one does.
- A `git_blame` row's `source_path` is everything after the sha, spaces included. The line the
  moved lines had in that file (`source_line`) is gone: read the file at that commit to see them.
- Rank order is carried by key order in `find_files` with `min_lines` (largest first) and by file
  order in `code_grep` `hits`. serde and Python keep JSON key order; a consumer that does not (a Go
  map, or JavaScript, which puts integer-like keys first) must read the raw text in order.
- Human CLI output (without `--json`) prints a string row per line and a nested map as an indented
  tree: `code grep` hits under their file and symbol, `git log` files under their sha, and
  `git blame` `commits` as a table.

A commit's file list no longer names directories, and a merge lists only the files it changed
against every parent, as `git log --cc` does; so `git_log {path}` no longer lists a merge that took
the path unchanged from one side. It still lists every other commit that changed the path: unlike
`git log -- <path>`, it prunes no side of a merge.

### Text answers

A tool's MCP text block is no longer always the JSON of its answer (ADR-0053). The CLI's `--json`
output stays JSON for every tool, with the shapes above. A successful MCP answer no longer repeats
its payload as `structuredContent`: the text block carries it once, roughly halving the response.

| Tool | Text block |
| --- | --- |
| `code_grep` (rows) | the other fields as `key: value` lines, then `# <path>`, `## <symbol>` (bare `##`: outside every symbol) and the rows as `"<line>: <text>"` rows read without the quotes; rows before any symbol header are outside every symbol |
| `code_outline`, `git_diff`, `find_files` (a list) | [TOON](https://toonformat.dev): `key: value` lines, a list of flat objects as a table `name[N]{field,...}:` with one comma-separated row each, a list of scalars inline `name[N]: a,b` |
| `git_log`, `git_blame`, `code_symbols`, `code_refs`, `docs_search`, `code_search` | the same TOON, or compact JSON when that is shorter |
| every other tool, `find_files` with `min_lines` | compact JSON, as before |

A client that parsed the text block as JSON decodes the text
with `basemind::wire::decode` (Rust) or a TOON decoder plus the `code_grep` header rules. A path or
symbol in a `code_grep` header is a JSON string when it starts with `"`, has leading or trailing
whitespace or holds a control character. The token budget (`max_tokens`) charges the encoding the
tool writes, so a budgeted page of these tools holds more rows than before.

A resource's text is its tool's text block: `basemind://outline/{path}` is TOON, served as
`text/toon`; `basemind://status` and `basemind://memory/{key}` stay JSON.

## Upgrading to agent comms v2 (ADR-0021)

The `agents` MCP tool and the `basemind agents` CLI group are removed in the same release, with no
aliases ([`comms-v2.md`](comms-v2.md) is the spec). Three deferred tools replace them: `agent_post`,
`agent_inbox` and `agent_threads`; the CLI is `basemind agent post|inbox|threads`, plus
`basemind agent status` and `basemind agent cleanup`.

- **Restart every session.** The comms protocol goes from 4 (0.33.0) to 7 and the relay protocol from
  1 to 2, in one step.
  A client and a daemon of different versions refuse each other at connect, and a session that
  still runs an older binary has no messaging until it restarts. Run `basemind comms stop` after the
  upgrade so the old daemon is replaced; update the plugin and the binary together.
- **Old threads and messages are not imported.** The agent store is now `agents.fjall` in the
  protocol generation's directory (`comms/g1/`) and starts empty. The previous `store.fjall` is
  never read and is left where it is; `basemind comms cleanup` removes the pre-generation one once
  no daemon holds its lock. Agents on a 0.33 binary and agents on this release do not see each
  other's threads.
- **Rename in scripts and prompts:**

| Old | New |
| --- | --- |
| `as_agent` (field, `--as-agent`) | `as` (`--as`), `[a-z0-9_-]{1,32}`, acts as `<principal>.<name>` |
| `basemind agents <verb>` | `basemind agent post\|inbox\|threads\|status\|cleanup` |
| `agents` `thread_start` / `post` / `inbox` / `message` / `ack` / `wait` | `agent_post {subject, body}` / `agent_post {body, thread}` / `agent_inbox {}` / `agent_inbox {id}` / reading marks read / `agent_inbox {wait_secs}` |
| `idempotency_key`, `since_hours`, `mark_read`, `message_ref` | gone; the relay replays with its own key, `unread: false` reads history |

The full mode mapping is in the CHANGELOG.

- **Identity ids.** `BASEMIND_AGENT_ID` and `comms.agent_id` must match `[A-Za-z0-9_:-]{1,128}`; a
  `.` is now forbidden because it separates a principal from its `as` name. A value that fails is
  skipped with a notice, and the id falls back to `<host>-<repo>-<6 hex>`. `BASEMIND_HOST` names the
  harness and is set by the plugin launchers; set it yourself for a harness that is not launched
  through them.
- **Behaviour.** Reading marks messages read (`peek: true` does not). Idle threads no longer
  archive after three days; messages and idle threads are removed after 30 days. A thread is
  addressed by a subject and open to its repository, or invitation-only with `to`. `basemind agent
  cleanup --archive <thread>` archives any thread.
- **Operator-visible.** `basemind comms status` prints `agent_store=…` in place of
  `threads=… subscribers=…`, and `basemind comms doctor --json` reports `"agent_store"` in place of
  `"threads"`; adjust scripts that parse either. The plugin hooks' inbox announcements need `jq`.
  The agent tools are not listed over the HTTP front-end. The hooks inject a session `as` only on
  Claude Code and Codex.

## Running two basemind versions side by side

The release after 0.33 moves the daemon's socket, lock, log and comms store from the comms directory
(`comms/` under the per-user data directory, or `BASEMIND_COMMS_DIR`) into a protocol-generation
subdirectory, `comms/g1/`, and its record in the daemon registry from `daemons/` to `daemons/g1/`
under the data directory. On Windows the named pipe is named from a hash of the generation
directory, so its name changes too.

- A 0.33 or older binary and a newer one no longer share a daemon. Each starts its own, and neither
  contacts or stops the other's. Before this, every session start by one version stopped (and if
  needed killed) the other version's daemon.
- **A 0.33 plugin left installed does not reach the newer version.** The plugin launcher of 0.33
  and older sends SIGTERM and SIGKILL to every basemind process of another version started from
  its cache, `~/.cache/basemind/bin/<version>/`, each time one of its own sessions starts, and
  deletes the other version directories there. The newer launcher installs under
  `~/.cache/basemind/versions/<version>/`, which the old launcher neither matches nor deletes, and
  it never installs into or launches from `bin/`. Launchers of 0.33 and older still do this to
  each other, and to a newer binary only if it was put under `bin/` by hand; update or remove
  them. The newer launcher reclaims `bin/` once it is abandoned: on each launch it removes a
  version directory there that was installed more than 14 days ago (`BASEMIND_PRUNE_AFTER_DAYS`),
  that no running process was started from and that no install holds the lock for. A 0.33 plugin
  still in use after that downloads its version again on its next launch. A Homebrew, npm or pip
  install does not run a launcher.
- **The workspace index, memory notes and git-history stores are not per generation.** They are
  keyed by workspace and admit one daemon at a time. While the daemon of one generation holds a
  workspace, the daemon of the other cannot serve its index, memory or git history; that lasts
  until the first daemon lets go (it exits ten minutes after its last client). Two generations
  side by side is a state to pass through during an upgrade, not one to work in on the same
  repository.
- **What a session shows while another version holds the repository.** With a 0.33 session still
  open in a repository, a session of the newer version started there comes up without an index.
  Its `initialize` waits ten seconds for the index to come free and is then answered by
  `basemind serve` itself, so the host shows the server as connected and lists its tools. Each
  tool call is answered with the retryable error `backend_unavailable: another basemind holds
  this workspace's index (the basemind v0.33.0 daemon, pid 4242). This session connects by itself
  once that process lets go: a daemon of another basemind version exits when its sessions are
  closed and it is idle, a command when it finishes` (JSON-RPC code `-32003`); so are requests
  for resources and prompts. The parentheses name the lock's holder: a daemon by
  the version it registered under, any other process by its command
  (`` `basemind scan`, pid 4242 ``), and they are left out when the lock records nobody. Closing
  the old version's sessions fixes it: that daemon exits ten minutes after its last client, or at
  once on that version's `basemind comms stop`. The waiting session connects on its next retry,
  at most a minute later, without being restarted by the host, and sends
  `notifications/tools/list_changed`.
- The comms store is not carried over: threads, messages and the agent roster start empty in the new
  generation. Agents on a 0.33 binary and agents on a newer one do not see each other's threads.
- The old daemon exits when its sessions end. Its files (`comms.sock`, `daemon.lock`, `daemon.pid`,
  `daemon.log`, `http.addr` and the `store.fjall/` directory with its message history) stay at the
  top of the comms directory until `basemind comms cleanup` removes them. That command removes the
  pre-generation files, and any other generation's directory, only when no daemon holds the
  rendezvous's `daemon.lock` and its newest file is more than 30 days old (`--older-than <days>`
  changes the age, `--dry-run` lists what would go with sizes). `--older-than 0` drops the age
  test, so the old message store goes as soon as no daemon of that release is running. A directory
  without a `daemon.lock` is not taken for a rendezvous and is left as it is, and so is one whose
  lock cannot be opened. It contacts and signals nothing and never touches the generation of the
  binary that runs it. Nothing runs it automatically.
- `basemind comms stop --all` and `basemind comms doctor` (with or without `--probe`) now cover the
  daemons of their own generation only. To stop or inspect a 0.33 daemon, use the 0.33 binary.
  `doctor` says how many daemons of other generations it counted; all of them count toward the
  ceiling of eight (`BASEMIND_MAX_DAEMONS`).
- A client that reads `http.addr` or `daemon.log` by path must look in `comms/g1/`. With
  `BASEMIND_ALLOW_HTTP`, the HTTP front-end still prefers `127.0.0.1:51786`, but the second daemon
  to start finds it taken and binds a port the OS assigns: read the port from `http.addr` (or
  `basemind daemon ensure`), never assume it. An address set with `BASEMIND_HTTP_ADDR` is not
  substituted.
- A long `BASEMIND_COMMS_DIR` has three fewer bytes to spare: the socket is now
  `<dir>/g1/comms.sock`, and a Unix socket path is limited to 103 bytes on macOS and 107 on Linux.
  A path over the limit fails with a message naming the variable.
- Between versions that share a generation, a running daemon is never killed while it answers. A
  daemon of the same or a newer release is never asked to stop: it is used, or, when it is newer and
  speaks another protocol, the older binary fails with `a newer basemind comms daemon ... is
  running` and says to update. A `basemind serve` session that meets this on reconnect answers its
  pending requests with that message and exits.
- An older daemon is asked to stop and keeps running if it is serving sessions. When it also speaks
  another protocol, sessions of the new version get no daemon until it goes: commands fail with
  `a basemind comms daemon from another build ... refused to stop`, and a `basemind serve` session
  answers each request with that error and retries with a growing back-off (it asks again at most
  once a minute). Close the sessions of the old version (its daemon exits ten minutes after the
  last one) or run `basemind comms stop`, which now reaches a daemon on another protocol version
  and reports its refusal instead of killing it.
- A daemon whose store is broken answers every request with a store error. A client that meets one
  names the store directory and tells you to run `basemind comms doctor --probe` and
  `basemind comms stop --all`.

## Upgrading from 0.28 to 0.29

0.29 bumps the release minor, so the first scan rebuilds the index, and it reshapes the CLI.

1. Stop the old daemon before the first scan: `basemind comms stop` (add `--all` to stop every daemon
   on the machine). Otherwise the previous binary's daemon keeps running with the old schema and
   still owns the index.
2. Run `basemind scan`. Each view's `index.msgpack` and Fjall index are reset on open and every file is
   re-extracted, overwriting stale blobs in place; the git cache refills lazily. The LanceDB document
   tables and the blob store are not wiped, and the scan's cleanup pass reclaims orphaned blobs.
   Expect a full-scan duration once.
3. Re-run `basemind hook install`. The new hook honours `core.hooksPath` and linked worktrees, fails
   open, and it will not overwrite a pre-commit hook it did not write unless you pass `--force` (the
   old one is kept as `pre-commit.bak`).
4. Update scripts for the renamed commands. No aliases remain:

| 0.28 | 0.29 |
| --- | --- |
| `admin status` | `status` |
| `admin rescan` | `rescan` |
| `admin cache-stats` | `cache stats` |
| `admin gc` | `cache gc` (deletes; `--dry-run` reports) |
| `admin cache-clear` | `cache clear` (needs `--yes` outside a terminal) |
| `serve --git-cache-mem`, `--no-git-cache-disk`, `--no-watch`, `--documents-*` | removed (`serve` takes no flags) |

`admin delta`, `admin checkpoint` and `admin waste` moved to the top level in 0.29 and were removed
afterwards, together with `admin compress` and `compress-output`; they have no replacement.

The `web` tool and the `basemind web` commands (`scrape`, `crawl`, `map`) were removed, with the
`crawl` cargo feature; they have no replacement. A `[crawl]` table in `basemind.toml` is still
accepted and ignored. Pages ingested under a `web:<host>` scope are no longer searchable: the
document store (ADR-0029) holds only the documents of the scanned workspace, and `scope` is gone.

The `shell` tool and the `basemind shell` commands (`spawn`, `send`, `capture`, `kill`, `list`,
`broadcast`) were removed, with the `shells` cargo feature; they have no replacement. A `[shells]`
table in `basemind.toml` is still accepted and ignored. Stop a shells daemon an older version left
running before upgrading (`basemind shell kill` each session, or kill the process); this version
cannot talk to it and, since it is registered by an older release, does not list it in
`basemind comms doctor`.

The `memory` modes `audit`, `mine`, `proposals`, `accept` and `reject` and their `basemind memory`
commands were removed; they have no replacement. `put`, `get`, `list`, `search`, `delete` and
`documents` were kept (and are now `memory_save`, `memory_search` and `docs_search`, see above), and
stored notes keep every field, including the verdict and importance
an audit wrote, which nothing updates any more. Archived notes and pending proposals stay on disk in
the repo's `memory.fjall` and are never read. The `governance` request left the comms protocol (part of
its step from 4 to 7): the first upgraded session replaces a running older daemon, and a client and daemon that still disagree fail
the handshake with `proto_skew`.

The `graph` tool and the `basemind graph` commands (`calls`, `neighbors`, `path`, `subgraph`,
`communities`, `map`, `export`, `display`, `open`) were removed, with the `basemind://repo/map`
resource and the daemon's `/ui` page; they have no replacement. The caller, call-site,
implementation, importer and definition lookups (now `code_refs`) answer the who-calls-what
questions. The daemon's HTTP front-end now serves `/mcp` only and takes the bearer
token in the `Authorization` header only: `?token=` is refused.

The `documents` cargo feature was split into tiers. `documents` is document search without OCR or
named-entity recognition; `documents-ocr` adds Tesseract OCR (raster images and PDFs with no text
layer) and `documents-ner` adds ONNX named-entity recognition (`[documents.ner]` and the
`entity` filter of `docs_search`); `documents-heic` adds HEIC/HEIF photos (through libheif) to that OCR.
`full` includes all four, so the published binaries are unchanged except
that they no longer contain PaddleOCR, which is the source-only `documents-ocr-paddle` feature. A
source build that used `--features documents` needs
`--features "documents documents-ocr documents-ner"` (or `full`) to keep OCR and NER. Without
`documents-ocr`, raster images are not indexed as documents and a PDF with no text layer is indexed
with no text, with a warning naming the file and the feature; without `documents-ner`,
`[documents.ner] enabled = true` logs a warning and has no effect, and `docs_search` with
`entity` returns an error. A build with both tiers keeps its cached documents. A build
missing a tier extracts every document again on its first scan, and so does the first scan after
switching to a binary with a different set of tiers.

Archive extraction, LLM-backed (abstractive) summarization and the LLM NER backend were removed, with
SQLite, WordPerfect, HWP/HWPX and Apple iWork extraction and SVG rasterisation (SVG text
is still read as XML); they have no replacement. These settings are still accepted and ignored, each
with a one-time warning: `[documents] extract_archives = true` (archives are always skipped, and
`BASEMIND_DAEMON_ALLOW_EXTRACT_ARCHIVES` has no effect),
`[documents.summarization] strategy = "abstractive"` (extractive summaries are used),
`[documents.ner] backend = "llm"` (no entities are extracted) and a non-empty `[llm]` table. The
`--llm-*` flags on `basemind scan` and the `BASEMIND_LLM_*` variables are accepted and ignored too.
`max_archive_bytes` and `max_archive_entries` still apply, to the zip containers that Office files
are. A config that set `[llm] model` or `extract_archives = true` has its documents extracted again
once, on the first scan after upgrading; any other config keeps its cached documents.

Also check scripts for these behaviour changes:

- Exit codes are `0` ok, `1` error, `2` usage, `3` writer lock held, `4` daemon unreachable, `130`
  interrupted. `scan` and `rescan` exit `3` (not `0`) when another process holds the lock.
- The timing footer is on stderr; stdout carries only the answer. Human output no longer truncates
  values to 200 characters.
- `agents` and `workspace` `--json` now use the MCP response shapes
- MCP logging is gone, and the `memory` tool no longer accepts the `documents.*` / `llm.*` override fields.

## Planning a rebuild

A release that bumps a persisted format (`BLOB_FORMAT` or `INDEX_FORMAT`) rebuilds each view at its
first open by the new binary, and on a large repository with many worktrees that is gigabytes and
minutes. The release minor feeds no format: a release that bumps none opens the previous release's
index without wiping anything. `basemind upgrade --plan` (add
`--json` for a script) shows the cost first and writes nothing. Run it with the new binary. Per
repository group it prints:

- the group index (`cache/groups/<group>/index.fjall`, `cache/groups/<group>/v<minor>/index.fjall` from 0.35 on): replaced when one of the group's file maps
  is of an older schema, its size freed, and the free space the scan's check then asks for. It is the
  scan's own estimate: 1.5x the index, plus 3.5x for the index rows and 2.5x for the blobs of the
  source the scan extracts, plus the `BASEMIND_MIN_FREE_MB` headroom. The plan reads no source, so
  it takes the source the older blobs came from (the blobs divided by 2.5), split evenly among the
  groups it rebuilds; the scan measures the real source and can differ. The total line counts the
  headroom once, and the blobs line is part of it, not added to it;
- each workspace and each of its views: kept, rebuilt (with the reason: an older schema, an earlier
  blob layout, a map that does not decode), set aside (a map whose version cannot be read), or
  refused (a newer basemind's, left alone), with the bytes of the file maps removed;
- for a rebuilt working view, the files its last scan indexed and a code-map scan estimate at 4,000
  files a second (document extraction and embedding come on top), and the command that rebuilds that
  workspace on its own.

Then, under `stores:`, one line per persisted store (the blobs and file maps, the group index, the
git cache and the git history): its format constant, whether the upgrade rebuilds it, and why. The
group index's verdict reads the format its last writer recorded in the group's `group.json`; a group
that predates the record is judged from its file maps, and is reported as unknown when the two
disagree. The git history's format cannot be read without opening it, so it is reported as unknown.

Then the blob store: the namespaces of older schemas and the un-namespaced blobs the sweep reaps once
they are past the blob grace period, and the space the rebuild writes into the new namespace (the
largest of those, already counted in the groups' figures). The total line sums the groups beside the
free space of the data home's volume.

The verdicts come from the code that acts on them: the writer open's decision for each file map, the
blob sweep's for each namespace, and the scan's free-space estimate. A view is rebuilt only when
something opens it for writing, so the rebuild can be staged: run `basemind scan --root <worktree>`
for one worktree, check `basemind cache stats`, then the next. A session or the daemon that opens a
workspace rebuilds it too.

## What changes on upgrade, and how it migrates

| Change | Mechanism | Cost |
| --- | --- | --- |
| Prose, data and config files (markdown, json, yaml, toml, xml, csv, ini, ...) left the code map for the document tier | The next scan, full or incremental, notices a path indexed in the other tier, purges its code-map rows (file map, fjall `files` / calls / implementations / resolved / bm25 entries, code-search chunks) and indexes it as a document | Documents are chunked, and embedded when `[documents] embed` is on |
| Symbol `signature` now ends at the grammar's body field instead of embedding the body | `EXTRACT_EPOCH` (see below): only files whose entry or blob predates the epoch are re-extracted, in the normal bounded scan | One parse per affected file, no wipe |
| Format bump of `BLOB_FORMAT` or `INDEX_FORMAT` (a format constant moved in a release) | Format mismatch: each view's `index.msgpack` and fjall index are reset on open and every file is re-extracted, overwriting stale blobs in place | Full re-extraction, by design |
| Format bump of `GIT_CACHE_FORMAT` | Cached Git answers miss and are recomputed from `gix` and rewritten; no index is reset and no file is re-extracted | Recomputing the Git answers asked for |
| `grep_bloom` index keyspace (per-file trigram bloom for `code_grep`) | A new keyspace, so `INDEX_SCHEMA_VER` is not bumped. An index without it opens with an empty `grep_bloom` and greps correctly at once (every file is a candidate); the next scan builds the rows from the bytes it reads, and an unchanged file with no row is read once to backfill it | One read per unchanged file, once; about 12.8 % of the indexed code bytes on disk |
| Blob store namespaced by blob schema: `cache/blobs/v<schema>/` instead of `cache/blobs/` | Nothing is moved. A file map records the layout it was written for (`blob_layout`); one from before the namespaces is discarded with its index at the first open, so the first scan re-extracts into the new namespace and embeds every document and code chunk again (the embeddings live in the blobs). The blob GC removes un-namespaced blob files and the namespaces of older schemas, by the rule in [Per-version binaries](#per-version-binaries): not while a process of that version runs, and not until nothing has been written into them for `BASEMIND_PRUNE_AFTER_DAYS` days (default 14; `0` removes the wait). It never touches, counts or evicts for the namespace of a newer schema, so two installed versions no longer overwrite each other's blobs. This ships with the 0.34 release-minor bump: an older basemind left installed keeps its blobs while it is in use, and once they are reaped re-extracts on its next scan | Full re-extraction and re-embedding, once |
| File map written as a base plus a delta log (`index.delta`); `blob_layout` stays `1` | Nothing is converted: an existing map is the base, and the first incremental pass starts the log. 0.34.0 left installed reads and writes the same map: it reads the base alone (the map of the last full write) and its scan indexes what differs from the working tree; its write renames a new base over the old one, so the log no longer matches that base and is ignored, then removed by the next full write. Its blob sweep counts the blobs the base names, so a blob only the log names may be reaped after the grace period; the next scan here extracts that file again | None |
| Blobs sharded by hash prefix: `cache/blobs/v<schema>/<xx>/<hash>.<tier>.msgpack` (`xx` the first two hex digits) instead of flat in `v<schema>/`, from the namespace after `v34` | The `v34` namespace stays flat: every 0.34 release shares it, and 0.34.0 looks for flat names only, so a blob moved into a bucket there would be gone for it and its running daemon would leave the file out of its map. The sharded layout starts with the next namespace, which a release-minor bump fills from empty. A reader that finds a blob in the other layout of its namespace moves it into place by link and unlink, one blob at a time as it is touched; a write replaces the other copy. The blob GC and `cache stats` walk both layouts and reap a copy outside the layout whose twin is in place. A file view no longer probes each blob at build time: a missing blob is noticed when its outline is read and logged as a hint to rescan | None |
| One index per repository group: `cache/groups/<group>/index.fjall` instead of `views/<view>/index.fjall` in each workspace (ADR-0028) | Nothing is converted: the first scan of each workspace rebuilds its views into the group index. A view's own `index.fjall` is deleted by the first scan of the view that passes the free-space check (a scan the check refuses leaves it, so the old release still has its index), and the daemon's cache sweep deletes it in every workspace whose repository's group index exists, opened since the upgrade or not (ADR-0054), by the rule in [Per-version binaries](#per-version-binaries); with the cache over its budget, every one left goes before any workspace is evicted. `cache stats` counts those left (`legacy_indexes`, `legacy_index_bytes`). Memory notes a release before 0.30 kept in it are moved to the group's notes store first; a workspace whose notes cannot be moved, or whose lock another process holds, keeps it | One full scan per workspace |
| Memory vectors live in `cache/repos/<group>/memory.lance/<model>-<dim>-<hash>/`, beside `memory.fjall`, instead of the workspace's `lance/` | Not migrated. A `memory_search` by meaning embeds the notes that have no current vector row, from `memory.fjall`, up to 256 per call, and says so in `notice` until every note has one; the same happens for an embedding preset used for the first time and after a release-minor bump empties the table. The old `memory` table goes with the workspace's `lance/`, which the release-minor bump wipes at its first open. A store of a preset no longer used is not removed | One embedding per note, once per preset |
| Code-chunk vectors live in `cache/groups/<group>/code-lance/<model>-<dim>-<hash>/`, keyed by content and shared by every worktree of the group, instead of the workspace's `lance/` keyed by path | Not migrated. The first scan that opens the group store removes the workspace's `lance/`; no store of the group carries the view's recorded `vector-store-id`, so the scan owes every indexed path its rows and writes them from the cached chunk blobs. A store of a preset no longer used is not removed | No embedding; one row write per distinct content |
| `index.msgpack` fields `rebuild_pending` and `rebuild_pins`; `pending-vectors.msgpack` and `vector-store-id` beside it; `store-id` in the workspace's `lance/` | Additive: a file map written before them reads as owing no rebuild, and a view without the files as owing no vector rows. Vector rows that a development build of this release recorded as owed inside the file map are not carried over: the first scan after the upgrade embeds and writes every row again | none |
| `memory.fjall` keyspace `store_meta` (the notes store's own version) | Written at the first open that holds the workspace lock, by a version that has it. Notes are never wiped. A store stamped by a newer basemind is refused for memory operations with "written by a newer basemind"; the code index of the workspace still opens | none |
| `verify-blobs` marker in the workspace cache directory; `hosting/<pid>` under the data directory, holding the boot the daemon was started in, its process start, its version and the blob schema it reads | The marker is written when a scan of the workspace is found to have died without finishing, or when a process about to scan finds the `hosting/<pid>` of a daemon from an earlier boot of the machine (then for every workspace at once). A daemon that was killed while the machine stayed up leaves no request. The next scan of that workspace is a full one that decodes each combined and document blob instead of trusting it for existing, rewrites the vector rows from the blobs, then removes the marker | One blob read per file and one rewrite of the vector rows, for that one scan |
| `[documents] embed_exclude` defaults to the structured data formats (`*.json`, `*.jsonc`, `*.json5`, `*.jsonl`, `*.ndjson`, `*.geojson`, `*.yaml`, `*.yml`, `*.toml`, `*.csv`, `*.tsv`, `*.xml`) instead of `[]` ([#260](https://github.com/Goldziher/basemind/issues/260); the monorepo preset is [#213](https://github.com/Goldziher/basemind/issues/213)) | The default is part of the embed-policy fingerprint (`embed_policy_digest`), so for a config that does not set the key the fingerprint changes. The first full scan after the upgrade deletes the vector rows of those documents and keeps their chunks and keyword postings; an index rebuilt by the 0.34 release-minor bump simply never embeds them. A config that sets `embed_exclude` keeps its own list and is unaffected; set `embed_exclude = []` to embed structured data as before | One purge of vector rows, no re-extraction or re-embedding |
| Resident term index, name dictionaries, heap retag | In memory only. Nothing on disk, nothing to migrate | none |
| `views/<view>/term_index.bin`, the term index persisted beside the file map (`TERM_INDEX_FORMAT`) | A cache of the file map, not read as the index: a missing, older, damaged or differently stamped file is ignored and rewritten from the outlines on first use. Nothing to migrate | none |
| `views/<view>/term_names.bin`, the distinct symbol names of the view beside the term index (`NAME_INDEX_FORMAT`) | A cache of the file map, not read as the index: a missing, older, damaged or differently stamped file is ignored and rewritten from the term index; until then `code_symbols` uses the term sweep. Nothing to migrate | none |
| `[resources] onnx_provider` defaults to `cpu` | Behaviour only: models load on the CPU provider instead of the platform default (CoreML on macOS). Set `onnx_provider = "auto"` to restore it. No on-disk change | none |
| Daemon `IndexRead` forwarding | Wire protocol only | none |
| Daemon protocol version 7 (0.33.0 had 4; relay 1 to 2): among its changes, the batched memory reads and the `verify` flag of a rescan | A client and a daemon of different protocol versions refuse each other at connect. A 0.33 install never meets this daemon: it runs in another protocol generation. Within the generation the rules of [running two versions side by side](#running-two-basemind-versions-side-by-side) apply: a newer client asks an older daemon to stop and has no daemon while that one serves sessions (close them or run `basemind comms stop`), and an older client that finds this daemon is told to update | none on disk |

## The extractor epoch

`SCHEMA_VER` equals the release minor, and a mismatch wipes every cache, so a patch release can never
use it. When an extractor fix changes what an unchanged file's blob should contain but not how it is
serialized, bump `extract::EXTRACT_EPOCH` instead:

- every `FileEntry` and every L1 blob records the epoch it was produced under (`0` when written before
  the field existed, so older data deserializes unchanged);
- the unchanged-file shortcut and the blob-reuse path both require `epoch >= EXTRACT_EPOCH`, so a
  stale file falls through to a fresh parse and its blob is rewritten in place;
- the rewrite keeps the L2 call tier of the old blob, and runs inside the same memory-bounded scan as
  any other changed file;
- the scan reports it as `refreshed` (and `tier_migrated` for tier moves).

Epoch history: `1` is header-only signatures. A binary that predates the epoch can still read the data
(extra fields are ignored); it treats entries as epoch `0`, so the next new-build scan refreshes them
once more.

## Automatic cleanup

Content-addressed blobs are shared and never rewritten on their own, so a migration orphans some of
them: the `.fm` / `.chunk` / `.rref` blobs of a path that became a document keep the same content hash
as its live `.doc` blob.

- The sweep is tier-aware. A `.doc` blob is live only if some workspace's `doc_files` references the
  hash; `.fm`, `.chunk` and `.rref` blobs are live only if a `files` entry does. Before this, the
  shared stem kept the dead code-lane blobs alive forever.
- It reference-counts against every workspace on the machine, keeps blobs younger than 6 hours (a
  concurrent scan may be about to reference them; `BASEMIND_BLOB_GC_GRACE_SECS` overrides), and takes a
  machine-wide `cache/gc.lock` so two sweeps never build the live set at once.
- A scan that migrated a path, refreshed an extraction, or reset a view for a schema bump runs the
  sweep itself and prints `cleanup: reclaimed N orphaned blob(s), B bytes`. In the daemon the same
  condition triggers a sweep one minute later. The hourly daemon sweep and `basemind cache gc` run it
  too; `cache gc` used to be a report-only no-op.
- A 0.33 binary kept installed beside 0.34 still reads `cache/blobs/v33/`. The sweep keeps that
  namespace while any live basemind process reads it and for 14 days after its last write
  (`BASEMIND_PRUNE_AFTER_DAYS`), then removes it. A 0.33 CLI left unused longer than that finds its
  blobs gone and needs a fresh `basemind scan` before its tools answer again.
- The result is recorded in `gc-state.json` and shown as `last_gc` by `cache stats`; `orphan_blob_count` there is tier-aware and drops to `0` after the sweep.

A second scan after the upgrade is a no-op: nothing is migrated, refreshed or reclaimed, and the blob
set stops changing.

## Clearing and downgrading

`basemind cache clear --component blobs|views|lance|git-cache|telemetry|all` covers every on-disk
component the migration touches; the term index and name dictionaries are memory only. The sweep lock
(`cache/gc.lock`) is an empty file and is removed with the cache root. `git-history.fjall` is only
removed by `all`: the daemon holds it open. `cache clear` refuses while a writer holds the workspace
lock (and `blobs` while the daemon runs), and everything except `git-cache` needs `--yes` off a terminal.

Opening upgraded data with an older binary fails safe. The index extras are ignored, and a binary on
the same schema minor re-maps the files it still treats as code (and drops their document entries).

A binary on an older minor never wipes data a newer one wrote. From 0.34 on, each store checks its
schema on open and refuses a newer one instead of resetting it: the file map, the blobs and the
group index ("index written by a newer basemind (schema N); this binary understands M — upgrade
basemind"), the git history and the LanceDB stores ("… written by a newer basemind … upgrade
basemind"). The memory notes are refused for memory operations the same way. So:

- 0.34 to 0.33 resets and re-extracts: 0.33 predates the check and wipes a view on any schema
  mismatch, as for any schema change. A `basemind.toml` that sets `[analysis] entry_points` or
  `[documents.dependencies]` stops 0.33 from loading at all, so the reset never runs: remove those
  keys first.
- 0.34 and 0.35 write the same blob and file-map format, so 0.34 reads a 0.35 map and keeps
  working: the release minor is not a format. A later release that bumps `BLOB_FORMAT` rewrites the
  map in place, and 0.34 refuses it until you upgrade again (the blobs and the group index are not
  what refuses it, see below). To stay on an older binary across a format bump, give it
  a data directory of its own (`BASEMIND_DATA_HOME=<empty dir>`) and run `basemind scan`, which
  builds every store from scratch there; notes saved in the original data directory are not visible
  from it. `basemind cache clear --component views|lance` clears only the workspace's file maps and
  vector stores, not the group index (`cache/groups/<group>/index.fjall`, `v<minor>/index.fjall` from 0.35 on) or the git history.

Releases share one group directory without sharing a group index. Up to 0.34 the index is
`cache/groups/<group>/index.fjall`; from 0.35 on each minor keeps its own in
`cache/groups/<group>/v<minor>/index.fjall`. The blobs are shared by format instead
(`cache/blobs/v<BLOB_FORMAT>/`), so 0.34 and 0.35 read one blob store while each keeps the group
index it writes. A
newer release's first scan therefore never wipes, rewrites or refuses the index an older release
that is still running reads, and the older one goes on answering from it for every repository the
newer one has not touched. The group lock, the notes and the retrieval stores stay in the group
directory, shared. The daemon's cache sweep reaps the index of an older minor by the rule for a
superseded blob namespace ([Per-version binaries](#per-version-binaries)): not while a process of
that release runs, and not until nothing has been written into it for `BASEMIND_PRUNE_AFTER_DAYS`
days. The 0.34 index (`index.fjall` directly in the group directory) goes the same way, once no
release up to 0.34 runs.

Going back and forth costs re-extraction, never correctness, with one exception: notes saved while
`BASEMIND_DATA_HOME` points at the separate directory stay in it and are not visible after you
switch back, and re-extraction does not restore them. Keep that directory until its notes are
accounted for. The next sweep reclaims what is left.

## Per-version binaries

The plugin launcher keeps one `~/.cache/basemind/versions/<version>/` per release (`XDG_CACHE_HOME`
replaces `~/.cache`) and writes a `.last-used` marker into the directory of the version it starts,
on every launch. On every launch of the current version it removes another version's directory
only when all of these hold: nothing has launched that version for 14 days
(`BASEMIND_PRUNE_AFTER_DAYS` changes the number), no running process was started from it, and no
install holds its lock. It removes none when it cannot read the process list (on Git Bash, MSYS2
and Cygwin that is `ps -W`, with the cache path converted by `cygpath`). A version directory left
under `~/.cache/basemind/bin/` by a launcher up to 0.33 goes by the same rule, judged by the
directory's own age since those launchers write no marker. Install locks and
staging directories of other versions go only after ten minutes untouched, a staging directory
only when the process installing into it is gone. It does not stop processes of other versions:
their sessions and daemons keep running, and a daemon exits on its own once idle.
That cache is a few
tens of MB per version and is not touched by the above.

The blob store follows the same retention. A version reads its own blob namespace
(`cache/blobs/v<schema>/`; releases up to 0.33 read the un-namespaced blobs directly in
`cache/blobs/`), and the blob sweep of a newer version reaps an older one's only when both of these
hold: no live process of that version is registered under the data directory (a daemon in
`daemons/`, of any generation, or a host in `hosting/<pid>`), and nothing has been written into the
namespace for `BASEMIND_PRUNE_AFTER_DAYS` days (default 14; `0` leaves only the first test). A
0.33 daemon still serving another repository through an upgrade therefore keeps its blobs. While a
live process whose namespace cannot be told is registered (a `hosting/<pid>` that names no build, or
a version that does not parse), or while a record in `daemons/` cannot be read, no older namespace
is reaped at all. A daemon record that names no process start (0.33 and earlier) keeps its
namespace for as long as a process runs under its pid. Each
file still goes only once it is older than the blob grace period (`BASEMIND_BLOB_GC_GRACE_SECS`).
A version none of whose processes runs at the sweep keeps its blobs while it has written into them
within the hold; once they are reaped, its next scan re-extracts.

The per-view indexes of releases up to 0.33 (`views/<view>/index.fjall`) are kept only while such
a release runs. The daemon's cache sweep deletes them in a workspace once its repository's group
index exists, except while a daemon of a release up to 0.33 is registered in `daemons/` under
the data directory or a live basemind of unknown build runs, and except in a workspace that is
locked, holds a view a newer basemind wrote, or has notes the sweep could not move to the group's
store. With the cache over its budget, every one left goes, adopted or not, before any workspace
is evicted, under the same exceptions; a skipped one stays while another workspace may be evicted.
They have no hold.

## Adding a new on-disk component (checklist)

A derived index should plug into the same hooks so it upgrades and cleans up like the rest (the grep
trigram bloom, `crates/basemind-engine/src/index/grep_bloom.rs`, is a worked example: a versioned row per file, a missing or
older row reads as "no information" and is backfilled by the next scan):

1. Stamp the component with its own format version and treat a mismatch as "rebuild lazily", never as an
   error. If it is per-file, store the stamp on the `FileEntry` (or the blob) the way `extract_epoch`
   does, so only stale files are rebuilt, inside the bounded scan.
2. If it adds a blob suffix, add it to `BLOB_SUFFIXES` and, when a code-map entry owns it, to
   `CODE_LANE_SUFFIXES` (`crates/basemind-engine/src/store_gc_live.rs`); a doc-tier suffix needs no entry. A suffix in neither
   list is never swept.
3. If it writes under a workspace, add it to `CacheComponent` / `clear_component_in` and to
   `cache_stats` so `cache clear` and `cache stats` account for it.
4. Count anything the pass displaced in `ScanStats` and fold it into `displaced_artifacts()`; the CLI
   scan and the daemon then sweep promptly.
5. A release that adds a blob tier (a new suffix) bumps no format: an older binary lists only the
   suffixes it knows and never reads or sweeps the rest, and this one treats a missing tier as "no
   information" and writes it as files are next scanned. Bump `BLOB_FORMAT` only when the bytes of a
   tier that already exists change shape.
6. A change to what an extractor emits (a `.scm` query under `crates/basemind-engine/src/queries/`, or the pinned
   `tree-sitter-language-pack` version) bumps `EXTRACT_EPOCH`, or a format constant when what is
   written changes shape, and appends a row to `crates/basemind-engine/src/format_guard.manifest`; a unit test fails
   when the queries or the pack changed without a bump.
7. Add a case to `tests/upgrade_from_release.rs` (it skips when no released binary is cached) and a unit
   test next to the new component.
