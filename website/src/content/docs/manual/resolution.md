---
title: Reference resolution
description: "What the resolution grade on a reference means, and when to trust the total."
---

This page is the same text as `basemind manual resolution`, which a binary prints offline.

`code_refs` finds call sites by name, then grades each one by what it is known to bind to. The
grade refines a result set; it never shrinks it. A call without `resolution` lists every call site
whose callee is the name, graded, so `total` stays a sound count of candidates.

A call site is a use of the name, not only a call expression: TypeScript and TSX `new Widget()`, `new ns.Widget()`
and `super(..)`, TSX component elements (`<Tile />`, `<ui.Tile />`; a lowercase element such as `<div>` is not
one), Java `new Foo()`, `new Outer.Inner()`, `Widget::build`, `this::m` and `Type::new`, Go generic calls
(`Make[int](3)`), and TypeScript tagged templates (``tag`x${1}``, a call site for `tag`).
Other languages and constructs are matched as plain calls only.

Each call site carries `resolution`, one of:

| Value | Meaning |
|---|---|
| `same_file` | Binds to a definition in the same file. |
| `imported` | Binds through an import to a definition in another file. |
| `scope_resolved` | Binds to a local binding that is not an indexed definition: a variable, a parameter, or an import whose target is not indexed. |
| `elsewhere` | Checked against the definition pinned with `path`, and binds to another one. |
| `name_only` | No resolution facts for the site: matched by name alone. |
| `name_unique` | Matched by name alone on a pinned-definition (`path`) page, and the index holds exactly one definition of the name: the site can only call that one, though nothing proves it does. |
| `external` | No resolution facts, and the index defines no symbol of the name. |
| `path_match` | An HTTP call linked to a route by its method and normalized path. |

A page names its most common grade once as `resolution_default`, and a row leaves its own out when
it is that one; a page with no `resolution_default` is all `name_only`. `resolution_counts` gives
the rows per grade, before any filter.

- **Callers of one definition.** Add `path` (and `line` when several definitions in the file share
  the name): the answer carries that `definition`, and `resolved_total` counts the hits proven to
  bind to it. When resolution could not run, `resolved_total` is absent and `resolution_note` says
  why: `unsupported for <language>`, `no resolution facts for this file`, or
  `no resolution facts for this definition`. Only call sites in files of a language that can call the
  definition are listed (JavaScript, TypeScript and TSX are one family, as are C, C++ and Objective-C,
  and Java, Kotlin and Scala; every other language is its own), so a Go definition lists no Python
  call of the same name. The rows are ranked `same_file`, `imported`, `path_match`, `name_unique`,
  `scope_resolved`, `name_only`, `elsewhere`, then by path and line, and paged by offset: a page is a
  prefix of a longer one and `total` is the same on every page.
- **Precision on request.** `resolution` filters rows by grade, comma-separated:
  `{"name":"open","resolution":"same_file,imported"}` (CLI: `--resolution same_file,imported`). On
  a pinned call the filter is applied before the page is cut and `total` counts the rows it admits;
  `resolution_counts` still counts every row before the filter.
- **Why the default keeps unresolved rows.** Resolution cannot see through a module-object import
  (`from pkg import mod`, then `mod.f()`) or an unresolvable path alias. Dropping those rows would
  lose real callers and report the rest as complete. Filter when you want precision; trust `total`
  when you need completeness.
- **Coverage.** JavaScript and TypeScript (oxc), Python and Java (stack-graphs rules) resolve
  across files through imports; every other language gets tree-sitter scope binding.
- **Java imports.** A Java outline carries one import row per declaration (single-type, static and
  wildcard), so `code_refs {"name": "...", "relation": "importers"}` matches import text for Java as it does
  for Go. In the file import graph a single-type import and a static import (`import static a.b.C.m;`,
  `import static a.b.C.*;`) are edges to the file of the class. A package wildcard (`import a.b.*;`)
  and a reference to a class in the importer's own package name no single file and are not edges.
- **JS/TS workspaces.** A bare import of a workspace package (`@acme/ui`, `@acme/ui/button`)
  resolves to its source with no `node_modules`. Packages come from the root `pnpm-workspace.yaml`
  `packages:` globs and the root `package.json` `workspaces` field, each match with a named
  `package.json`. A symlink into the repository resolves to its real path, and a literal
  `require('./x')` is a file edge.
- **From a reference to its definition.** `relation: "definition"` returns the definition the
  reference at `path` / `line` binds to, or a `resolution_note` when there is none.
- **Degraded files.** A precise engine can give up on a file: the stack-graph engine on its time
  or size caps, a source that is not UTF-8, or an engine failure, and oxc on a source that is not
  UTF-8 or a file type it does not recognise. The scan then resolves the file with tree-sitter
  scope binding where the language has it, and records the engine that answered (`oxc`,
  `stackgraph`, `ty`, `ty_stackgraph`, `locals`, `none`) and the reason (`timeout`, `node_cap`, `non_utf8`, `error`,
  `unsupported`). `relation: "definition"` reports both in its `resolution_note` for such a file,
  so a name that is genuinely ambiguous reads differently from a file the resolver gave up on. A
  file the preferred engine resolved carries no note.
- **Python resolver modes.** `[code_intel] python_resolver` picks the engines that resolve Python
  names. `stackgraph` (the default) resolves every name and attribute with the stack-graph rules.
  `hybrid` resolves plain names with ty and keeps the stack-graph edges only for attribute accesses
  (`self.method`, `Class.CONST`, `module.attr`: the identifier after the dot), so no use gets edges
  from both engines; the file records the engine `ty_stackgraph`. When ty fails on a file, the file
  keeps the full stack-graph facts and records the reason; when the rules fail it keeps ty's edges,
  records the engine `ty` and the rules' reason. `ty` resolves plain names with ty alone and builds no
  stack graph, so attribute accesses stay unresolved; a ty failure falls back to tree-sitter scope
  binding. `hybrid` and `ty` need a build with the `code-intel-ty` feature and a ty engine registered
  with it; without them every mode resolves as `stackgraph`, and a build that has the feature but no
  engine records the reason `unsupported` on each Python file. Switching modes re-resolves the Python
  files at the next scan and leaves every other language's facts as they are.
  `hybrid` and `ty` are opt-ins and `stackgraph` stays the default, because the opt-in modes cost
  memory or coverage. Measured on pallets/flask (83 files, one process per engine): `stackgraph` 1.03 s
  and 326 MB peak RSS; `hybrid` 1.19 s and 379 MB (+16% memory, 1.16x time, because ty's resident state
  sits beside the stack graph; the pool size does not change it); `ty` 0.22 s and 77 MB, with plain names
  only. Attribute resolution through ty (`ty` mode, #774) is implemented but unverified: its golden cases
  are ignored until measured and no sampled precision judgement is recorded, so treat `module.attr` and
  `Class.method` edges from ty as unproven. Across files the stack-graph path resolves a module
  attribute chain only within one file (`import pkg.mod` then `pkg.mod.f()` stops at the import), which
  is the gap ty's attribute resolution is meant to close.
- **HTTP routes.** A route is a `route` symbol named `METHOD /path`, parameters written `:param`;
  a call with a literal URL is a call site of the same shape. The callers of a route (its name, or
  `path` pinning it) are the calls it matches best, graded `path_match`: the methods agree (a route
  of `ANY` takes every method) and the paths match segment for segment, else one is a suffix of the
  other (a client base URL, or a router mounted in another file). A match through a literal segment
  beats one through parameters and wildcards alone (a catch-all such as `GET /*` never takes a call
  from the route naming its path), an exact match a suffix, a longer suffix a shorter one, and a
  literal segment a parameter. A call that several routes match equally well carries `ambiguous`:
  two services may expose the path. The callers of a handler (`path` pinning it) add the routes
  naming it and their calls, `ambiguous` for a route in another file when more than one file
  defines the name. `relation: "definition"` on a call returns its route with
  `resolution: "path_match"`, or the tied routes under `ambiguous` and no `definition`. URLs built
  from variables are out of reach.
