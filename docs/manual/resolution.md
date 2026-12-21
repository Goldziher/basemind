# Resolution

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
- **Go package-qualified calls.** A pinned Go caller whose call is `pkg.Name()` and whose receiver is
  an import of the use file is `elsewhere` when the import's last segment differs from the
  definition's directory, so `b.New()` is no caller of `a.New`. An alias (`import z "x/a"; z.New()`)
  resolves through the import's path, and a receiver the file does not import — or binds itself as a
  parameter, local or field — keeps its grade, even when it shadows an import of that name. A
  package whose name differs from its directory is compared by the directory.
- **Implementations of one definition.** `path` (and `line` when several definitions in the file
  share the name) scopes the answer to that definition's language family, so a Java interface does
  not collect a TypeScript class that spells its name. Without `path`, a unique definition's family
  is applied; a name with several definitions is answered unscoped, and one whose definitions span
  families says so in `notes`. The family rule is the callers rule above.
- **Precision on request.** `resolution` filters rows by grade, comma-separated:
  `{"name":"open","resolution":"same_file,imported"}` (CLI: `--resolution same_file,imported`). On
  a pinned call the filter is applied before the page is cut and `total` counts the rows it admits;
  `resolution_counts` still counts every row before the filter.
- **Why the default keeps unresolved rows.** Resolution cannot see through a module-object import
  (`from pkg import mod`, then `mod.f()`) or an unresolvable path alias. Dropping those rows would
  lose real callers and report the rest as complete. Filter when you want precision; trust `total`
  when you need completeness.
- **Coverage.** JavaScript and TypeScript (oxc), Python and Java (stack-graphs rules), and PHP,
  Ruby, Protocol Buffers, Starlark and GraphQL (their own engines) resolve across files
  through imports; every other language gets tree-sitter scope binding, apart from the within-file
  stack-graphs rules and the Solidity and Lua engines below. Scope binding takes the nearest enclosing definition of a
  name from a `locals` query: the grammar pack's where it ships one, and basemind's own for Go,
  Python, TypeScript, TSX, Rust, C, C++, Kotlin, Dart and Elixir (Kotlin falls back to its query when
  the rules cannot load). A name is visible in the whole of
  its scope, so a use before a later declaration of the same name binds to it, and a member reached
  through a receiver (`a.b`, `a->b`, `a::b`) binds nothing. D and SCSS have no query and resolve
  nothing.
- **PHP.** In a build with the `code-intel-php` feature (part of `code-intel` and `full`), mago's
  names tier binds every identifier to its fully-qualified name: the namespace, `use` aliases
  (including group and `function`/`const` imports) and a leading `\` are folded in. A class,
  interface, trait, enum, function or constant declared in the file is an export keyed by its
  name, and a use of a name declared in the same file is a `same_file` edge. A use of any other
  name is joined to its declaring file through the PSR-4 roots of the nearest `composer.json`
  above the file, then through the namespace index (a name exactly one indexed file declares), and
  is `imported`; every manifest and candidate file consulted is a probe, so adding the file
  re-stitches the importer. An unqualified function or constant written in a namespace also tries
  the global name, as PHP does at run time, the namespaced name winning. Methods, properties
  and class constants need types, which this tier does not infer, so `$obj->method()` stays
  name-matched, and so do facades and other `__callStatic` magic and names no root places (vendor
  packages not indexed). A file mago rejects, one over the size cap and a minified file keep the
  tree-sitter facts and record `error` or `node_cap`. `[code_intel] php_resolver = "mago-typed"`
  adds the calls whose receiver names its class without inference: `$this->m()`, `self::m()`,
  `static::m()`, `new Foo()->m()`, `(new Foo())->m()` and `Foo::m()`. A method is an export keyed
  `Class::method` (the class fully qualified), and a call binds to the method of that class:
  a `same_file` edge when the file declares it, else an `imported` edge through the class's
  file. A receiver of any other shape (a variable, a property, a call result), `$this` in an
  anonymous class, an inherited or trait method and a call whose case differs from the
  declaration stay name-matched; this is a syntactic tier, not mago's type analyzer. The tier
  reuses the guards of `mago` (size cap, parse errors, panics). `[code_intel] php_resolver = "tree-sitter"`,
  or `precise_resolution = false`, keeps the name-based references; changing it recomputes the PHP
  files on the next scan.
- **Ruby.** With the `code-intel-ruby` feature (in `code-intel` and `full`), a `.rb` file is parsed
  by `ruby-prism` and resolved by a basemind-owned resolver. A local binds to its first binding
  through prism's own scope depth (blocks and lambdas see the locals around them; `def`, `class`
  and `module` start a new scope). A constant is looked up through the lexical nesting (`module A;
  class B; X` tries `A::B::X`, `A::X`, then `X`) and then through the ancestors the file names for
  the class around it; one the file defines is a `same_file` edge. A class, module or constant
  definition is an export keyed by its fully qualified name, and a class or module is also an
  import of its own name, so a class reopened in another file joins the file that defines it.
  Any other constant is `imported`, once per nesting level, and the cross-file join maps each
  candidate to a file the way Zeitwerk does: `Billing::InvoiceLine` is `billing/invoice_line.rb`
  under a root of `[code_intel] ruby_autoload_paths` (the Rails `app/*` directories and `lib` by
  default), with ActiveSupport's inflection (`HTMLParser` is `html_parser.rb`, `OAuth2Client` is
  `o_auth2_client.rb`) and the all-lowercase spelling an acronym override gives (`oauth/client.rb`),
  and then the file of each enclosing namespace. Constants Ruby defines (`String`, `Hash`,
  `StandardError`) are not imports. Methods are exports keyed `Class#method` (instance) and
  `Class.method` (singleton), `attr_*` included; a call with the implicit receiver or `self.` binds
  to the first method found along the class, its prepended and included modules and its
  superclass chain: a `same_file` edge when the file defines it, else an `imported` edge to
  `Ancestor#method` through the file of the ancestor or of the reopened class. `method_missing`,
  `send`, `define_method` and calls on a receiver of a known type stay name-matched. A file
  prism rejects, one over the size cap and a minified file keep the tree-sitter facts and record
  `error` or `node_cap`. The engine reports as `prism`. `[code_intel] ruby_resolver = "tree-sitter"`,
  or `precise_resolution = false`, keeps the name-based references; changing it recomputes the Ruby
  files on the next scan, while a change of `ruby_autoload_paths` takes effect at the next stitch.
  Two opt-in measurements guard the engine, both run by `scripts/ruby_gate.sh`: `gate <app> <app>`
  samples 40 resolved edges from each of two Rails checkouts and fails when more than 1 is wrong
  against the name-matching oracle (the sample is written to `BASEMIND_RUBY_GATE_REPORT` for the
  comparison with trekr; a reviewer's extra verdicts go in `BASEMIND_RUBY_GATE_WRONG`), and `budget`
  resolves a synthetic tree of 1,500 files (about 12 MB) in release and fails over the time and
  peak-memory budgets (`BASEMIND_RUBY_BUDGET_MS`, `BASEMIND_RUBY_BUDGET_RSS_MB`). The CI job
  `ruby-targets` compiles the feature on darwin arm64, linux gnu x64 and arm64, windows msvc and
  musl.
- **Solidity.** With the `code-intel-solidity` feature (in `code-intel` and `full`), references
  inside a `.sol` file bind through Slang's binding graph: parameters and locals, state
  variables, modifiers, events, errors and file-level constants, base contracts in the inheritance
  list, `super`, `Library.fn` and `using Library for T` calls, and member access. A call of an
  overloaded name binds to its overloads. Each file is parsed under the latest version its
  `pragma solidity` admits (the latest Slang supports when it has none), because an older grammar
  rejects syntax a newer one accepts. A name an `import` brings in does not bind to the imported
  file's declaration yet. A file that is not UTF-8, is over 2 MiB, whose pragma no supported
  version satisfies, or that has a parse error is resolved by tree-sitter and reports `non_utf8`,
  `node_cap`, `unsupported` or `error`. `[code_intel] solidity_resolver = "tree-sitter"` skips
  Slang; changing it recomputes the Solidity files on the next scan. The engine reports as `slang`.
- **Lua.** With the `code-intel-lua` feature (not in `full`), references inside a `.lua` file bind
  through the EmmyLua analyzer: locals, upvalues, parameters and the globals the file defines.
  A file that is not UTF-8, is over 512 KiB or has a syntax error resolves with tree-sitter `locals`
  and reports why. `[code_intel] lua_resolver = "locals"` skips the analyzer. The engine reports as
  `emmylua`.
- **Python imports and exports.** With `code-intel-python` (in `code-intel` and `full`), a file's
  imports, exports and re-exports come from ruff's scopes and bindings instead of tree-sitter
  queries. A name bound at module level under `if`, `try`/`except ImportError`, `for`, `while`,
  `with` or `match`, by a tuple-unpack or `with` target, or by a `type` alias is an export, so a
  definition guarded by an import fallback resolves across files. `from m import *` at module
  level re-exports every name of `m`: a name imported from a barrel `__init__.py` follows the star
  to its definition. A module-level `from m import y` that `__all__` lists (`=`, `+=`, `+` of lists
  and tuples, `list(...)` and `tuple(...)`; not `__all__.extend(...)` or a comprehension), or that is
  written `from m import y as y`, is a named re-export, which the join takes before the file's other
  imports and star re-exports. A file that does not parse, and builds without the feature, keep the
  tree-sitter extraction (which sees only statements directly under the module and no star import).
- **`python_resolver = "ruff"`.** `[code_intel] python_resolver` picks the engine that binds a
  Python name to its definition: `stackgraph` (the default) keeps the stack-graph rules, `hybrid` and `ty` use ty (build
  feature `code-intel-ty`), and `ruff` uses ruff's semantic model, with no stack graph (build
  feature `code-intel-python`). The model gives class scopes visible only to their
  own body, comprehension and lambda scopes, `global` and `nonlocal`, PEP 695 type parameters,
  `del` and exception names unbound after their handler, and function bodies that see names defined
  after the function. It does not resolve string annotations, forward references under
  `from __future__ import annotations`, names a star import binds, or attributes (`a.b` binds `a`).
  Files resolved this way report engine `ruff`; a file ruff cannot parse, the `precise_resolution =
  false` switch and a build without `code-intel-python` use the other engines. Changing the setting
  recomputes every Python file on the next scan. `scripts/bench_python_resolver.sh` measures a
  corpus under `locals`, `stackgraph` and `ruff`, and `docs/hardening.md` describes grading the edges
  the two engines write against each other. Which engine is better, and its cost, are to be
  measured on a corpus before `ruff` is recommended.
- **JavaScript and TypeScript (oxc).** `oxc_semantic` resolves each file's scopes, so shadowing,
  hoisting, a use before its `let` or `const`, destructuring, parameters, `catch` bindings and JSX
  component tags bind to the right declaration, and the cross-file join follows the file's imports
  and re-exports through `oxc_resolver` (`tsconfig` `paths`, workspace packages without
  `node_modules`, barrels with `export *` and `export { a as b } from`). Known gaps, each pinned by
  a golden fixture rather than hidden: `oxc_semantic` is single-file, so a member access
  (`obj.method`, `this.field`, `ns.member`, `<Panel.Header />`) has no edge beyond its object; a
  type-only import is no runtime edge; only a literal call of the global `require` is a CommonJS
  file edge; a dynamic `import()` is no edge. The golden suite (`tests/fixtures/intel/js` and
  `.../ts`, run as `js_golden`) asserts every edge it lists exactly, and an oxc bump must pass it
  unchanged. The `oxc_*` crates are required at one version and checked in CI by
  `scripts/check_oxc_lockstep.py`; see CONTRIBUTING.md.
- **Bash.** Stack-graphs rules bind a command to the shell function of that name and `$name`,
  `${name}` and `${name[i]}` to the assignments, `declare`/`export` names and `for` variables of the
  same file. Binding is flow-insensitive and file-wide, so a variable assigned twice binds to both
  assignments. Shell scoping is dynamic, so a function also sees the `local` names of every
  function in the file that calls it by name: a callee reached from two callers binds a variable to
  both callers' locals, and recursion terminates. Callers in other files and indirect calls
  (`eval`, `$cmd`) are not followed. `source` and `.` stay import rows of the shell extractor; the rules add no import
  edge, and no resolution crosses a sourced file.
- **C#.** Stack-graphs rules bind within one file: namespaces, `using` directives and aliases,
  classes, structs, interfaces, records and enums, methods, properties, fields, parameters, locals
  and base types. A member access binds through a type name, a namespace name or `this`
  (`Outer.Widget`, `Color.Red`, `this.Speak()`) and an inherited member binds through its base
  type. A name leads on to the type written at its declaration, so `x.M()` binds to the member `M`
  of that type (or one it inherits) for a local, `for` or `using` variable, a field, a property, a
  parameter (method, constructor, local function, lambda, primary constructor), a `foreach` variable
  with an explicit type, a `catch` variable and an `is T x` pattern variable, with a plain, generic
  or nullable type; `var x = new T()` leads to `T`, and `this.f.M()` goes through the type of `f`.
  Types are not otherwise inferred: `var x = F()`, a qualified type name, an array type, `out var`,
  `x?.M()` and `F().M()` stay unresolved, nothing crosses a file, and an inner declaration does not
  shadow an outer one of the same name.
- **HCL and Terraform.** Stack-graphs rules bind a reference to its declaration within one file:
  `var.x` to `variable "x"`, `local.x` to an entry of `locals`, `module.m` to `module "m"`, `T.n` to
  `resource "T" "n"`, `data.T.n` to `data "T" "n"`, and in Terragrunt `dependency.d` and `include.i`.
  The reference is found in any expression (an attribute, an interpolation or heredoc, `depends_on`,
  a conditional, a function argument), through `.attr`, `[0]`, `[*]` and `.*` after the address.
  `self.x` binds to the attribute `x` of the enclosing resource, data or module block, `each.key`
  and `each.value` to its `for_each`, `count.index` to its `count`; the iterator of a `for`
  expression or `%{ for }` directive and the label of a `dynamic` block bind inside it. `path.*`,
  `terraform.*`, provider references (`aws.west`), the attributes of another block (`aws_s3_bucket.logs.id`
  binds `logs`, not `id`) and `module.m.output` stay unresolved. A `module` block's relative
  `source` is a file edge to the files of that directory, but no edge links two files of one
  module directory, so a declaration in a sibling `.tf` file is not found.
- **Go.** Stack-graphs rules bind within one file: functions, constants, variables, type
  declarations and aliases, struct fields, interface methods, generic type parameters, parameters,
  results, receivers and locals, with block, `if`, `for`, `switch` and closure scoping. A method
  binds through its receiver type, so `v.Method`, `v.field`, `T{field: x}` and a field or method
  promoted from an embedded struct or interface resolve through a variable, parameter, field or
  receiver whose declared type (or `x := T{}` literal) is a type of the file. An import binds its
  alias, or the last path element (without a `/vN` suffix, up to the first `.` or `-`), so
  `alias.Name` reaches the import; dot and blank imports bind nothing. Calls and indexing are not
  typed, so `x := f()` and `a[i].b` stay unresolved. The rules see one file: a package spans the
  files of its directory, and the file import graph (`import` edges to each non-test `.go` file of
  the imported package directory) links those files, but a name declared in another file or package
  stays unresolved here, and an inner declaration does not shadow an outer one of the same name.
- **C.** Stack-graphs rules bind within one file: functions, global and local variables, parameters,
  typedef names, enumerators and `#define` macros (object-like and function-like), with function,
  block and `for` scoping. A declaration is visible from its declarator on (an initializer sees the
  name it initializes), and an inner declaration shadows an outer one; file-scope names are visible
  in the whole file. `struct`, `union` and `enum` tags are a namespace of their own, so `struct s` never
  binds to a variable `s`, and a `goto` binds to the label of its function, never to a variable of
  the same name. `v.field`, `p->field`, `a[i].field` and `(*p).field` resolve through a variable,
  parameter or field whose declared type is a typedef name or a `struct` or `union` tag of the
  file, nested access included; a cast or a call as the left side stays unresolved. Both branches of
  `#if` and `#ifdef` bind. A prototype binds nothing, a macro body is opaque, and a name declared in
  a header is not found: a quoted `#include` is recorded as a module-only import (a system include
  is not), no file edge is resolved from it yet, and the file's non-`static` file-scope names are
  its exports.
- **Protocol Buffers.** With the `code-intel-proto` feature (part of `code-intel` and `full`),
  `protox-parse` reads each `.proto` file and basemind binds type names by protoc's rules: field
  types, rpc input and output types, extension extendees, map value types and the extension names of
  options (`(acme.opt)`). A name is looked up from the innermost message or service outwards through
  the package prefixes, and a leading dot names the symbol absolutely. A name a file declares binds
  in the file; any other binds across files to a declaration of the files its `import` statements
  resolve to and the files those re-export with `import public`, followed transitively, so a name
  declared in a file that is not imported stays unresolved. Imports that stay external (`google/`
  files outside the repository) contribute nothing. Editions files (`edition = "2023"`) are read
  through a same-length rewrite to a `syntax` statement. A file that fails to parse, is not UTF-8 or is
  larger than 4 MiB keeps the stack-graph facts and reports `degraded: error`, `non_utf8` or
  `node_cap`; builds without the feature use the stack-graph rules for every file. Where a file's own
  declaration and a visible file's declaration of the same name differ only in an outer scope, the
  file's own wins.
  `[code_intel] proto_resolver = "stackgraph"` turns `protox` off and keeps the `proto.tsg` rules,
  which resolve within one file; the default is `protox`, and a change recomputes every `.proto`
  file on the next scan. One file has a 3 s wall-clock budget, and a file that overruns it keeps the
  stack-graph facts and reports `degraded: timeout`.
- **Rust.** Stack-graphs rules bind within one file: `fn`, `struct`, `enum` and its variants,
  `union`, `trait`, `type`, `const`, `static`, inline `mod` and `macro_rules!` names, `use`
  bindings (aliases, groups, `self` in a group, `extern crate`), generic, const and lifetime
  parameters, parameters, closures and the bindings of `let`, `let ... else`, `match`, `if let`,
  `while let` and `for` patterns (tuple, struct, slice, reference and `@` patterns). Items are
  visible from the whole of their file, module or block; a nested `fn` sees the items around it but
  neither the locals nor the generics of the function it is in, and an inline `mod` sees no name of
  the module around it. Locals are sequential and shadow: `let x = x + 1;` reads the earlier `x`. An
  `impl` binds `Self` to its type, so `Self::new`, `Type::assoc`, `Enum::Variant`, `module::item`,
  `Self { field: .. }`, `Type { field }` patterns, `self.field` and `self.method()` resolve through
  a type, a variable, parameter or field whose declared type (or `let x = T { .. }` literal) is a
  type of the file. A call and an index are not typed, so `let x = f();` and a method of a value of
  inferred type stay unresolved, as does everything inside a macro call or a `macro_rules!` body, a
  glob `use`, and the `crate`, `self` and `super` prefixes of a path. A bare upper-case identifier in
  a pattern is a use of a constant or a variant, any other one a binding. The file records its
  top-level items as exports and its `use` bindings (and globs, module-only) as imports; the file
  import graph (`mod` and `use` paths to files) is `module_rust.rs`'s, and no resolver binds an
  import to the export of another file yet.
- **C++.** Stack-graphs rules bind within one file with the C rules plus namespaces, classes,
  templates, lambdas, references and qualification: functions, variables (structured bindings and
  range-`for` variables too), parameters, typedefs, aliases, classes, structs, unions, enums,
  enumerators, template parameters and macros, with function, block, `for`, `if`, `while`, `switch`,
  `catch`, lambda and template scoping; a declaration in an `if`, `while`, `switch` or `for` header
  belongs to that statement. A namespace body, a class body and the file see all of their own names.
  `ns::f`, `Class::member` and `a::b::f` bind only to what the qualifier holds (a qualifier is looked up
  where the name is written), `v.field`, `p->field`, `r.field` and `a[i].field` resolve through a
  variable, parameter or field whose declared type is a class, struct, typedef or alias of the file, also
  qualified or a template instance, and a method called on one binds to its declaration in the class. The
  body of a function written outside its class (`T C::f() {}`) sees the members of `C` before the
  scopes around it. A class that lists a base class sees no name outside its own body, and a name
  inherited from a base is not found, so such a use stays unresolved rather than binding to an unrelated
  name. Not modelled: overload resolution (an overload set binds as a whole), argument-dependent lookup,
  `using` declarations and directives, namespace aliases, `namespace a::b {}`, a namespace reopened in
  the same file, member initializers, `this`, `auto` and `C<T>::` members. A quoted `#include` is recorded
  as a module-only import (no file edge is resolved from it yet), and the file's non-`static`
  file-scope names, classes and namespaces are its exports.
- **Kotlin.** Stack-graphs rules bind within one file: classes, interfaces, objects, companions, enum
  classes and entries, functions (top-level, member and local), properties, primary-constructor
  parameters and properties, type parameters, type aliases, imports (the last segment of the path,
  or its alias), and the variables of `for`, `catch`, destructuring declarations, `when` subjects and
  lambda parameters. A local is visible from its declaration on and shadows an outer one, and a
  `val x = x` initializer binds the `x` of the scope around it; the top-level declarations of a file
  and the members of a class see each other in any order. A member binds through a variable,
  parameter or property whose declared type is a class of the file (`Foo`, `Foo?`, `Foo<T>`),
  through a class, object or enum name (`Registry.create`, `Color.RED`), through `this` in a class
  body, and through a supertype of the file, so `a.b.c` resolves along declared types. The members of
  a companion are those of its class. Types are not inferred, so a member reached through `val x =
  Foo()`, a call or a lambda stays unresolved, as do the implicit `it`, `this` inside a lambda or an
  extension, extension functions reached through their receiver type, named-argument names, `super`
  and supertypes of other files. A file records its imports (one edge per bound name, none for a
  wildcard) and its non-`private` top-level names as exports; no resolution crosses a file.
- **Starlark.** In `.bzl`, `BUILD`, `BUILD.bazel`, `WORKSPACE` and `.star` files the parser of
  the reference Rust implementation (`starlark_syntax`, feature `code-intel-starlark`) binds names
  by Starlark's scoping rules: the module, each `def` (its parameters and every name assigned
  anywhere in its body, so a use before the assignment is still the local), each `lambda` and each
  comprehension (its loop variables; the first iterable is evaluated outside them). Loop variables,
  tuple targets and the names a `load()` binds (a quoted symbol name and `alias = "name"`) are
  bindings, and a function sees the module names defined after it. A name assigned twice binds to
  its first assignment. A `":name"` string in a keyword argument of a top-level call (alone, in a
  list or in a sum of lists) binds to the target whose `name = "name"` argument a top-level call,
  assigned or not, carries, in a namespace separate from variables; `//pkg:name` and bare strings
  bind nothing. A loaded symbol binds across files: the label of the `load()` names the file, and
  the symbol resolves to the `def` or assignment of that name there whose name does not start with
  `_`; a label into another repository (`@repo//...`) stays external. One dialect parses every
  file (standard Starlark plus keyword-only parameters and top-level `if` and `for`). A file the
  parser rejects, whose bytes are not UTF-8 or that nests deeper than 256 levels falls back to the
  stack-graph rules (`tsg/starlark.tsg`), then to `locals`, and reports the reason as `degraded`.
  `[code_intel] starlark_resolver = "stackgraph"` keeps the stack-graph rules for every file; builds
  without `code-intel-starlark` always do.
  The stack-graph fallback binds within one file in `.bzl`, `BUILD`, `BUILD.bazel`,
  `WORKSPACE` and `.star` files: functions, parameters, assignments, loop and comprehension
  variables, lambdas, and the names a `load()` binds (a quoted symbol name and `alias = "name"`). A `def`,
  a `lambda` and a comprehension each see the scope they are written in, and a function sees the
  module names defined after it. A `":name"` string in an argument of a top-level rule or macro
  call binds to the target whose `name` argument is `"name"` in the same file, in a namespace
  separate from variables. Binding is flow-insensitive and does not shadow, so a name assigned
  twice binds to both assignments. `load()` stays an import row of the Starlark extractor and its
  label is a file edge of the import graph; the rules add no edge, and a loaded symbol does not
  bind to its definition in the other file.
- **Protocol Buffers.** Stack-graphs rules bind within one file: a field, map value, oneof field,
  `rpc` request and response type, `extend` target, custom option name `(name)`, constant and
  aggregate-option extension name to the messages, groups, enums, services, enum values and
  `extend` fields of the file. A dotted name binds one component at a time through nested types and
  the components of the file's `package` (`a.b.v1.Money`, `b.v1.Money`, `v1.Money`, `Outer.Inner`),
  and a name binds through the enclosing messages first. Enum values bind in the scope around their
  enum, as in protoc. A leading `.` is read as a plain lookup, an inner declaration does not shadow
  an outer one, and scalar types, built-in options and types declared in another file stay
  unresolved: the file-import edges (`import`, `import public`) link the files.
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
  `stackgraph`, `slang`, `mago`, `ruff`, `ty`, `ty_stackgraph`, `locals`, `none`) and the reason (`timeout`, `node_cap`, `non_utf8`, `error`,
  `unsupported`). `relation: "definition"` reports both in its `resolution_note` for such a file,
  so a name that is genuinely ambiguous reads differently from a file the resolver gave up on. A
  file the preferred engine resolved carries no note. The same summary reaches every surface over
  the facts: the `resolution_degraded` field of a `basemind code impact` answer, the
  `resolution_note` of `code_refs` callers and implementations, `index_status.resolution_degraded`,
  and the scan summary. Each gives the exact count per reason and the first three paths in path
  order, and a repository with no degraded file carries none of them.
- **Python resolver modes.** `[code_intel] python_resolver` picks the engines that resolve Python
  names. `stackgraph` (the default) resolves every name and attribute with the stack-graph rules.
  `hybrid` resolves plain names with ty and keeps the stack-graph edges only for attribute accesses
  (`self.method`, `Class.CONST`, `module.attr`: the identifier after the dot), so no use gets edges
  from both engines; the file records the engine `ty_stackgraph`. When ty fails on a file, the file
  keeps the full stack-graph facts and records the reason; when the rules fail it keeps ty's edges,
  records the engine `ty` and the rules' reason. `ty` resolves plain names with ty alone and builds no
  stack graph and also resolves attribute accesses through ty's type inference (`self.method`,
  `Class.CONST`: only definitions in the same file; an attribute whose definition is in another file or in
  typeshed has no edge; a store target such as `self.x = 1` is not a use of itself); a ty failure falls back
  to that file's stack-graph facts, and to tree-sitter scope binding when the rules give up too. ty reads only the file
  itself and its vendored typeshed, so a file's facts depend on its bytes alone. `hybrid` and `ty` need a
  build with the `code-intel-ty` feature, which links ty and is not in `code-intel` or `full` yet; without it
  every mode resolves as `stackgraph`. A `del` target and a name inside a lambda body or a string annotation
  get no ty edge. `hybrid` is opt-in and `stackgraph` stays the default until the precision gate and the
  budgets in `docs/hardening.md` ("Python resolver gate") pass. Switching modes re-resolves the Python
  files at the next scan and leaves every other language's facts as they are.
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

## Rust deep mode (rust-analyzer)

By default Rust `use` paths resolve by module-tree arithmetic over `Cargo.toml` layouts, which does
not follow `pub use` re-exports. `[code_intel] rust_resolver = "rust-analyzer"` opts into
rust-analyzer's name resolution through the `resolver-rust` component, which loads the Cargo
workspace into a helper process and asks where the last segment of a `use` path is defined. The
default is `rust_resolver = "tree-sitter"`: nothing is loaded and no component runs. Take the
component with `basemind component install resolver-rust` (or `--all-for-repo`, which installs it
once the repository chose `rust-analyzer`).

The helper is resident: it keeps the analysis host between calls instead of reloading the workspace,
and one helper serves one repository. rust-analyzer links into the helper only, never into the core:
its salsa cannot share a lockfile with ty's.

`[code_intel.rust_analyzer]` bounds the deep mode:

| Key | Default | Meaning |
|---|---|---|
| `max_files` | `20000` | More indexed Rust files than this keep the built-in resolution. |
| `load_timeout_secs` | `300` | The workspace load may take this long. |
| `batch_timeout_secs` | `60` | Lookups still waiting when a batch passes this use the built-in resolution. |
| `build_scripts` | `false` | Run `cargo check` for build scripts. Executes repository code. |
| `proc_macros` | `false` | Expand procedural macros. Executes repository code. |

The helper's memory ceiling is `[components.limits] memory_mb`. The helper reads its own resident set
while it loads and between batches: a load or a loaded host past the ceiling is dropped, the batch
fails with a `memory:` message that names the key to raise, the helper exits, and the built-in
resolution answers until the next scan respawns it. The supervisor's watchdog also kills a helper
found over the ceiling before its next call.

A lookup rust-analyzer does not answer is never an error: a failed or timed-out load, a path written
inside a braced group (`use a::{b, c};`), a target outside the indexed files (a dependency, the
standard library) and a `resolver-rust` built without the `code-intel-rust-analyzer` feature all fall
back to the built-in resolution. External crates, glob imports and paths into the importer's own
scope are not asked about. When the component names a file for a path, that file is the edge, so a
`pub use` facade resolves to the file that defines the item. The change applies to files stitched
after it; the component also answers per-file batches with same-file definition edges, which no scan
consumes yet.

`scripts/hardening/measure_ra_deep.sh <repo>` reports the helper's peak resident set during the
initial indexing separately from the resident set it keeps after the first query, the figures the
1 GB bar of #842 is about.
