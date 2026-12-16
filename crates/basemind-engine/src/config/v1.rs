use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::code::CodeSearchConfig;
use super::comms::CommsConfig;
use super::components::ComponentsConfig;
use super::documents::{DocumentsConfig, LlmConfig};
use super::external_indexes::ExternalIndexesConfig;
use super::resources::ResourcesConfig;
use super::roles::RolesConfig;
use super::rust_analyzer::RustAnalyzerConfig;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigV1 {
    #[serde(rename = "$schema")]
    pub schema: String,
    #[serde(default)]
    pub scan: ScanConfig,
    #[serde(default)]
    pub code_intel: CodeIntelConfig,
    #[serde(default)]
    pub analysis: AnalysisConfig,
    #[serde(default)]
    pub watch: WatchConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    /// Per-grammar overrides keyed by tree-sitter-language-pack grammar name (`[languages.jinja2]`):
    /// disable a grammar, map extra extensions / file names onto it, or pre-fetch it.
    #[serde(default)]
    pub languages: std::collections::BTreeMap<String, LanguageConfig>,
    #[serde(default)]
    pub documents: DocumentsConfig,
    /// Resource-governance knobs: scanner / embedder thread caps, document
    /// concurrency, embed batch size, footprint ceiling, and the document model
    /// profile. Bounds basemind's footprint on constrained machines.
    #[serde(default)]
    pub resources: ResourcesConfig,
    /// Semantic code-search tier: chunk + embed source for the `code_search` tool.
    /// Inert unless the `code-search` cargo feature is compiled in.
    #[serde(default)]
    pub code_search: CodeSearchConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub comms: CommsConfig,
    /// Which engine helpers may be downloaded and run, and what happens when one is missing
    /// (ADR-0063).
    #[serde(default)]
    pub components: ComponentsConfig,
    /// Deprecated and ignored: web crawling was removed. Accepted so files that still carry a
    /// `[crawl]` table (`basemind init` used to write one) keep loading.
    #[serde(default, skip_serializing_if = "DeprecatedSection::is_empty")]
    pub crawl: DeprecatedSection,
    /// Deprecated and ignored: agent shells were removed. Accepted so files that still carry a
    /// `[shells]` table keep loading.
    #[serde(default, skip_serializing_if = "DeprecatedSection::is_empty")]
    pub shells: DeprecatedSection,
    /// Deprecated and ignored: LLM summarization and LLM entity recognition were removed and
    /// nothing else read this table. Accepted so existing files keep loading; a table with content
    /// logs a warning.
    #[serde(default)]
    pub llm: LlmConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanConfig {
    /// Allow-list of globs (repo-relative, forward-slash, case-sensitive; `*` crosses `/`). A file
    /// is scanned only when it matches at least one entry, so an empty list is rejected at load
    /// (it would silently index nothing). A bare name with no glob metacharacters (`src`,
    /// `docs/api`) matches that path and everything beneath it, like a `.gitignore` entry.
    #[serde(default = "ScanConfig::default_include")]
    #[schemars(length(min = 1), inner(length(min = 1)))]
    pub include: Vec<String>,
    /// Deny-list of globs, same syntax as `include`; exclusion beats inclusion. Applied on top of
    /// the always-on exclude floor (`build`, `out`, `vendor`, `coverage`, `venv`, `dist`, `target`,
    /// ... see `floor_allow`). A bare name (`generated`) excludes every path segment called that,
    /// and everything beneath it. For `extra_roots` files the globs match the path relative to the
    /// extra root, not the absolute path.
    #[serde(default = "ScanConfig::default_exclude")]
    #[schemars(inner(length(min = 1)))]
    pub exclude: Vec<String>,
    /// Entries to remove from the always-on exclude floor, named by directory (`build`, `vendor`)
    /// or by the floor pattern itself (`**/build/**`). Use it to index a tree the floor otherwise
    /// drops. The default `exclude` list is separate: a directory also listed there (`dist`,
    /// `target`) must be removed from `exclude` too. The floor also drops credential files (`.env`,
    /// `.env.*`, `.aws`, `.ssh`, `.gnupg`, `.npmrc`, `id_rsa`, `*.pem`, `*.key`, ...), tool and
    /// package-manager caches (`.cache`, `.turbo`, `.nox`, `.yarn/cache`, `*.egg-info`, ...) and
    /// lockfiles (`*.lock`, `go.sum`, `package-lock.json`, `.terraform.lock.hcl`, ...); list the
    /// entry (`.env.*`, `*.pem`) to index one deliberately. A credential entry here is honoured only
    /// when the operator sets `BASEMIND_ALLOW_REPO_CREDENTIALS`, so a repository's own file cannot
    /// un-exclude the operator's secrets. `.git` and `.basemind` can never be allowed,
    /// and an entry naming nothing in the floor is ignored with a warning.
    #[serde(default)]
    #[schemars(inner(length(min = 1)))]
    pub floor_allow: Vec<String>,
    /// Honour `.gitignore`, `.git/info/exclude` and the global git ignore file for every walk: the
    /// code map, the document lane, `extra_roots` and the watcher. An ignored file is never
    /// extracted or embedded.
    #[serde(default = "ScanConfig::default_respect_gitignore")]
    pub respect_gitignore: bool,
    /// Globs naming test, fixture, mock, snapshot and end-to-end paths, same syntax as `include`.
    /// Matching files stay indexed in the code map. The default list is also the document tier's
    /// default test exclusion, so the two agree. Setting the key replaces the default list.
    #[serde(default = "ScanConfig::default_test_globs")]
    #[schemars(inner(length(min = 1)))]
    pub test_globs: Vec<String>,
    /// Path roles beyond the built-in ones: `[scan.roles]` lists globs per role (`test`, `infra`,
    /// `generated`, `vendored`, `example`). A role labels a file and never removes it from the code
    /// map. Same syntax as `list_only`, ordered like a `.gitignore`: a later `!pattern` entry switches
    /// off what an earlier one, built-in or not, marked.
    #[serde(default, skip_serializing_if = "RolesConfig::is_empty")]
    pub roles: RolesConfig,
    /// Globs naming files the scan records as present and never opens: lockfiles, archives, packet
    /// captures, fonts, columnar data and other binaries. A listed file gets a file-map entry (path,
    /// size, modification time, kind) that `find_files` shows with `indexed: false` and `index_status`
    /// counts per kind; no symbol, chunk, embedding or text search returns it. Same syntax as
    /// `exclude`, ordered like a `.gitignore`: a later `!pattern` entry re-includes a file an earlier
    /// entry listed (`["Cargo.lock", "!crates/app/Cargo.lock"]`). Patterns match file names and
    /// paths, so `pnpm-lock.yaml` is listed although it is YAML. `exclude` and the exclude floor win:
    /// a file they drop is not listed. Setting the key replaces the default list; `[]` lists nothing.
    #[serde(default = "ScanConfig::default_list_only")]
    #[schemars(inner(length(min = 1)))]
    pub list_only: Vec<String>,
    /// Follow symlinks during the walk. Ignored (forced `false`) when set by the repository's own
    /// `basemind.toml` unless the operator sets `BASEMIND_ALLOW_FOLLOW_SYMLINKS=1`. Default `false` — symlinks are a common way to escape the
    /// repo (Bazel's `bazel-*` convenience symlinks point into an external output tree), and
    /// following them can balloon the scan or pull in unrelated files. Set `true` for repos that
    /// deliberately symlink real source into place; the directory walk still drops a `bazel-*` symlink so a
    /// symlinked Bazel tree does not leak in. This governs `extra_roots` too: those walks used to
    /// follow links unconditionally, which let a link inside a directory named by the *repository's
    /// own* config reach anywhere on the filesystem.
    #[serde(default = "ScanConfig::default_follow_symlinks")]
    pub follow_symlinks: bool,
    /// Skip files larger than this. Prevents minified-bundle stalls.
    #[serde(default = "ScanConfig::default_max_file_bytes")]
    #[schemars(range(min = 1024))]
    pub max_file_bytes: u64,
    /// When true (default), the scanner skips paths under any submodule root listed in
    /// `.gitmodules`. Set to false to recurse into submodule working trees — useful only
    /// if you want one combined index across the parent + its embedded repos.
    #[serde(default = "ScanConfig::default_skip_submodules")]
    pub skip_submodules: bool,
    /// When true (default), the scanner runs L2 extraction (calls + docs) inline with L1.
    /// L2 populates the `calls_by_callee` Fjall partition that drives `code_refs`. Flipping to
    /// `false` halves the scan budget on large repos at the cost of empty reference-search results
    /// until a foreground L2 pass is triggered (or the existing on-demand
    /// `query::file_outline_l2` lazy path runs).
    #[serde(default = "ScanConfig::default_eager_l2")]
    pub eager_l2: bool,
    /// Extra directories to index in addition to the repository root. Each entry is an
    /// absolute path to a directory *outside* the repo — e.g. a Bazel external repo cache
    /// (`/private/var/tmp/_bazel_<user>/<hash>/external`) — whose files should resolve in
    /// symbol search, references, outlines, and document search.
    ///
    /// **Requires the `BASEMIND_ALLOW_EXTRA_ROOTS` environment grant.** This key is read from
    /// the scanned repository's own `basemind.toml`, so without an operator-side opt-in a cloned
    /// repository could point basemind at `~/.ssh` and read the results back out through the
    /// search tools. Unset, every entry here is ignored with a warning. `1` grants every
    /// workspace the process scans (including every later workspace of a long-lived daemon); a
    /// path list (`:`-separated) of workspace roots grants only those workspaces.
    ///
    /// Files under an extra root are keyed by their **absolute** path (repo files stay
    /// repo-relative), so returned paths for external files are absolute. Missing or
    /// unreadable roots are skipped with a warning; so is a root inside the repo (the primary
    /// walk already covers it) and a filesystem or volume root (never indexable, grant or no
    /// grant). Extra roots are (re-)indexed on a full `basemind scan` only — the live watcher
    /// does not track them — they count toward `max_candidates` like any other candidate, and
    /// they follow symlinks only when `follow_symlinks` is on. Because these trees can be large,
    /// scope them narrowly and lean on `exclude` + `max_file_bytes`.
    #[serde(default = "ScanConfig::default_extra_roots")]
    pub extra_roots: Vec<std::path::PathBuf>,
    /// Ceiling on how many candidate files one scan may **keep**: files that passed the
    /// include/exclude gate and would be indexed, across the repository walk and every
    /// `extra_roots` walk. Exceeding it aborts before any extraction, any index write, and before
    /// the candidate list can grow to hundreds of megabytes, and the error names the heaviest
    /// contributing directories — so a vendored or generated tree that slipped past `.gitignore`
    /// and `exclude` is a one-line fix instead of an OOM kill (issue #62).
    ///
    /// It also bounds how far the walk may travel to find those candidates: a walk that visits
    /// more than a generous multiple of this many filesystem entries aborts too, with a distinct
    /// error, because a root broad enough to enumerate tens of millions of entries burns the time
    /// and syscalls this ceiling exists to prevent even when it keeps almost nothing.
    ///
    /// What it does **not** bound: bytes read, index size, or the `Staged` / `Rev` scan sources,
    /// which enumerate from git rather than from a walk. `0` disables both bounds.
    #[serde(default = "ScanConfig::default_max_candidates")]
    pub max_candidates: usize,
    /// The most files (changed plus removed) a full working-tree scan may find and still re-stitch
    /// only those files and their importers, instead of running the wholesale cross-file resolve
    /// pass. A scan that moved more runs the wholesale pass. `0` (the default) keeps the built-in
    /// proportional bound: a quarter of the indexed files. Raise it to keep the scoped pass for a
    /// larger delta, for example a fresh checkout of a distant revision.
    #[serde(default = "ScanConfig::default_incremental_resolve_max")]
    pub incremental_resolve_max: usize,
    /// Off by default. When on, the first scan of a view that holds no entry yet, in a clean work
    /// tree, looks for another worktree of the repository group whose indexed git tree equals this
    /// one's and logs whether it found one (`worktree seed plan`). A file whose checkout-index blob
    /// id equals the one that worktree recorded is then indexed from the stored blobs without its source being
    /// read, except that a donor with no current grep-bloom row for that content costs one read to
    /// backfill it; every other file is scanned as usual (see `docs/manual/worktree-seed.md`).
    #[serde(default)]
    pub seed_worktree_map: bool,
}

impl ScanConfig {
    fn default_include() -> Vec<String> {
        vec!["**/*".to_string()]
    }
    fn default_exclude() -> Vec<String> {
        [
            "**/target/**",
            "**/node_modules/**",
            "**/dist/**",
            "**/.venv/**",
            "**/.basemind/**",
            "**/.git/**",
            "**/bazel-out/**",
            "**/bazel-bin/**",
            "**/bazel-testlogs/**",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect()
    }
    fn default_list_only() -> Vec<String> {
        super::list_only::default_list_only()
    }
    fn default_respect_gitignore() -> bool {
        true
    }
    fn default_test_globs() -> Vec<String> {
        super::documents::TEST_PATH_GLOBS
            .iter()
            .map(|g| (*g).to_string())
            .collect()
    }
    fn default_follow_symlinks() -> bool {
        false
    }
    fn default_max_file_bytes() -> u64 {
        2_097_152
    }
    fn default_skip_submodules() -> bool {
        true
    }
    fn default_eager_l2() -> bool {
        true
    }
    fn default_extra_roots() -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn default_max_candidates() -> usize {
        500_000
    }
    fn default_incremental_resolve_max() -> usize {
        0
    }
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            include: Self::default_include(),
            exclude: Self::default_exclude(),
            floor_allow: Vec::new(),
            respect_gitignore: Self::default_respect_gitignore(),
            test_globs: Self::default_test_globs(),
            roles: RolesConfig::default(),
            list_only: Self::default_list_only(),
            follow_symlinks: Self::default_follow_symlinks(),
            max_file_bytes: Self::default_max_file_bytes(),
            skip_submodules: Self::default_skip_submodules(),
            eager_l2: Self::default_eager_l2(),
            extra_roots: Self::default_extra_roots(),
            max_candidates: Self::default_max_candidates(),
            incremental_resolve_max: Self::default_incremental_resolve_max(),
            seed_worktree_map: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeIntelConfig {
    /// Master switch for precise, scope- and import-aware name resolution. When `true` (default),
    /// languages with a precise engine resolve references to their true definitions — JS/TS via oxc
    /// (`code-intel-js`), Python/Java via the stack-graphs `.tsg` engine (`code-intel-stack`) — so
    /// `code_refs` (pinned callers and the `definition` relation) distinguishes a shadowed local
    /// from an import instead of matching by name. Set to `false` to fall back to fast tree-sitter `locals`
    /// scope binding for every language (the precise engines are skipped). Inert for languages with
    /// no precise engine regardless. Takes effect on files (re)analyzed after the change; run a full
    /// `basemind scan` to apply it to an already-indexed repo.
    #[serde(default = "CodeIntelConfig::default_precise_resolution")]
    pub precise_resolution: bool,
    /// The `$LOAD_PATH` directories Ruby's `require` is resolved against, repo-relative and in
    /// search order. A `require` that matches no indexed file under one of them is a gem or the
    /// standard library, not a repository import. Defaults to `lib`, the gem layout.
    #[serde(default = "CodeIntelConfig::default_ruby_load_paths")]
    pub ruby_load_paths: Vec<String>,
    /// The autoload roots Zeitwerk maps constants to files under, repo-relative. `Foo::BarBaz`
    /// resolves to `foo/bar_baz.rb` under each root in order, with acronym-aware inflection
    /// (`HTMLParser` is `html_parser.rb`); a constant matching no file there is a gem or the
    /// standard library. Used by the Ruby cross-file join of `ruby_resolver = "prism"`. Defaults to
    /// the Rails `app/*` roots and `lib`.
    #[serde(default = "CodeIntelConfig::default_ruby_autoload_paths")]
    pub ruby_autoload_paths: Vec<String>,
    /// Whether GraphQL schema and document references are resolved with `apollo-compiler`'s parser
    /// (feature `code-intel-graphql`): type uses link to their definitions and an operation's field
    /// selections to the schema fields they select. When `false`, GraphQL files keep their
    /// tree-sitter extraction only.
    #[serde(default = "CodeIntelConfig::default_graphql_resolver")]
    pub graphql_resolver: bool,
    /// GraphQL resolution settings.
    #[serde(default)]
    pub graphql: GraphqlConfig,
    /// The engine that resolves names in Starlark files (Bazel `BUILD` and `.bzl`, Buck, Tilt).
    /// `starlark` (default) parses with `starlark_syntax` and Starlark's scoping rules
    /// (`code-intel-starlark`); `stackgraph` keeps the `starlark.tsg` stack-graph rules. A file the
    /// parser rejects falls back to the stack-graph facts either way. Takes effect on files
    /// (re)analyzed after the change; run a full `basemind scan` to apply it to an already-indexed repo.
    #[serde(default)]
    pub starlark_resolver: StarlarkResolver,
    /// Opt-in use of indexes built by a language's own indexer (SCIP). Off by default; see
    /// [`ExternalIndexesConfig`].
    #[serde(default, skip_serializing_if = "ExternalIndexesConfig::is_default")]
    pub external_indexes: ExternalIndexesConfig,
    /// The budgets of the rust-analyzer deep mode, which `rust_resolver = "rust-analyzer"` turns on.
    #[serde(default)]
    pub rust_analyzer: RustAnalyzerConfig,
    /// The engine that resolves Rust `use` paths to files. `tree-sitter` (default) resolves by
    /// module-tree arithmetic over `Cargo.toml` layouts. `rust-analyzer` asks the opt-in
    /// `resolver-rust` component first, which loads the Cargo workspace into a helper process and
    /// follows `pub use` re-exports and macro-generated items; a lookup it cannot answer keeps the
    /// `tree-sitter` resolution. Takes effect for files stitched after the change.
    #[serde(default)]
    pub rust_resolver: RustResolver,
    /// The engine that resolves PHP names. `mago` (default) binds every identifier to its
    /// fully-qualified name through mago's names tier and joins those names to their declaring
    /// files through composer's PSR-4 roots; it needs a build with the `code-intel-php` feature
    /// and `precise_resolution = true`. `mago-typed` adds method calls on statically known classes
    /// to `mago`. `tree-sitter` keeps the name-based references. Changing it recomputes the PHP
    /// files on the next scan.
    #[serde(default)]
    pub php_resolver: PhpResolver,
    /// Which engines resolve Python names: `stackgraph` (default), `hybrid`, `ty` or `ruff`. `hybrid`
    /// and `ty` need a build with the `code-intel-ty` feature and `ruff` one with `code-intel-python`;
    /// without its feature a mode resolves as `stackgraph`. Files already resolved under another mode
    /// are re-resolved at the next scan.
    #[serde(default)]
    pub python_resolver: PythonResolver,
    /// The engine that resolves Protocol Buffers type references: `protox` (default) parses each
    /// file with `protox-parse` and binds names by protoc's scoping rules across the imports
    /// (`code-intel-proto`); `stackgraph` keeps the `proto.tsg` stack-graph rules, which resolve
    /// within one file. A build without `code-intel-proto` always uses the stack-graph rules. A
    /// change recomputes every `.proto` file on the next scan.
    #[serde(default)]
    pub proto_resolver: ProtoResolver,
    /// The engine that resolves Lua references. `emmylua` (default) runs the EmmyLua analyzer
    /// (feature `code-intel-lua`) and falls back to `locals` for a file it cannot analyze; `locals` is
    /// tree-sitter scope binding only. Inert in a build without `code-intel-lua`. Takes effect on files
    /// (re)analyzed after the change; run a full `basemind scan` to apply it to an already-indexed repo.
    #[serde(default)]
    pub lua_resolver: LuaResolver,
    /// The engine that resolves references in Solidity files. `slang` (default) binds them through
    /// Slang's binding graph (`code-intel-solidity`), parsing each file under the version its
    /// `pragma solidity` names; a file Slang cannot parse, or a build without the feature, falls
    /// back to tree-sitter name matching. `tree-sitter` skips Slang. Inert while
    /// `precise_resolution` is `false`. Takes effect on the next scan.
    #[serde(default)]
    pub solidity_resolver: SolidityResolver,
    /// The engine that resolves Ruby references. `prism` (default) binds locals, constants by
    /// lexical nesting and calls to methods of the same class or its mixins through the `ruby-prism`
    /// parser (feature `code-intel-ruby`), and joins constants across files through
    /// `ruby_autoload_paths`; a file prism cannot parse falls back to tree-sitter `locals`.
    /// `tree-sitter` is `locals` only. Inert in a build without `code-intel-ruby` and while
    /// `precise_resolution` is `false`. Changing it recomputes the Ruby files on the next scan.
    #[serde(default)]
    pub ruby_resolver: RubyResolver,
}

/// The engine that resolves Rust `use` paths; see [`CodeIntelConfig::rust_resolver`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RustResolver {
    /// Module-tree arithmetic over `Cargo.toml` layouts, in process. The default.
    #[default]
    TreeSitter,
    /// rust-analyzer's name resolution through the `resolver-rust` component.
    RustAnalyzer,
}

/// The engine that resolves PHP names; see [`CodeIntelConfig::php_resolver`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PhpResolver {
    /// mago's names tier: fully-qualified names joined across files through PSR-4.
    #[default]
    Mago,
    /// `mago` plus method calls (`$this->m()`, `new Foo()->m()`, `self::m()`, `Foo::m()`) bound to
    /// the method of the class they name.
    MagoTyped,
    /// tree-sitter extraction with name-based references.
    TreeSitter,
}

/// The engines that resolve Python names, see [`CodeIntelConfig::python_resolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PythonResolver {
    /// The stack-graph rules resolve every name and attribute. The default.
    #[default]
    Stackgraph,
    /// ty resolves plain names; the stack-graph rules resolve attribute accesses (`self.method`,
    /// `Class.CONST`, `module.attr`). A file where one engine fails keeps the other's edges.
    Hybrid,
    /// ty resolves plain names and no stack graph is built. Attribute accesses are not resolved.
    Ty,
    /// Ruff's semantic model: scopes, bindings, `global` and `nonlocal`, with no stack graph.
    Ruff,
}

/// `[code_intel.graphql]`: where the GraphQL schema roots are.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphqlConfig {
    /// Repo-relative directories that each hold one GraphQL schema together with the documents
    /// written against it. A `.graphql`, `.graphqls` or `.gql` file belongs to the deepest listed
    /// root that contains it. Without an entry for a file, the root is inferred: the nearest
    /// ancestor directory holding a `graphql.config.*`, `.graphqlrc*` or `codegen.y*ml`, else one
    /// holding a `schema.graphql` or `schema.graphqls`, else the file's own directory.
    #[serde(default)]
    pub schema_roots: Vec<String>,
}

/// The engine behind `[code_intel] starlark_resolver`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StarlarkResolver {
    /// `starlark_syntax` scopes (needs the `code-intel-starlark` feature, else the stack graph).
    #[default]
    Starlark,
    /// The `starlark.tsg` stack-graph rules.
    Stackgraph,
}

/// The engine that resolves Protocol Buffers type references.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProtoResolver {
    /// `protox-parse` descriptors joined across imports by protoc's scoping rules.
    #[default]
    Protox,
    /// The `proto.tsg` stack-graph rules, which resolve within one file.
    Stackgraph,
}

/// The engine behind Lua reference resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum LuaResolver {
    /// The EmmyLua analyzer, with tree-sitter `locals` as the fallback for a file it cannot analyze.
    #[default]
    Emmylua,
    /// Tree-sitter `locals` scope binding only.
    Locals,
}

/// The engine behind Ruby reference resolution; see [`CodeIntelConfig::ruby_resolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RubyResolver {
    /// The `ruby-prism` parser, with tree-sitter `locals` as the fallback for a file it cannot parse.
    #[default]
    Prism,
    /// Tree-sitter `locals` scope binding only.
    TreeSitter,
}

/// The engine behind Solidity reference resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SolidityResolver {
    /// Slang's binding graph, with tree-sitter name matching as the fallback for a file it cannot parse.
    #[default]
    Slang,
    /// Tree-sitter name matching only.
    TreeSitter,
}

impl CodeIntelConfig {
    fn default_graphql_resolver() -> bool {
        true
    }

    fn default_precise_resolution() -> bool {
        true
    }

    fn default_ruby_load_paths() -> Vec<String> {
        vec!["lib".to_string()]
    }

    fn default_ruby_autoload_paths() -> Vec<String> {
        [
            "app/models",
            "app/models/concerns",
            "app/controllers",
            "app/controllers/concerns",
            "app/helpers",
            "app/jobs",
            "app/mailers",
            "app/services",
            "app/channels",
            "app/validators",
            "lib",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }
}

impl Default for CodeIntelConfig {
    fn default() -> Self {
        Self {
            precise_resolution: Self::default_precise_resolution(),
            ruby_load_paths: Self::default_ruby_load_paths(),
            ruby_autoload_paths: Self::default_ruby_autoload_paths(),
            graphql_resolver: Self::default_graphql_resolver(),
            graphql: GraphqlConfig::default(),
            starlark_resolver: StarlarkResolver::default(),
            external_indexes: ExternalIndexesConfig::default(),
            rust_analyzer: RustAnalyzerConfig::default(),
            rust_resolver: RustResolver::default(),
            php_resolver: PhpResolver::default(),
            python_resolver: PythonResolver::default(),
            proto_resolver: ProtoResolver::default(),
            lua_resolver: LuaResolver::default(),
            solidity_resolver: SolidityResolver::default(),
            ruby_resolver: RubyResolver::default(),
        }
    }
}

/// Inputs of the CLI analyses (`basemind code deadcode`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnalysisConfig {
    /// Extra entry points of `basemind code deadcode`, as globs with the `[scan] include` syntax: a
    /// pattern with glob characters is used as written; a bare name without a slash (`main.py`)
    /// matches a path segment of that name at any depth and everything beneath it; a bare path
    /// with a slash (`tools/gen.py`) is anchored to the root. These are files a tool, a framework
    /// or a loader runs by name, which no manifest or language convention declares: the walk starts
    /// from them, a JS export in one counts as called, and a Python top-level name in one is at
    /// most `low`. A pattern that matches no indexed code file is reported in the notes.
    #[serde(default)]
    #[schemars(inner(length(min = 1)))]
    pub entry_points: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchConfig {
    /// Coalesce file events within this window (milliseconds).
    #[serde(default = "WatchConfig::default_debounce_ms")]
    #[schemars(range(min = 0, max = 60000))]
    pub debounce_ms: u64,
    /// Reserved: parsed but currently has no effect (a load-time warning is logged when set).
    #[serde(default)]
    pub live_l2: bool,
}

impl WatchConfig {
    fn default_debounce_ms() -> u64 {
        250
    }
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce_ms: Self::default_debounce_ms(),
            live_l2: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    /// Reserved: parsed but currently has no effect (a load-time warning is logged when set). The
    /// outline cache is bounded by `resources.max_map_cache_mb`.
    #[serde(default = "CacheConfig::default_file_map_lru")]
    #[schemars(range(min = 0))]
    pub file_map_lru: usize,
}

impl CacheConfig {
    fn default_file_map_lru() -> usize {
        256
    }
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            file_map_lru: Self::default_file_map_lru(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    /// Reserved: `stdio` is the only variant and nothing reads it.
    #[serde(default = "McpConfig::default_transport")]
    pub transport: McpTransport,
}

impl McpConfig {
    fn default_transport() -> McpTransport {
        McpTransport::Stdio
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            transport: Self::default_transport(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Stdio,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LanguageConfig {
    /// `false` disables the language: its files are no longer parsed as code and are handled as if
    /// no grammar recognised them (so they fall through to the document tier, subject to
    /// `[documents]`). Use it for tree-sitter-language-pack misdetections such as `.txt` (vimdoc)
    /// or `.conf` (nginx). Already-indexed files of a disabled language are dropped on the next scan.
    #[serde(default = "LanguageConfig::default_enabled")]
    pub enabled: bool,
    /// Extra file suffixes mapped to this grammar, e.g. `[".mako", ".tpl"]` (leading dot optional,
    /// case-insensitive, compound suffixes like `.html.erb` allowed). Overrides take precedence over
    /// built-in detection. The table key must be a tree-sitter-language-pack grammar name.
    #[serde(default)]
    #[schemars(inner(length(min = 1)))]
    pub extensions: Vec<String>,
    /// Exact file names mapped to this grammar, e.g. `["BUILD.in"]`. Takes precedence over
    /// `extensions` and built-in detection.
    #[serde(default)]
    #[schemars(inner(length(min = 1)))]
    pub filenames: Vec<String>,
    /// Also fetch this grammar in `basemind lang install` (by default only the languages basemind
    /// ships queries for are pre-fetched; others download on first use).
    #[serde(default)]
    pub preload: bool,
}

impl LanguageConfig {
    fn default_enabled() -> bool {
        true
    }
}

impl Default for LanguageConfig {
    fn default() -> Self {
        Self {
            enabled: Self::default_enabled(),
            extensions: Vec::new(),
            filenames: Vec::new(),
            preload: false,
        }
    }
}

/// Memory tier selector. `group` (the default) is the shared, cross-agent tier, with an empty
/// owner segment. `individual` keys the entry to the workspace's memory owner, the agent id
/// resolved once when the workspace opens; every caller of that workspace shares the tier, so a
/// same-key save from any of them replaces the entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    /// Shared, cross-agent memory (owner segment is empty). The default.
    #[default]
    Group,
    /// Owner-scoped memory (owner segment is the workspace's memory owner).
    Individual,
}

impl JsonSchema for Visibility {
    /// Inlined, not `$ref`'d into `$defs` — see [`crate::path::RelPath`]'s impl and GH #50.
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Visibility".into()
    }

    /// A flat string enum, written by hand rather than derived.
    ///
    /// The derive turns per-variant doc comments into `oneOf: [{const, description}, …]`, and
    /// `oneOf` is outside the Anthropic `input_schema` subset — which silently drops the server's
    /// entire tool registry (GH #50). The variant docs live in the description instead, so the
    /// meaning survives without the rejected construct.
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["group", "individual"],
            "description": "`group` (default, cross-agent) or `individual` (the workspace owner's)."
        })
    }
}

impl Visibility {
    /// Stable, append-only on-disk ordinal for this tier — matches the `vis_byte`
    /// encoded by [`crate::index::keys::memory_by_key`].
    pub fn vis_byte(self) -> u8 {
        match self {
            Visibility::Group => crate::index::keys::MEMORY_VIS_GROUP,
            Visibility::Individual => crate::index::keys::MEMORY_VIS_INDIVIDUAL,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfig {
    /// Reserved: parsed but currently has no effect (a load-time warning is logged when set to a
    /// non-default value); the `memory` cargo feature alone decides whether memory is available.
    #[serde(default = "MemoryConfig::default_enabled")]
    pub enabled: bool,
    /// Reserved: parsed but currently has no effect (a load-time warning is logged when set to a
    /// non-default value). Would choose how the scope key of an opened repository is derived.
    #[serde(default)]
    pub scope_strategy: MemoryScopeStrategy,
    /// Reserved: parsed but currently has no effect (a load-time warning is logged when set to a
    /// non-default value). Would set the default memory tier when a `memory_*` call omits
    /// `visibility`.
    #[serde(default)]
    pub default_visibility: Visibility,
}

impl MemoryConfig {
    fn default_enabled() -> bool {
        true
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: Self::default_enabled(),
            scope_strategy: MemoryScopeStrategy::default(),
            default_visibility: Visibility::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScopeStrategy {
    /// Reserved. Notes are stored under the main worktree's path whichever strategy is set, so
    /// clones of the same repository keep separate notes; the `origin` URL only prefixes the scope
    /// inside that store.
    #[default]
    GitRemoteWithFallback,
    /// Reserved. Behaves as [`Self::GitRemoteWithFallback`] today.
    WorkdirOnly,
}

/// A table that configured a removed feature. Any content is accepted and nothing is read from it,
/// so a `basemind.toml` written for an older version keeps loading under the strict schema.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
#[schemars(extend("deprecated" = true))]
pub struct DeprecatedSection(serde_json::Map<String, serde_json::Value>);

impl DeprecatedSection {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl ConfigV1 {
    pub fn with_defaults() -> Self {
        Self {
            schema: "v1".to_string(),
            scan: ScanConfig::default(),
            code_intel: CodeIntelConfig::default(),
            analysis: AnalysisConfig::default(),
            watch: WatchConfig::default(),
            cache: CacheConfig::default(),
            mcp: McpConfig::default(),
            languages: Default::default(),
            documents: DocumentsConfig::default(),
            resources: ResourcesConfig::default(),
            code_search: CodeSearchConfig::default(),
            memory: MemoryConfig::default(),
            comms: CommsConfig::default(),
            components: ComponentsConfig::default(),
            crawl: DeprecatedSection::default(),
            shells: DeprecatedSection::default(),
            llm: LlmConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_exclude_includes_bazel_generated_trees() {
        let exclude = ScanConfig::default().exclude;
        for glob in ["**/bazel-out/**", "**/bazel-bin/**", "**/bazel-testlogs/**"] {
            assert!(
                exclude.iter().any(|e| e == glob),
                "default exclude is missing {glob}: {exclude:?}"
            );
        }
    }
}
