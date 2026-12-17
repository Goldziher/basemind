# Code navigation

The code tools answer structural questions from the index and return paths, 1-based line numbers
and signatures rather than file bodies. Outline a file before opening it, then read only the
symbol or span you need. Paths are repository-relative with forward slashes.

| Question                              | MCP call                                                                           | CLI                                                                     |
| ------------------------------------- | ---------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| What is in this file?                 | `code_outline {"path":"src/store.rs"}`                                             | `basemind code outline src/store.rs`                                    |
| Where is X defined?                   | `code_symbols {"name":"open_store"}`                                               | `basemind code symbols open_store`                                      |
| Where is X defined under a directory? | `code_symbols {"name":"Config","path":"src/mcp/"}`                                 | `basemind code symbols Config --path src/mcp/`                          |
| Show one symbol's body                | `code_read {"path":"src/store.rs","symbol":"open"}`                                | `basemind code read src/store.rs --symbol open`                         |
| Show a line span                      | `code_read {"path":"src/store.rs","line":120,"end_line":160}`                      | `basemind code read src/store.rs --line 120 --end-line 160`             |
| Where does this text appear?          | `code_grep {"pattern":"cache_root("}`                                              | `basemind code grep "cache_root("`                                      |
| Find code by what it does             | `code_search {"query":"retry with backoff"}`                                       | `basemind code search "retry with backoff"`                             |
| What calls X?                         | `code_refs {"name":"open_store"}`                                                  | `basemind code refs open_store`                                         |
| What calls this one definition?       | `code_refs {"name":"open","path":"src/store.rs"}`                                  | `basemind code callers src/store.rs open`                               |
| What implements X?                    | `code_refs {"name":"Drawable","relation":"implementations"}`                       | `basemind code implementations Drawable`                                |
| What imports module M?                | `code_refs {"name":"tokio::sync","relation":"importers"}`                          | `basemind code dependents tokio::sync`                                  |
| Which files import this file?         | `code_refs {"relation":"importers","path":"src/store.rs","depth":2}`               | `basemind code refs --relation importers --path src/store.rs --depth 2` |
| Which import cycles are there?        | `code_refs {"relation":"cycles"}`                                                  | `basemind code refs --relation cycles`                                  |
| Which definition does this bind to?   | `code_refs {"name":"open","relation":"definition","path":"src/main.rs","line":42}` | `basemind code definition src/main.rs 42 open`                          |
| Which HTTP calls reach this route?    | `code_refs {"name":"GET /users/:param"}`                                           | `basemind code refs "GET /users/:param"`                                |
| Which file is named like X?           | `find_files {"query":"readme"}`                                                    | `basemind code find readme`                                             |
| List files under a directory          | `find_files {"path":"src/mcp/"}`                                                   | `basemind code files --path src/mcp/`                                   |
| List files matching a glob            | `find_files {"path":"src/**/*.rs"}`                                                | `basemind code files --path "src/**/*.rs"`                              |

## Contracts

- `path` filters `code_grep`, `find_files`, `code_symbols` and `code_search` one way: a repository-relative prefix (`src/mcp/`
  keeps `src/mcp/tools.rs`, and `src/mc` also keeps `src/mcp_types.rs`), or a glob over the whole
  path when it holds `*` (`src/**/*.rs`; `*` stays within one segment, `**` crosses `/`). Without
  a `*`, `?`, `[` and `{` are literal, so `app/[id]/` is a prefix. `language` takes the language
  `find_files` lists a file under (`rust`, `python`). `code_search` applies both to the 1,000 best
  candidates of each lane.
- `code_outline` lists a code file's symbols (kind, name, signature, `line` / `end_line`) and its
  imports. Each symbol also carries a `qualified_name` (`Parser::parse` in Rust, `Parser.parse`
  elsewhere), a `span`, a `symbol_id` and `exported`. `span` is `{start_line, start_col, end_line,
  end_col}` over the whole definition from its first decorator or attribute (`line` still names the
  definition itself); lines and columns are 1-based, columns count UTF-8 bytes unless `encoding` says
  `utf16`, and `end_col` is the column just past the last byte. `exported` follows each language's
  own visibility: a Rust `pub` (not `pub(crate)`), a Python name without a leading `_`, an
  `export` in JavaScript and TypeScript, a capitalised Go name, `public` in Java, `public` or
  `protected` in C#. `symbol_id` is 32 hex characters that stay the same across scans and revisions
  while the symbol's container chain, name, kind and parameter types do not change: renaming a
  parameter keeps it, changing a parameter's type (a typed language) or the parameter count (Python,
  JavaScript) changes it, and same-keyed symbols of one file are told apart by their order.
  A SQL object keeps its schema in its `qualified_name` (`public.users`), so `a.users` and `b.users` are
  separate symbols. A definition nested in a function body (a Python `def`, a JavaScript function, a
  Java local class, a C# local function) is a symbol too, with the enclosing definition as its
  `container`. The index also records
  `{lines, params, max_nesting, cyclomatic}` for every function, method, constructor and accessor,
  counted from syntax-tree node kinds by a table per language (Rust, Python and Starlark, Go, Java, JavaScript, TypeScript and TSX, C and C++, C#, shell); any other language reads a generic table of the kinds grammars commonly share, which counts the branch and loop kinds that grammar happens to use. `basemind code outline <path> --metrics` shows them as `metrics` on each such symbol (CLI only; the MCP tool does not advertise the option). A test symbol (a Rust `#[test]`, Java `@Test`, C# `[Fact]`, Python `test_*`
  function or `Test*` class, Go `TestXxx(t *testing.T)`, or a JavaScript/TypeScript function named as
  the callback of a `describe`, `it` or `test` call — `it('adds', adds)` marks `adds`, while an
  inline `it('adds', () => …)` names no definition the outline holds) carries `is_test: true` in
  `code_outline`. A Markdown, config or data file is a document, not code: the call says so and points at
  `code_grep` for exact text and `docs_search` to search by meaning.
- One list decides whether a path is a test: `[scan] test_globs` followed by `[scan.roles] test`. `code deadcode` (a test path is an entry point, not a dead file), `code impact`, `code tests`, `code untested`, `code safe-delete`, `code rename-plan` and the `code_search` test demotion read it, so a test location you configure is honoured by all of them. The default list also names `spec/`, `specs/` and the `*Test.*`, `*Tests.*`, `*_spec.*` and `*_tests.*` file shapes.
- `code_refs` with relation `callers` takes a `symbol_id` as `name` and answers for the one definition it names, as `path` and `line` do (an id beside either is refused). An id names a definition's identity, not its file, so two identical definitions in different files share one: an id naming more than one is refused with each place, and the name with `path` and `line` picks one. Relation `implementations` takes the trait's name, not a `symbol_id`: the index lists implementations by trait name, which same-named traits share. The `definition` of a callers answer, the `definition` a use binds to, and each `implementations` row carry their `symbol_id`, `qualified_name` and `span`. When a file's precise resolver gave up, callers and implementations add the degraded count per reason and the first three paths to `resolution_note`.
- `code_outline`, `code_refs` and `git_log` take `encoding`: `utf8` (default) counts columns in bytes, `utf16` counts UTF-16 code units as editors and the Language Server Protocol do. It changes the reported columns, never which rows are returned; the CLI flag is `--encoding`. A `code_refs` row whose file changed since the scan keeps its byte column, because the index holds no unit offsets for it, and the answer's `notes` says so.
- `code_symbols` ranks the exact name first, then prefix, then substring; `fuzzy` adds fuzzy
  subsequence matches last. `kind` filters by symbol kind.
- `code_read` takes `symbol` (plus `line` or `kind` when several definitions share the name) or a
  `line`..`end_line` span, not both. A body over 128 KiB is cut at a line end and flagged
  `truncated`: read on from `end_line` + 1. `stale` means the file changed since it was indexed
  and was parsed as it is now.
- `code_grep` matches `pattern` literally unless `regex` is true; a regex anchors `^` and `$` at
  every line. A `path` or `language` that no indexed file has is an error, not an empty result. Each hit is a row `<line>: <text>` under
  its `# <path>` and its enclosing `## <symbol>` header, as `rg --heading` groups them.
  `context: N` (0-10) adds the N lines before and after each hit as rows `<line>- <text>`,
  overlapping windows written once, as `rg -C N` prints them. In JSON (`structuredContent`,
  `--json`) the rows are `{"<path>": {"<symbol>": ["<line>: <text>", ...]}}`. The sweep stops
  reading once the files read hold more matches than `limit`; `total` then counts only those
  files and `total_is_partial` says so, and each `next_cursor` page counts on from there. A sweep
  that runs 10 seconds stops the same way: it keeps the matches it found, sets `truncated_reason`
  to `time_budget` and a `notice`, and `next_cursor` resumes at the first file it did not read.
  `skipped_files` counts the files it could not search, and `skipped_reasons` splits them into
  `unavailable` (gone since the scan, or leading out of the repository), `too_large` (past
  `scan.max_file_bytes`) and `unreadable` (opening or reading failed). The first search after a
  start waits for the code map to load, and while a scan runs it reads every file instead of
  using the trigram prefilter; both make it slower than the ones after it.
- `code_search` returns pointers (path, `line` / `end_line`, symbol), not bodies. It reports the
  lanes that ran and `lanes_unavailable` for the ones that did not. A blank `query` is refused as
  `invalid_argument`, not answered as an empty page. It needs a build with the `code-search`
  feature; without it the call is an error naming the feature.
- `basemind code search --near-path <path> --near-symbol <name>` (or `--near-line <n>`) boosts
  the target's own file by five rank positions and the files importing it directly by two; they
  move up that many places, they are not forced to the top. In the vector lane the query
  embedding is pulled half way toward the target's signature and doc (or the covering symbol's),
  and the boost runs after every other stage, each boosted hit carrying
  `evidence: {near: {reason, boost}}` (`same_file` / `direct_importer`). Nothing is dropped.
  `--snippet-lines <n>` (default 0, clamped to 40) adds up to `n` source lines from each hit's
  first line as `snippet`, read from the working tree and counted against `--max-tokens`, so a
  small budget keeps fewer hits; a file edited since the scan gets no snippet, since the indexed
  line span no longer describes it. Both are engine and CLI parameters; the MCP `code_search` tool
  does not advertise them because its schema sits at the `tools/list` byte ceiling (a call passing
  them is refused as an unknown argument).
- `[code_search.signal_rerank] enabled = true` (off by default) reorders the fused hits by pure
  path and kind signals, in rank positions: a definition chunk moves up 2, a test path down 3, a
  generated or vendored path down 5, and each directory level past four down 0.5 (at most 3).
  Nothing is dropped, and it runs after the cross-encoder when that is on. `debug = true` adds a
  `signals` object to each hit with what each signal contributed. The in-degree signal over resolved
  call edges (`search::graph_signals`: a site counts 1 when `same_file` or `imported`, 0.5 when
  `name_unique` or `path_match`, 0.1 when `name_only`; the bonus is the logarithm of the weighted
  count, at most 3) is fed from the call graph: the stage counts, with one pinned `code_refs`
  callers query each, the call sites of the first 20 hits that are definitions (at most 100 sites
  each) and adds the bonus. A later hit, or one whose callers cannot be read, contributes zero,
  and `debug = true` shows the `in_degree` contribution beside the others. Whether the signal
  stays is decided by `admin eval` on the pinned corpus.
- A `code_search` query of eight or more terms with no function word reads as a bag of keywords:
  the answer carries `query_advice` suggesting one search per concept.
- `code_refs` matches the whole identifier: `bar` finds `Foo::bar()` and `bar()`, not `bar_baz()`.
  `match: "substring"` widens it. Each call site carries a `resolution` grade; see
  `basemind manual resolution`.
- `code_refs` with a `METHOD /path` name (`GET /users/:param`, any parameter syntax) lists the
  HTTP calls with a literal URL that reach that route, graded `path_match`; with `path` pinning a
  route symbol (again in any parameter syntax) it lists that route's calls. With `path` pinning a
  handler, its callers add the routes naming it and the calls reaching them; a route in another
  file is `ambiguous` when more than one file defines the handler's name. `relation: "definition"`
  with the call's own `METHOD /path` (its row's `callee`) and its `line` returns the route it
  reaches; the file must be unchanged since the scan. A URL built from variables is out of reach.
- `code_refs` `importers` with `path` and no `name` walks the file-level import graph: the files
  importing that file, grouped `by_depth`, `depth` hops out (default 1, at most 5). `cycles` lists
  the import cycles, smallest first; with `path`, only that file's own. Both report per-language
  coverage, and a language without an import resolver is reported as not analysed, never as having
  no importers or no cycles. `unresolved_languages` names those languages, `no_imports` names the
  resolved languages whose files carry no import row, and `skipped_files` counts the files the graph
  read no import of. Type-only imports and Rust `mod` declarations are left out.
- `find_files` covers code, documents and every other file git tracks; a query with one typo still
  finds its file. `min_lines` lists code files of at least that many lines, largest first, as `{"<path>": <lines>}`.
- `changed` on `code_grep`, `code_symbols`, `code_refs` (call sites), `find_files` and
  `code_search` keeps only the files a change touched: a revision's merge base with `HEAD` diffed
  against the working tree (`""` means `HEAD`: the uncommitted changes; `main` is the branch's own
  changes since it left `main`), `A..B` diffed tree to tree, or `A...B`, what `B` changed since its
  merge base with `A` (`main...HEAD+importers`). Append `+importers` to add the files importing
  them. `code_search` ranks within the scope's files, so the best match in a change is found however
  many better matches the rest of the repository holds; the vector lane asks the store for the
  scope's contents in chunks of at most 2,000 and merges the per-chunk rankings, so a scope of
  any size is ranked within itself, with no overfetch and no cut-off depth.
  The response counts the files in scope as `scope_files`; an empty scope is a result, an unknown
  revision an error. A changed file in a language no import resolver reads, or in a language whose
  files carry no import row, has importers that are unknown, not none: `+importers` adds none for it
  and the response lists the language under `scope_importers_unknown`.

Shell and Terraform files carry relations too. A shell `source` or `.` with a literal path is an
import row (`source "$DIR/lib.sh"` has no literal and none), and every simple command is a call, so
`code_refs` callers of a function finds the scripts that run it. In HCL and Terraform, a `var.`,
`local.`, `module.`, `data.<type>.` or `<type>.` resource-address reference is a call on the block it
names (`var.region` is a use of `variable "region"`), and a module `source` with a relative path is
an import row. Both have a file-import resolver: a shell `source ./lib.sh` is an edge to the script
(tried beside the importer, then from the repository root; a path under `/` or `~` is external), and a
module `source` is an edge to every `.tf` and `.tofu` file of the directory it names, so `importers`
and `cycles` see them. C#, Kotlin, Scala, PHP, Ruby, Lua, Swift and Solidity have file-import resolvers too. C#,
Kotlin and Scala resolve an import to the files declaring the namespace or package (and, when the
imported type is known, only the file declaring it), indexed from each file's L1 `namespace` /
`package` row. PHP first maps a `use` through the PSR-4 roots of the nearest `composer.json`, then
through the same namespace index. Ruby resolves `require_relative` beside the importer and `require`
under `[code_intel] ruby_load_paths` (`["lib"]` by default); a `require` matching nothing there is a
gem, not an unresolved file. With the `code-intel-ruby` feature, constants resolve across files through Zeitwerk's
mapping (`Foo::BarBaz` is `foo/bar_baz.rb`) under `[code_intel] ruby_autoload_paths` (see
[resolution](resolution.md)). Lua resolves a `require("a.b")` with a literal name to `a/b.lua` or
`a/b/init.lua` from the repository root; a `.luarc.json` `runtime.path` replaces those templates, and
each `workspace.library` directory adds its own (a template outside the repository is ignored, and a
`require` matching no file is a rock or the standard library, so external). With the `code-intel-lua` feature, Lua name uses bind through the EmmyLua analyzer
(`[code_intel] lua_resolver`, `emmylua` by default, `locals` for tree-sitter scope binding only):
locals, upvalues, parameters and the globals a file defines resolve to their declarations, and a file
the analyzer cannot take falls back to `locals`. Swift maps `import Foo` to the directory of the `Foo` target in the
nearest `Package.swift` (`Sources/Foo`, or its `path:` argument), and to external when no manifest
declares it. GraphQL (`.graphql`, `.graphqls`, `.gql`; feature `code-intel-graphql`, in `code-intel` and
`full`) binds across the files of a schema root, parsed with `apollo-compiler`: a named type used in
a field, argument, variable, interface, union, fragment type condition or `extend type`, and every
applied directive, resolves to its definition; in an operation or fragment, each field selection
resolves to the field of the type it is selected on (starting at `Query`, `Mutation` or
`Subscription`), each argument name to the argument definition and each `...Fragment` to its
fragment. A file's root is the deepest `[code_intel.graphql] schema_roots` directory containing it,
else the nearest ancestor holding a `graphql.config.*`, `.graphqlrc*` or `codegen.yml`, else one
holding a `schema.graphql` or `schema.graphqls`, else its own directory. `[code_intel]
graphql_resolver = false` turns it off. A root over 2000 files or 32 MiB is left to tree-sitter, and
a file the parser rejects is reported as degraded; definitions before its syntax error still bind.
Solidity resolves each `import` to its file: a `./` or `../` path beside the importer (one
no indexed file matches is unresolved), otherwise the longest matching remapping of the nearest
`remappings.txt` or `foundry.toml` (`[context:]prefix=target`, and `remappings` of the `default`
profile), then the path under the project directory, the project's library directories (`libs`, `lib`
and `node_modules` by default, also through Foundry's `<library>/src/` layout) and the `node_modules`
of the importer's directory and each ancestor; a path none of them holds, and any URL, is external.
Changing a remapping re-stitches the importers it governs. References inside a Solidity file bind
through Slang's binding graph (see [resolution](resolution.md)) when the build has
`code-intel-solidity` and `[code_intel] solidity_resolver` is `"slang"` (the default); otherwise they
are tree-sitter name matches. SQL carries relations too: a query, view or function body is a call site on
each table it reads or writes (`FROM`, `JOIN`, `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`), and
`ALTER` and `DROP` use the object they name. The callee is the object reference as written, schema
included, so `code_refs a.users` lists the views and statements that touch `a.users` and none of
`b.users`; a `WITH` binding is not a use of a table of the same name.

## External indexes

A language's own indexer can supply compiler-grade definitions and references. The table is off by
default and nothing runs until it is on:

```toml
[code_intel.external_indexes]
enabled = true          # master switch; default false
auto_detect = false     # with no [[index]] entries, use the artefacts basemind finds
run_indexers = false    # operator-only: `scan --external-indexes` may run each `command`
max_commits_behind = 50 # an older index is reported stale; its fresh documents are still used
stage_timeout_secs = 300

[[code_intel.external_indexes.index]]
path = "index.scip"     # repo-relative or absolute; a glob uses the newest match
format = "scip"         # scip | hiedb | indexstore
languages = ["go"]      # optional filter
max_mb = 2048           # a larger file is skipped with a warning
```

`basemind doctor` lists the artefacts it finds (`index.scip` and `*.scip` at the root and under
`.scip/`, `build/` and `target/`; `*.hiedb`; SwiftPM index stores) and, per indexer family, whether
the indexer is on `PATH` (with its version), which build inputs exist (`go.mod`,
`compile_commands.json`, `pom.xml`, ...) and the command that would produce an index. It runs no
build. A configured index that is missing or over its `max_mb` is a warning, not a scan failure.
`run_indexers` and each entry's `command` and `args` are read only from the operator's settings: a
repository's own `basemind.toml` cannot set them.

With the `code-intel-scip` feature the index's definitions and references replace the per-file
engines' edges for the uses it covers; every other use keeps the engines' edges. A document whose file
changed after the index was built is ignored (its recorded text, or its modification time and a
sample of its definitions, must still match), so an edit never leaves an edge on a wrong span.

The freshness sample compares the text at a definition or use with the last name of its symbol. Some
indexers anchor a symbol on text that does not spell it, so those occurrences are not read as a
mismatch (the indexer is identified by the scheme of its symbols):

| Indexer       | Command                                          | Unspelled at a use                                                                                                             |
| ------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ |
| `scip-go`     | `scip-go --output index.scip` (module root)      | none                                                                                                                           |
| `scip-clang`  | `scip-clang --compdb-path=compile_commands.json` | `operator...`                                                                                                                  |
| `scip-java`   | `scip-java index` (Java, Kotlin, Scala)          | Kotlin operator conventions (`invoke`, `get`, `iterator`, `componentN`, ...); Scala `apply`, `unapply`, `unapplySeq`, `update` |
| `scip-dotnet` | `scip-dotnet index <solution or project>`        | `op_*`, indexer `Item`; `.ctor` and `.cctor` at definitions too                                                                |
| `scip-ruby`   | `scip-ruby --index-file index.scip`              | `initialize` (a `new` call)                                                                                                    |
| `scip-dart`   | `dart pub global run scip_dart .`                | `call`                                                                                                                         |
| `scip-python` | `scip-python index . --project-name <name>`      | dunder methods (`__init__` for `Foo()`)                                                                                        |

Each indexer needs a toolchain and a build that succeeds; `doctor` lists the binaries missing from
`PATH` per family: `go` (scip-go), `node` (scip-python, scip-typescript), `java` (scip-java), `dotnet`
(scip-dotnet), `dart` (scip_dart, run as `dart pub global run scip_dart .`), `ghc` (hiedb). The index
lands in the directory the command runs in (`index.scip`); a partial index is normal when part of the
build fails, and documents it lacks keep the per-file engines' edges.

### scip-clang and scip-ruby

`scip-clang` reads a compilation database. `scan --external-indexes` uses `compile_commands.json` at
the repository root, else the one CMake leaves in `build/` (`--compdb-path=build/compile_commands.json`).
With neither, a project that has `CMakeLists.txt` and `cmake` on `PATH` gets one written by a configure
step (`cmake -S . -B build -DCMAKE_EXPORT_COMPILE_COMMANDS=ON`; nothing is built), and any other project
is skipped with the fix: record one with `bear -- <your build command>` or name the file with
`--compdb-path=<path>` in the entry's `command` and `args`. `doctor` lists the same prerequisite under
`indexers` as a warning, with the fix, before any scan.

`scip-ruby` takes the files to type-check from `sorbet/config`. With one, the preset is
`scip-ruby --index-file index.scip`; without one it adds `.` (`scip-ruby --index-file index.scip .`).
Add `sorbet/config` (`--dir=.`, `--ignore=` for vendored code) to choose the files. `doctor` warns
when a Gemfile project has none.

The tested releases are pinned in `intel::external_index::release`: scip-clang `v0.4.3` and scip-ruby
`v0.5.1`, each with the assets `<binary>-arm64-darwin` and `<binary>-x86_64-linux` and a SHA-256.
Install the binary from the upstream release (or `gem install scip-ruby`) and put it on `PATH`. A
download planned from the pin follows `docs/network.md`: `BASEMIND_OFFLINE=1` refuses it, a mirror
replaces the GitHub host (`<mirror>/<binary>/<version>/<asset>`), and an asset whose digest is not
pinned is never fetched.

`scripts/hardening/measure_external_index.sh <corpus> <clang|ruby>` scans a corpus with the index and
prints the coverage rows, the edges ingested, wall time, peak RSS and a 60-edge sample to grade by hand.

### Haskell and Swift

Two compiler indexes that are not SCIP are read through their own tools, which must be on `PATH`;
basemind links no SQLite and no `libIndexStore`. List them with the matching `format`:

```toml
[[code_intel.external_indexes.index]]
path = ".hiedb"
format = "hiedb"        # read with `sqlite3 -readonly`; languages default to haskell

[[code_intel.external_indexes.index]]
path = ".build/default/index/store"
format = "indexstore"   # a directory, printed with `c-index-test core -print-record`; languages default to swift, objc
```

- Haskell: build with `-fwrite-ide-info -hiedir=.hie` (cabal or stack `--ghc-options`) and run
  `hiedb -D .hiedb index .hie`. A use is joined to its definition by the `refs`, `defs` and `mods`
  tables (those `hiedb` creates; a generated use is left out); GHC columns are characters.
- Swift and Objective-C: build with `swift build -Xswiftc -index-store-path -Xswiftc
  .build/default/index/store`, or point `path` at Xcode's `DerivedData/.../Index.noindex/DataStore`.
  A reference binds to the definition occurrences of its USR (the declarations when none is indexed);
  columns are bytes.

The adapters' tests run on synthetic fixtures under `tests/fixtures/external_index/`; the `hiedb`
schema and the `c-index-test` text format are taken from the tools' sources and are not yet checked
against a database or dump from a real toolchain.

- Both follow the freshness rule of SCIP documents: a file modified after the index was built
  contributes nothing, so an edit never leaves an edge on a wrong span. A name defined outside the
  indexed files (a package or framework) yields no edge. The `languages` of an entry decide which
  files lose earlier index edges when the index no longer has one for them.

### Running the indexers

`basemind scan --external-indexes` runs each configured entry's indexer in the repository root before
the scan, so the scan reads what they wrote. It needs `enabled = true` and `run_indexers = true` in
the operator's settings (a repository's own `basemind.toml` cannot set them, nor an entry's `command`
and `args`), and it never runs from the daemon or from a plain scan. An entry with a `command` runs
it; an entry without one runs the preset of its family when the preset writes the entry's `path`
(`index.scip` for the SCIP indexers, `.hiedb`, `.build/default/index/store`). Each run is capped by
`indexer_timeout_secs` and the entry's `max_mb`, its output goes to `<path>.basemind.log`, and the commit
it was built from is recorded in `<path>.basemind.json`, which `max_commits_behind` reads. A failing
indexer is reported and does not stop the scan.

The index stage runs at the end of every scan's resolve phase, including a scan that changed no file, so a
rebuilt index is read. Each ingest leaves a record (the index's size, mtime, edge digest, the entry's
`languages` and the resolver epoch, with the counts it gave); a scan that changed no file and finds the
same record leaves the index untouched, because its edges are still in place. A scan that resolved any
file reads every index again. The file watcher reads an index again when a batch names its file (or a file
inside a store directory), after re-resolving the batch's files. The commit distance behind
`max_commits_behind` is counted from `HEAD` in the repository's history; a sha the clone does not have is
an unknown distance, not a stale index.

`index_status` lists each index in `external_indexes`: its `path` and `format`, `state` (`ingested`,
`failed` or `skipped`; absent when it was never read), a `note` (why it was skipped or failed, or how far
behind `HEAD` it is) and the `documents`, `edges`, `stale` and `dropped` counts of its last ingest.

`scripts/grade_external_index.py` runs an installed indexer over a corpus, ingests it and
samples 60 edges for manual precision grading.

## Failures name their fix

An argument a tool does not take is refused with a did-you-mean and the accepted list. A failure
the caller can fix is a result with `isError` whose text says what to do: a document path points at
`docs_search`, an unindexed file at `index_rescan`, a missing file at `find_files`, a name several
definitions share lists each of them so you can add `line`.

## CLI-only analyses

These read the index (the daemon answers them when one runs) and have no MCP tool:

- `basemind code impact <target>` lists the files that depend on a file (`path` or `path:line`), on
  a symbol's defining files (`--symbol`), or on a change (`--diff <rev>`, `--diff A..B`, `--diff A...B`,
  `--changed` for the uncommitted changes), transitively through the import graph up to
  `--depth` levels (default 1, at most 5), each with its depth and whether it sits in a cycle. It
  also lists the files the target imports (`dependencies`). For a symbol it adds `callers`, the
  call sites that reach it, followed up to `--depth` hops, and `calls`, what its body calls. Every
  caller says how it was established: `same_file` or `imported` (`proven`, bound to the definition
  by the resolution facts), `name_only` (a callee named alike), `name_unique` (named alike, and the only
  definition of the name) or `path_match` (a call by a literal route path), the last three listed
  and never proven; only `name_unique` is followed, and only with `--follow-name-unique`. Call sites that bind to
  another definition are not callers and are left out. `coverage.resolution_degraded` counts, per
  reason, the files whose precise resolver gave up, with the first three paths: a call set that is
  name-only for one of them is not proof that nothing calls the target. The scan summary prints the
  same counts, so a scan that degraded a file says so on its own.
  `--symbol-path <file>` (with `--symbol-line <n>` for two definitions of one name in a file) pins
  a symbol target to that one definition, so only its callers are listed; a plain name targets every
  definition with that name, up to 256, and `targets_truncated` says when more exist. Each caller
  row's `holder` gives the file, name, first line, kind and `symbol_id` of the definition holding the site;
  `--symbol <symbol_id>` pins that one definition, so the next hop is the same query as the `--symbol-path`
  and `--symbol-line` form (a `symbol_id` is resolved from a map of the indexed outlines, built once per
  index generation and reused until the index changes); two identical definitions in different files share an id, which is refused with each place, and the
  name with `--symbol-path` and `--symbol-line` picks one.
  Each impacted file (an importer reached or a file holding a caller, targets excluded) is counted
  once in `impacted_files` and in its `buckets` count: `prod`, `config`, `test` or `external`
  (vendored or third-party code), judged from the path. `order` lists what to change first: the
  targets, then the impacted files nearest first, prod before config before tests before external
  code. `--fail-above <n>` exits 1 for CI when `impacted_files` exceeds `n`; a report from an index
  that is not ready exits 1 instead of passing.
  `--diff A..B --symbols` (or `A...B`) adds `changes`: the symbols the two revisions differ in,
  read from the revisions' git objects, so the answer is the same whatever the working tree holds.
  Each symbol is `added`, `removed`, `signature_changed`, `body_changed`, `format_only` (only
  comments and whitespace differ) or `moved` (its file was renamed and its text is the same), with
  its line span on each side, a stable `symbol_id`, its `container` (the qualified name of the symbol
  holding it) and the diff hunks that overlap it; `base` and `head` name the commits. A file git
  pairs with a rename is one `renamed` entry in `files` naming its `old_path`, and its symbols pair
  across the rename. Changed files in a language with no outline are listed by extension in
  `unresolved_languages`. Each symbol also carries `dependents`, read from the index of its own
  revision: `side` is `head` for a symbol present at head and `base` for a removed one, `revision`
  names the commit that index holds, and `callers` (file and line), `importers` (the files importing
  the defining file) and `tests` (the caller and importer files with the `test` path role) follow;
  a caller or importer list stops at 200 entries and `truncated` says when it did.
  File content behind those indexes comes from the revision's git objects, never the working tree, so
  a dirty work tree changes neither the lists nor `revision`; the answer says in `notes` that the
  work tree is dirty. A revision whose index is absent is named in `notes` with the `basemind scan
  --rev <sha>` call that provides it. A revision view is scanned for content and holds call sites
  but no resolved import edges, so importers of removed symbols are listed only when that index has
  them, which `notes` says. A renamed symbol is one removed and one added. A diff against the
  working tree is refused.
- `basemind code cycles` lists import cycles, smallest first, each with an import chain that closes
  it; `--path` narrows to a file or directory and `--max-size` drops larger cycles.
  `basemind code cycles --check <from> <to>` says whether `from` importing `to` would close a cycle.
  `--fail-on-cycle` exits 1 for CI when the list holds a cycle. A cycle among Rust modules of one
  crate, which the compiler accepts, fails it only with `--strict`; a report from an index that is
  not ready exits 1 instead of passing.
  Both commands take `--include-type-imports` and `--include-module-decls` to follow type-only
  imports and Rust `mod` declarations too. `code cycles` also takes `--include-package-edges` to follow
  the implicit edges between the files of one Java package, which it leaves out by default because every
  file of a package reaches every other; importer and impact answers always follow them.
- `basemind code explain <target>` briefs one symbol, file or `path:line` (the innermost definition
  holding that line) in one answer. A symbol gets its definition (line span, signature, the doc
  comment above it, across attributes and decorators), its body when it has 60 lines or fewer, its
  callers with their resolution, the names its body calls (macro invocations are not calls), the
  files importing its file and the last 5 commits that changed it. `--depth 2` or `3` adds the
  callers of those callers, following only call sites proven to bind (`same_file` / `imported`), so
  a language without resolution facts gets none. A file gets its outline, the files it imports and
  that import it, the calls into and out of it grouped by file, its hotspot row and rank, its last 5
  commits and the authors of its last 20. The outline, callers, callees, importers, imports, calls
  and `also_defined` lists hold `--limit` rows (default 20). The answer stays within `--max-tokens`
  (default 6000): the body, then the longest lists, then the doc, signature, hotspot and notes are
  cut, and a briefing that still does not fit is refused with the smallest budget that does. Every
  cut section is listed in `truncated_sections` with the call that continues it. `--sections` picks
  sections and `--no-code` leaves the body out.
- `basemind code safe-delete <symbol>` checks what deleting every indexed definition of a symbol
  breaks, from the direct call sites `code impact` grades. Call sites bound by the resolution facts
  (`same_file`, `imported`) are sorted into production and configuration code (`callers`), tests
  (`test_callers`) and vendored or external code (`other_root_callers`); a site that only shares the
  name is listed under `unverified` and is not breakage. The `verdict` is `unsafe` when any proven
  site exists, `safe` when none does, and `unverified` whenever it cannot be trusted: name-only
  sites, a call-site list cut at its limit, an index that is stale, building or empty, or a resolve
  pass that has not covered the index. Nothing is written.
- `basemind code rename-plan <symbol> <new-name>` lists the edits a rename needs: every definition
  and every proven call site, by path and line. Name-only sites are `unverified` and left out of the
  edits, `collisions` lists definitions of the new name in a file the rename touches, and `complete`
  is true only when nothing is unverified, cut short or pending. The plan is never applied.
- `basemind code signature-check <symbol> <new-signature>` compares the indexed signature of every
  definition with the one you intend (whitespace aside) and, when it differs, lists the proven direct
  call sites it would break (`callers`, `test_callers`, `other_root_callers`). Name-only sites are
  `unverified` and never breakage. The `verdict` is `breaking` when a proven site exists, `no_callers`
  when the signature differs and nothing calls it, `unchanged` when every definition already has that
  signature, and `unverified` whenever it cannot be trusted: name-only sites, a cut call-site list, a
  definition without an indexed signature, or an index that is stale, building or empty. The
  comparison is textual, so a differing signature breaks every proven caller; implementors of an
  interface method are not listed. Nothing is written.
- `basemind code context "<task>"` returns the working set for a task in one call, packed under a
  token budget (`--token-budget`, default 6000). A hybrid search picks up to 10 seeds
  (`--path` narrows it to a path prefix); the top three seeds are expanded one hop to the
  definitions holding their call sites, graded by how the site resolved (a site that binds
  elsewhere or to nothing indexed is left out), and to the definitions their bodies call that the
  resolution facts bind. Fidelity is graded by rank: the top three seeds carry their source (200
  lines at most, and only while it costs at most half of what is left of the budget), the next five
  seeds and the callers their declaration line, everything else a pointer. When the budget runs
  out an item gets the next lower fidelity, and an item that fits at none, with every item after
  it, is left out: the answer sets `budgeted`, `truncated`, `truncated_reason: token_budget` and
  `omitted`. `--estimate` reports the size and the fidelity each item would get without reading
  any source. The answer's `etag` hashes its items; pass it as `--if-none-match` and an unchanged
  pack comes back as `unchanged` with no items. While the index is not settled the answer carries
  the lifecycle `notice` and no `etag`. CLI only, and it needs a build with the `code-search`
  feature. `--symbol <name>` seeds the pack with the definitions of that exact name instead of
  the search (the task may then be left out), so a caller who already knows the entry point skips
  the search step; the coverage line names `symbol` as the source of the seeds. `basemind admin eval`
  scores the command with the `context` task kind: the task's `args` are the command's
  (`symbol` or `task`, `token_budget`), the answer's items are read as `path:line` and scored for
  recall of the gold definitions, and the response tokens are charged against the manual sequence
  (search, outline, read) in the task's `baseline`; one task per budget gives recall and tokens per
  budget.
- `basemind code path <from> <to>` finds how one definition reaches another. Both are a symbol name
  (`name`, `Type::name`) or `path:line`. It searches the call graph from both ends, one hop at a
  time, following only edges the index proves (`same_file` or `imported`), and lists up to
  `--routes` (default 3, at most 10) shortest routes of at most `--max-depth` calls (default 6, at
  most 12); each step carries the grade of the call into it. When no route exists, `unreachable`
  says why: `boundary` lists the calls the search did not follow, those that link the two sides
  first (a `name_only` binding, a `dynamic_dispatch` call on a receiver the resolver did not bind,
  or an `external` symbol outside the index); `closed` means every reached definition's calls were
  followed and none leads across; `search_bound` means the search stopped first. `truncated_reason`
  is `depth`, `scan_cap` (300 definitions read) or `limit` (a definition has more call sites than
  were read), and then a missing route is not proven. A language without resolution facts has no
  proven edges, so its routes come back as boundaries.
- `basemind code deadcode` reports files no entry point reaches through the import graph,
  definitions whose name nothing else in the indexed code spells, and imports that resolve to
  nothing, each with a confidence tier (`high`, `medium`, `low`) and its reason, plus a coverage
  note per language. Entry points are the build manifests' targets, the `<script>`s of a package's
  `index.html`, each language's conventions (tests, examples, benches, build scripts, `__main__`,
  Go `package main`, Java `main` and JUnit tests, Django and Celery modules, framework routes) and
  the globs listed in `[analysis] entry_points` of `basemind.toml`. Exported names are not reported:
  Rust `pub` in a library crate, Go capitalised outside `package main`, a JS `export` a package's
  `main`, `exports`, `source`, `module` or `types` reaches, Python names in `__all__`, Java
  `public` and `protected`. Other exports are reported at a lowered tier: a JS `export` no package
  publishes is at most `medium`, a public Python name in a module without `__all__` at most `low`,
  and a Rust `pub` item of a binary crate is judged like any other. A name spelled only in comments
  is `medium`, only in strings `low`; dispatch, decorators and attributes lower a tier and say why.
  A finding is a lower bound on use, never proof of none: definitions are judged by name over the
  indexed code, so a name another identifier spells counts as used. For JavaScript, TypeScript, TSX,
  Python and Java the resolved references decide first: a definition none binds to is `medium` while
  other identifiers spell its name, and the reason counts them; a file without resolution facts, or a
  report made while the resolve pass is unfinished, keeps the name judgement. Definitions are judged
  for Rust, Go, Python, JavaScript, TypeScript, TSX, Java, C#, Kotlin, Scala, PHP, Ruby and Swift
  only; a decorator (Python, JavaScript,
  TypeScript) or an annotation (Java) lowers a tier to `low` and is named in the reason;
  `symbols_not_judged` lists the indexed languages whose definitions are not judged, and `coverage`
  gives each language's analysed kinds and what the analysis cannot see.
  `--path` narrows to a file or directory, `--kind files|symbols|imports` to one kind, `--tier` sets
  the lowest confidence listed, and `--limit` caps each list (default 100). `--fail-on-dead-code`
  exits 1 for CI when a `high` finding is reported, or one at `--tier` when given: `low` means
  "check before deleting", and most languages put live code there. A report that could not judge a
  requested kind in full (the index is not ready, the resolve pass is unfinished, no import resolver
  in this build, unreadable files) lists why under `incomplete`, and the gate exits 1 on it instead
  of passing.
- `basemind code tests <target>` lists the test files that reach a file (`path` or `path:line`), a
  symbol (`--symbol`, or a name that is no file) or a change (`--diff`, `--changed`), through the
  import graph and the call sites `code impact` walks, five levels unless `--depth` says less. A test is a file
  whose path or name marks one (a `tests` directory, `test_x`, `x_test`, `x.spec`). Each carries its
  route (`import` or `call`), the grade of the weakest edge on it (`imported`, `same_file`,
  `path_match` or `name_only`; only the first two are proven), the `evidence` that ties it to the
  target (`import`: a resolved import route; `name_call`: a call site naming the target;
  `co_change`: a commit in the git-history index's 90-day window changed the test file and a target
  together, present only when that index answers for HEAD; `name_convention`: the file is named
  after the target's file, as `foo_test.rs`, `test_foo.py`, `foo.test.ts` and `FooTest.java` are for
  `foo`), its framework and a command that runs
  it, and `run` lists the distinct commands. Frameworks are cargo, pytest, go, rspec and, for
  JavaScript and TypeScript, vitest or jest as the root `package.json` names them.
- `basemind code untested` lists the symbols of production files that no test file reaches through
  the import graph, the most imported first. `fan_in` is the number of files importing the symbol's
  file; reach is judged per file, so a symbol in a file a test imports counts as reached, and unit
  tests inside a source file are not told apart. `--path` scopes the report and `--limit` bounds the
  list (default 100, at most 10000); `tested_files`, `untested_files` and `untested_symbols` cover all.
- `basemind code contracts` links the gRPC services of the indexed `.proto` files to the generated-stub
  clients that call them, by canonical contract id: `grpc::pkg.Svc/Method` (`grpc::Svc/Method` for a
  file with no `package`). A client is a Go `New<Svc>Client`, a Python `<Svc>Stub`, a TypeScript or
  JavaScript `new <Svc>Client`, a Java `<Svc>Grpc.new*Stub(..)` or a Rust `<Svc>Client::new(..)` in a
  file that then calls the method by its name (a lower-cased first letter, as a JavaScript or Java
  stub spells it, and snake case, as a Rust stub does, included); generated code (`*.pb.go`,
  `*_pb2_grpc.py`, `*_pb.ts`, `*Grpc.java`, ...) is not a client. The call and the stub are paired by
  file, not by receiver, since the index holds no receiver types: a method of another receiver with
  the same name in such a file is linked too. The report lists the links with the evidence path and
  line of both sides, `rpc`s no call reaches (with the files that build a stub of their service), stub
  clients whose service no indexed `.proto` file declares (only in a file importing a `grpc` or
  `tonic` module), and calls that match the methods of more than one contract, listed with every
  candidate and never resolved to one.
  Message topics are linked the same way under the id `topic::<name>`: a producer is a string literal
  handed to `send`, `publish`, `Publish` or `produce` of a Kafka-style or NATS-style client (or the
  first argument of `ProducerRecord`), a consumer one handed to `subscribe`, `Subscribe`,
  `QueueSubscribe`, `KafkaConsumer(..)` or `@KafkaListener(topics = ..)` (only the first topic of a
  listener list is read). `topic_links` lists the topics with both sides and their evidence,
  `orphan_topic_producers` the topics produced to and never consumed, `orphan_topic_consumers` the
  topics consumed and never produced, and `ambiguous_topics` the wildcard subscriptions (`orders.*`,
  `orders.>`), each with the produced topics it matches and never linked to one. A name that is not a
  plain literal (a variable, a format string) is skipped and counted in `counts.dynamic_topics`.
  Only files that import a Kafka, NATS, AMQP or pub/sub module or call one of those methods are read.
  Contracts across `extra_roots` or other workspaces are not matched. `--check` leaves the links out
  and exits 1 when any orphan or ambiguous match, gRPC or topic, is listed; `--path` scopes the
  findings to a file or directory and `--limit` caps each list (default 100).
- `basemind code migration check [name]` counts the remaining uses of the old forms each rule of
  `.basemind/migrations/<name>.toml` names (a `call`, `import`, `identifier` or `text` pattern),
  per rule and file, with the share migrated and the progress across runs; the history is kept in
  the workspace cache directory, never the repository. `--fail-on-remaining` exits 1 while an old
  form remains, for CI; `--ranges` gives each file's uses as merged spans (5 lines of context), each
  one `code read --line A --end-line B`.
- `basemind code chunk` fetches one semantic-search chunk body by path.
