//! File-level module resolution for languages whose imports name modules rather than bindings:
//! Rust (`mod`, `use`), Go (package import paths), Protocol Buffers (`import` paths), Starlark
//! (`load` labels), Terraform, shell, Java (packages), and C#, Kotlin, Scala, PHP, Ruby, Swift and Solidity.
//!
//! The binding stitch ([`crate::intel::xfile`]) joins an import to the export it binds and needs
//! per-file import/export facts. These resolvers need neither: they read the importer's L1 outline
//! from its blob, map each import to the indexed files it names, and write only what the import
//! graph consumes, the importer's file-edge row and its `importers_by_probe` rows. Those rows sit
//! under the importer's prefix like the binding stitch's, so the resolve pass clears them with the
//! rest of the importer's slate and the incremental re-stitch finds the importer through the
//! probes, exactly as it does for JS/TS.
//!
//! - [`crate::intel::module_rust`]: `mod` declarations and `crate::` / `self::` / `super::` paths
//!   to module files, and the names a `use` brings in to the items of those files
//!   ([`crate::intel::module_import_join`]), written as cross-file edges.
//! - [`crate::intel::module_go`]: import paths under the `go.mod` module to the package's files, and
//!   the names a file left unbound to the declarations of its package and of the packages it imports
//!   ([`crate::intel::module_go::package_join`]), written as cross-file edges.
//! - [`crate::intel::module_proto`]: `import` paths under a proto source root to the file.
//! - [`crate::intel::module_starlark`]: `load` labels to the `.bzl` file.
//! - [`crate::intel::module_terraform`]: a module's relative `source` to the module directory's files,
//!   and the references a file left unbound to the declarations of its module directory
//!   ([`crate::intel::module_terraform::directory_join`]), written as cross-file edges.
//! - [`crate::intel::module_shell`]: `source ./lib.sh` to the script.
//! - [`crate::intel::module_java`]: `import` names, wildcards and the importer's package to `.java` files.
//! - [`crate::intel::module_namespaces`]: C#, Kotlin and Scala imports to the files declaring the
//!   namespace or package, over an index of every file's L1 `namespace` / `package` row; a Kotlin
//!   import's name and a C# `using` alias are joined to the declaration of that name in those files
//!   ([`crate::intel::module_import_join`]).
//! - [`crate::intel::module_php`]: PHP `use` to the file the class lives in, by PSR-4 roots from
//!   `composer.json` or the same namespace index.
//! - [`crate::intel::module_ruby`]: `require_relative` beside the importer and `require` under the
//!   configured load paths.
//! - [`crate::intel::module_lua`]: `require` module names under the `package.path` templates.
//! - [`crate::intel::module_swift`]: `import Foo` to the files of the SwiftPM target `Foo`.
//! - [`crate::intel::module_solidity`]: `import "./A.sol"` and remapped, library and `node_modules`
//!   paths to the `.sol` file.

use std::path::Path;
use std::sync::Arc;

use ahash::AHashMap;
use rayon::prelude::*;

use crate::config::CodeIntelConfig;
use crate::extract::FileMapL1;
use crate::index::IndexDb;
use crate::index::keys::EdgeKinds;
use crate::intel::model::FileResolvedRefs;
use crate::intel::module_go::{GoModules, is_go_file};
#[cfg(feature = "code-intel-graphql")]
use crate::intel::module_graphql::GraphqlSchemas;
use crate::intel::module_java::JavaPackages;
use crate::intel::module_lua::LuaRequires;
use crate::intel::module_namespaces::{CSharpNamespaces, KotlinNamespaces, NamespaceIndex, ScalaNamespaces};
use crate::intel::module_php::PhpNamespaces;
use crate::intel::module_proto::ProtoImports;
use crate::intel::module_ruby::RubyRequires;
use crate::intel::module_rust::RustModules;
use crate::intel::module_shell::ShellSources;
use crate::intel::module_solidity::SolidityImports;
use crate::intel::module_starlark::StarlarkLoads;
use crate::intel::module_swift::SwiftPackages;
use crate::intel::module_terraform::TerraformModules;
use crate::intel::module_terraform::directory_join::{Join, JoinedEdge};
use crate::intel::resolver::ProbeSet;
use crate::intel::stage_budget::BudgetedWriter;
use crate::intel::xfile::FileEdgesBuilder;
use crate::path::RelPath;
use crate::scanner_lanes::LANE_RESOLVE_MODULE_STITCH;
use crate::spans;
use crate::store::Store;

/// Importers staged into one Fjall write batch, as in the binding stitch.
const COMMIT_BATCH: usize = 256;

/// Importers resolved per parallel round. Their resolved imports and probes are staged and dropped
/// before the next round, so what is held at once is bounded by this, not by the corpus.
const RESOLVE_CHUNK_IMPORTERS: usize = 1024;

/// Importers a parallel split resolves at least, so the resolver caches a split builds (a parsed
/// `Cargo.toml`, a `go.mod`, a package listing) serve many importers instead of a few.
const MIN_IMPORTERS_PER_SPLIT: usize = 32;

/// What one import resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleTarget {
    /// The indexed files the import names: one Rust module file, or every file of a Go package.
    Files(Vec<String>),
    /// A module outside the repository: a dependency or the standard library.
    External,
    /// A module the repository should hold that no indexed file matches.
    Unresolved,
    /// The importer itself, as a Rust path into one of its own inline modules. Not an edge.
    SelfFile,
    /// A Rust path through a name the importer binds itself (an item it defines, or a name another
    /// `use` brought in, which that `use` already counts). Not an edge and not counted.
    InScope,
}

/// One import of an importer and its resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleImport {
    /// Byte offset of the import in the importer.
    pub anchor: u32,
    /// The import as written, kept for an unresolved one.
    pub specifier: String,
    pub target: ModuleTarget,
    /// What the import is: [`EdgeKinds::IMPORT`], or [`EdgeKinds::MODULE_DECL`] for a Rust `mod x;`.
    pub kind: EdgeKinds,
}

/// The lookups a resolver makes for one importer. Every repo-relative path it consults is recorded
/// in `probes`, so that adding, deleting or changing that path re-stitches the importer.
pub struct Probe<'a> {
    pub root: &'a Path,
    /// Whether a repo-relative path is an indexed file.
    pub indexed: &'a dyn Fn(&str) -> bool,
    pub probes: &'a mut ProbeSet,
}

impl Probe<'_> {
    /// Record `rel` as consulted.
    pub(crate) fn record(&mut self, rel: &str) {
        self.probes.insert_rel(&RelPath::from(rel));
    }

    /// Record `rel` and answer whether it is an indexed file.
    pub(crate) fn indexed(&mut self, rel: &str) -> bool {
        self.record(rel);
        (self.indexed)(rel)
    }
}

/// A per-language file-level module resolver. Holds caches of the files it reads outside the index
/// (`Cargo.toml`, `go.mod`, package directories) for one stitch; it records every consulted path
/// for every importer whether or not the cache answered.
pub enum ModuleResolver {
    Rust(RustModules),
    Go(GoModules),
    Proto(ProtoImports),
    Starlark(StarlarkLoads),
    Terraform(TerraformModules),
    Shell(ShellSources),
    Java(JavaPackages),
    CSharp(CSharpNamespaces),
    Kotlin(KotlinNamespaces),
    Scala(ScalaNamespaces),
    Php(PhpNamespaces),
    Ruby(RubyRequires),
    Lua(LuaRequires),
    Swift(SwiftPackages),
    /// GraphQL schema and document references, bound across the files of a schema root.
    #[cfg(feature = "code-intel-graphql")]
    Graphql(GraphqlSchemas),
    Solidity(SolidityImports),
}

impl ModuleResolver {
    /// Whether `language` (a TSLP pack name) has a file-level module resolver.
    pub(crate) fn supports(language: &str) -> bool {
        #[cfg(feature = "code-intel-graphql")]
        if language == "graphql" {
            return true;
        }
        matches!(
            language,
            "rust"
                | "go"
                | "proto"
                | "starlark"
                | "hcl"
                | "terraform"
                | "bash"
                | "java"
                | "csharp"
                | "kotlin"
                | "scala"
                | "php"
                | "ruby"
                | "lua"
                | "swift"
                | "solidity"
        )
    }

    /// Whether adding or removing the repo-relative `rel` can change a listing of the repository
    /// root that a resolver recorded as the probe `""` (a Go package at the module root). The
    /// ancestor walk of `IndexView::importers_probing` never reaches `""`, so the incremental pass
    /// probes it once for a batch touching such a path instead of once for every top-level path.
    pub(crate) fn lists_in_root(rel: &str) -> bool {
        !rel.contains('/') && is_go_file(rel)
    }

    /// The resolver for `language`, with the component the host installed for it when there is one.
    fn for_stitch(language: &str, store: &Store) -> Option<Self> {
        match language {
            "rust" => {
                let helper = store
                    .module_resolver()
                    .and_then(|resolver| resolver.for_language(language));
                Some(Self::Rust(RustModules::default().with_helper(helper)))
            }
            _ => Self::for_language(language),
        }
    }

    fn for_language(language: &str) -> Option<Self> {
        match language {
            "rust" => Some(Self::Rust(RustModules::default())),
            "go" => Some(Self::Go(GoModules::default())),
            "proto" => Some(Self::Proto(ProtoImports::default())),
            "starlark" => Some(Self::Starlark(StarlarkLoads::default())),
            "hcl" | "terraform" => Some(Self::Terraform(TerraformModules::default())),
            "bash" => Some(Self::Shell(ShellSources::default())),
            "java" => Some(Self::Java(JavaPackages::default())),
            "csharp" => Some(Self::CSharp(CSharpNamespaces::default())),
            "kotlin" => Some(Self::Kotlin(KotlinNamespaces::default())),
            "scala" => Some(Self::Scala(ScalaNamespaces::default())),
            "php" => Some(Self::Php(PhpNamespaces::default())),
            "ruby" => Some(Self::Ruby(RubyRequires)),
            "lua" => Some(Self::Lua(LuaRequires::default())),
            "swift" => Some(Self::Swift(SwiftPackages::default())),
            #[cfg(feature = "code-intel-graphql")]
            "graphql" => Some(Self::Graphql(GraphqlSchemas::default())),
            "solidity" => Some(Self::Solidity(SolidityImports::default())),
            _ => None,
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one importer's facts and the stitch-wide lookups every resolver shares"
    )]
    fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        namespaces: &NamespaceIndex,
        intel: &CodeIntelConfig,
        importer: &str,
        content_hash: &str,
        l1: &FileMapL1,
    ) -> Vec<ModuleImport> {
        match self {
            Self::Rust(resolver) => resolver.resolve(probe, importer, content_hash, &l1.symbols, &l1.imports),
            Self::Go(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Proto(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Starlark(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Terraform(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Shell(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Java(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::CSharp(resolver) => resolver.resolve(probe, namespaces, importer, &l1.imports),
            Self::Kotlin(resolver) => resolver.resolve(probe, namespaces, importer, &l1.imports),
            Self::Scala(resolver) => resolver.resolve(probe, namespaces, importer, &l1.imports),
            Self::Php(resolver) => resolver.resolve(probe, namespaces, importer, &l1.imports),
            Self::Ruby(resolver) => resolver.resolve(probe, &intel.ruby_load_paths, importer, &l1.imports),
            Self::Lua(resolver) => resolver.resolve(probe, &l1.imports),
            Self::Swift(resolver) => resolver.resolve(probe, importer, &l1.imports),
            Self::Solidity(resolver) => resolver.resolve(probe, importer, &l1.imports),
            #[cfg(feature = "code-intel-graphql")]
            Self::Graphql(_) => Vec::new(),
        }
    }
}

impl ModuleResolver {
    /// Bind the references `importer` left unbound (read from its resolution blob `content_hash`)
    /// across files, for the languages whose scope spans several files (a Terraform module directory, a
    /// shell `source` closure). The edges are cross-file definition edges, not file edges: a name used
    /// from a sibling is no import, and sibling files that use each other would read as a cycle.
    #[cfg_attr(
        not(feature = "code-intel-graphql"),
        allow(unused_variables, reason = "only the GraphQL join reads the configuration")
    )]
    fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        intel: &CodeIntelConfig,
        importer: &str,
        content_hash: &str,
        imports: &[ModuleImport],
    ) -> Join {
        let refs = || store.read_resolved_by_hex(content_hash).ok().flatten();
        match self {
            Self::Rust(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, imports, &refs)
            }),
            Self::Kotlin(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, imports, &refs)
            }),
            Self::CSharp(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, imports, &refs)
            }),
            Self::Scala(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, imports, &refs)
            }),
            Self::Swift(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, imports, &refs)
            }),
            Self::Terraform(resolver) => {
                refs().map_or_else(Join::default, |refs| resolver.join(store, probe, importer, &refs))
            }
            Self::Go(resolver) => {
                refs().map_or_else(Join::default, |refs| resolver.join(store, probe, importer, &refs))
            }
            Self::Shell(resolver) => refs().map_or_else(Join::default, |refs| {
                resolver.join(store, probe, importer, content_hash, &refs)
            }),
            #[cfg(feature = "code-intel-graphql")]
            Self::Graphql(resolver) => resolver.join(probe, intel, importer),
            #[cfg(feature = "code-intel-proto")]
            Self::Proto(resolver) => {
                refs().map_or_else(Join::default, |refs| resolver.join(store, probe, importer, &refs))
            }
            _ => Join::default(),
        }
    }
}

/// Append the files of one resolve-pass chunk that a module resolver covers. Only files whose facts
/// were staged are taken, so each one's previous rows are already cleared when it is stitched.
pub(crate) fn harvest_module_importers(facts: &[(String, FileResolvedRefs)], out: &mut Vec<String>) {
    out.extend(
        facts
            .iter()
            .filter(|(_, refs)| ModuleResolver::supports(&refs.language))
            .map(|(rel, _)| rel.clone()),
    );
}

/// Resolve every importer in `importers` with its language's module resolver and write its
/// file-edge row and probe rows. Runs after the resolve pass staged the importers' facts, which
/// cleared their previous rows. Resolution runs in parallel in bounded chunks (each worker with its
/// own resolver caches); staging stays serial, as in the resolve pass. Returns whether every batch
/// committed.
pub(crate) fn stitch_module_edges(
    root: &Path,
    store: &Store,
    index_db: &IndexDb,
    importers: &[String],
    intel: &CodeIntelConfig,
) -> bool {
    if importers.is_empty() {
        return true;
    }
    let _lane = spans::scan_lane(LANE_RESOLVE_MODULE_STITCH).entered();
    let started = std::time::Instant::now();
    let span = tracing::Span::current();
    let mut keys: Vec<&String> = importers.iter().collect();
    keys.sort_unstable();
    keys.dedup();
    // The namespace index reads every file of a namespace language, so build it only when an
    // importer speaks one of them, and keep it for the store's scan generation: an incremental
    // pass reuses the index the pass before it built instead of re-reading every outline.
    let namespaces = if keys.iter().any(|importer| {
        store
            .lookup(importer)
            .is_some_and(|entry| NamespaceIndex::covers(&entry.language))
    }) {
        store
            .namespace_cache
            .get_or_build(store.index.generation, || NamespaceIndex::build(store))
    } else {
        Arc::new(NamespaceIndex::default())
    };
    // A component that answers over the corpus gets it once, before the first lookup. ~keep
    if let Some(resolver) = store.module_resolver()
        && resolver.wants_corpus()
    {
        let mut files: Vec<String> = index_db
            .indexed_paths()
            .map(|paths| paths.into_iter().map(|path| path.to_string()).collect())
            .unwrap_or_default();
        files.sort_unstable();
        files.dedup();
        resolver.prime(&files);
    }
    let mut batch = BudgetedWriter::new(index_db, COMMIT_BATCH, "module stitch");
    let mut rows = 0usize;
    for chunk in keys.chunks(RESOLVE_CHUNK_IMPORTERS) {
        let resolved: Vec<ResolvedImporter<'_>> = chunk
            .par_iter()
            .with_min_len(MIN_IMPORTERS_PER_SPLIT)
            .map_init(AHashMap::new, |resolvers, importer| {
                span.in_scope(|| resolve_importer(root, store, resolvers, &namespaces, intel, importer))
            })
            .flatten()
            .collect();
        rows += resolved.len();
        for (importer, imports, probes, joined) in resolved {
            let importer_rel = RelPath::from(importer.as_str());
            stage_joined(&mut batch, &importer_rel, &joined);
            let mut hashes = probes.hashes();
            let has_imports = !imports.is_empty();
            let mut edges = file_edges(importer, imports);
            if shares_binding_stitch(store, importer) {
                extend_with_binding_rows(batch.writer(), &importer_rel, &mut hashes, &mut edges);
            }
            if !hashes.is_empty() {
                batch.writer().upsert_import_probes(&importer_rel, &[], &hashes);
                batch.item_staged();
            }
            if has_imports {
                batch.writer().upsert_file_edges(&importer_rel, &edges.finish());
                batch.item_staged();
            }
        }
    }
    let committed = batch.finish();
    tracing::debug!(
        importers = keys.len(),
        rows,
        elapsed_ms = started.elapsed().as_millis(),
        "module stitch: staged file-edge rows"
    );
    committed
}

/// Whether the binding stitch also resolves `importer`'s imports (Java): it has written its own
/// manifest and file-edge row, which this stitch runs after.
fn shares_binding_stitch(store: &Store, importer: &str) -> bool {
    store
        .lookup(importer)
        .is_some_and(|entry| crate::intel::resolver::SpecifierResolver::supports(&entry.language))
}

/// Fold the rows the binding stitch left for `importer` into this stitch's: its probes join
/// `hashes`, so the manifest still names every row written for the importer and the incremental
/// pass still finds it through them, and its file edges join `edges`, so the row holds every file
/// the importer's imports reach by either route. A read failure leaves this stitch's rows alone.
fn extend_with_binding_rows(
    writer: &mut crate::index::writer::IndexWriter,
    importer: &RelPath,
    hashes: &mut Vec<crate::index::keys::ProbeHash>,
    edges: &mut FileEdgesBuilder,
) {
    let rows = match writer.import_rows(importer) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(importer = %importer, %error, "module stitch: binding rows unreadable");
            return;
        }
    };
    hashes.extend(rows.probes);
    hashes.sort_unstable();
    hashes.dedup();
    for edge in rows.edges {
        edges.hit_at(edge.target, edge.local_start, edge.kinds);
    }
    edges.absorb_counts(rows.external, rows.unresolved, &rows.unresolved_specifiers);
}

/// One importer's resolved imports, probes and joined definition edges.
type ResolvedImporter<'a> = (&'a String, Vec<ModuleImport>, ProbeSet, Vec<JoinedEdge>);

/// Stage the definition edges the join bound for `importer`. Its previous edges were purged when
/// the resolve pass staged its facts, as for the binding stitch.
fn stage_joined(batch: &mut BudgetedWriter<'_>, importer: &RelPath, joined: &[JoinedEdge]) {
    for edge in joined {
        let staged = batch.writer().upsert_cross_file_edge(
            &RelPath::from(edge.def.as_str()),
            edge.def_start,
            importer,
            edge.use_start,
        );
        match staged {
            Ok(()) => batch.item_staged(),
            Err(error) => {
                tracing::warn!(%importer, target = %edge.def, %error, "module stitch: failed to stage edge — skipping")
            }
        }
    }
}

/// One importer's resolved imports and probes, or `None` when it has no resolver, no readable
/// outline or no import. `resolvers` is the calling worker's per-language cache.
#[allow(
    clippy::too_many_arguments,
    reason = "one importer's place in the stitch and the shared lookups it resolves against"
)]
fn resolve_importer<'a>(
    root: &Path,
    store: &Store,
    resolvers: &mut AHashMap<String, Option<ModuleResolver>>,
    namespaces: &NamespaceIndex,
    intel: &CodeIntelConfig,
    importer: &&'a String,
) -> Option<ResolvedImporter<'a>> {
    let importer: &'a String = importer;
    let entry = store.lookup(importer.as_str())?;
    let resolver = resolvers
        .entry(entry.language.clone())
        .or_insert_with_key(|lang| ModuleResolver::for_stitch(lang, store))
        .as_mut()?;
    let l1 = match store.read_l1_by_hex(&entry.hash_hex) {
        Ok(l1) => l1?,
        Err(error) => {
            tracing::debug!(importer = %importer, %error, "module stitch: outline unreadable — skipping");
            return None;
        }
    };
    let indexed = |rel: &str| store.lookup(rel).is_some();
    let mut probes = ProbeSet::default();
    let imports = resolver.resolve(
        &mut Probe {
            root,
            indexed: &indexed,
            probes: &mut probes,
        },
        namespaces,
        intel,
        importer,
        &entry.hash_hex,
        &l1,
    );
    let join = resolver.join(
        store,
        &mut Probe {
            root,
            indexed: &indexed,
            probes: &mut probes,
        },
        intel,
        importer,
        &entry.hash_hex,
        &imports,
    );
    (!imports.is_empty() || join.probed).then_some((importer, imports, probes, join.edges))
}

/// Fold one importer's resolved imports into its file edges.
fn file_edges(importer: &str, imports: Vec<ModuleImport>) -> FileEdgesBuilder {
    let mut edges = FileEdgesBuilder::default();
    for import in imports {
        match import.target {
            ModuleTarget::Files(files) => {
                for file in files.iter().filter(|file| file.as_str() != importer) {
                    edges.hit_at(RelPath::from(file.as_str()), import.anchor, import.kind);
                }
            }
            ModuleTarget::External => edges.external(),
            ModuleTarget::Unresolved => edges.unresolved(&import.specifier),
            ModuleTarget::SelfFile | ModuleTarget::InScope => {}
        }
    }
    edges
}

/// `dir` joined with `rel`, where an empty `dir` is the repository root.
pub(crate) fn join(dir: &str, rel: &str) -> String {
    match (dir.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (false, true) => dir.to_string(),
        (false, false) => format!("{dir}/{rel}"),
    }
}

/// The directory of a repo-relative file path (`""` at the root).
pub(crate) fn parent_dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// `rel` resolved against the directory `dir` with its `.` and `..` components folded away, or
/// `None` when it is absolute, empty, or climbs out of the repository root.
pub(crate) fn join_normalized(dir: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') || rel.split('/').all(|part| matches!(part, "" | ".")) {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    let mut named = false;
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => {
                parts.push(name);
                named = true;
            }
        }
    }
    (named && !parts.is_empty()).then(|| parts.join("/"))
}

/// `rel` with the directory `dir` stripped, or `None` when `rel` is not under it.
pub(crate) fn strip_dir<'a>(rel: &'a str, dir: &str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(rel);
    }
    rel.strip_prefix(dir)?.strip_prefix('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(anchor: u32, specifier: &str, target: ModuleTarget) -> ModuleImport {
        ModuleImport {
            anchor,
            specifier: specifier.to_string(),
            target,
            kind: EdgeKinds::IMPORT,
        }
    }

    #[test]
    fn file_edges_count_each_outcome_and_drop_self_targets() {
        let edges = file_edges(
            "pkg/a.go",
            vec![
                import(
                    9,
                    "example.com/m/pkg",
                    ModuleTarget::Files(vec!["pkg/a.go".to_string(), "pkg/b.go".to_string()]),
                ),
                import(4, "fmt", ModuleTarget::External),
                import(20, "example.com/m/gone", ModuleTarget::Unresolved),
                import(30, "self::inner", ModuleTarget::SelfFile),
                import(
                    2,
                    "example.com/m/pkg",
                    ModuleTarget::Files(vec!["pkg/b.go".to_string()]),
                ),
            ],
        )
        .finish();
        let targets: Vec<(&str, u32)> = edges
            .edges
            .iter()
            .map(|edge| (edge.target.as_str().unwrap(), edge.local_start))
            .collect();
        assert_eq!(targets, [("pkg/b.go", 2)]);
        assert_eq!((edges.external, edges.unresolved), (1, 1));
        assert_eq!(edges.unresolved_specifiers, ["example.com/m/gone"]);
    }

    #[test]
    fn a_module_declaration_and_a_use_of_one_file_make_one_edge_of_both_kinds() {
        let declared = |anchor, target: &str| ModuleImport {
            kind: EdgeKinds::MODULE_DECL,
            ..import(anchor, "mod a", ModuleTarget::Files(vec![target.to_string()]))
        };
        let edges = file_edges(
            "src/lib.rs",
            vec![
                declared(4, "src/a.rs"),
                declared(10, "src/b.rs"),
                import(30, "self::b::B", ModuleTarget::Files(vec!["src/b.rs".to_string()])),
                import(40, "Kind::*", ModuleTarget::InScope),
            ],
        )
        .finish();
        let kinds: Vec<(&str, EdgeKinds, u32)> = edges
            .edges
            .iter()
            .map(|edge| (edge.target.as_str().unwrap(), edge.kinds, edge.local_start))
            .collect();
        assert_eq!(
            kinds,
            [
                ("src/a.rs", EdgeKinds::MODULE_DECL, 4),
                ("src/b.rs", EdgeKinds::MODULE_DECL.union(EdgeKinds::IMPORT), 30),
            ],
            "the runtime import anchors the edge"
        );
        assert_eq!(
            (edges.external, edges.unresolved),
            (0, 0),
            "an in-scope path is not counted"
        );
    }

    #[test]
    fn path_helpers_treat_the_empty_dir_as_the_root() {
        assert_eq!(join("", "src"), "src");
        assert_eq!(join("a", ""), "a");
        assert_eq!(join("a", "b.rs"), "a/b.rs");
        assert_eq!(parent_dir("a/b/c.rs"), "a/b");
        assert_eq!(parent_dir("c.rs"), "");
        assert_eq!(strip_dir("a/b/c.rs", "a"), Some("b/c.rs"));
        assert_eq!(strip_dir("ab/c.rs", "a"), None);
        assert_eq!(strip_dir("c.rs", ""), Some("c.rs"));
    }

    #[test]
    fn join_normalized_folds_dots_and_refuses_an_escape() {
        assert_eq!(join_normalized("a/b", "../c/./d.sh").as_deref(), Some("a/c/d.sh"));
        assert_eq!(join_normalized("", "x/y").as_deref(), Some("x/y"));
        assert_eq!(join_normalized("a", "../../x"), None);
        assert_eq!(join_normalized("a", "/etc/x"), None);
        assert_eq!(join_normalized("a", "."), None);
    }

    /// A Java importer is stitched twice, by the binding join and then here. The manifest this stitch
    /// writes replaces the join's, so it must still name every probe row either stitch wrote, and the
    /// file-edge row must still hold the files the join bound.
    #[cfg(feature = "code-intel-stack")]
    #[test]
    fn a_java_importer_keeps_the_probes_and_edges_of_both_stitches() {
        use crate::config::ConfigV1;
        use crate::index::view::Part;
        use crate::scanner::{EmbedMode, ScanSource, scan};
        use crate::store::{Store, VIEW_WORKING};

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [
            ("src/b/Util.java", "package b;\npublic class Util {}\n"),
            ("src/c/One.java", "package c;\npublic class One {}\n"),
            ("src/c/Two.java", "package c;\npublic class Two {}\n"),
            (
                "src/a/Main.java",
                "package a;\nimport b.Util;\nimport c.*;\nclass Main { Util u; }\n",
            ),
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let mut config = ConfigV1::with_defaults();
        config.code_intel.precise_resolution = true;
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan(
            root,
            &mut store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("scan");
        let db = store.index_db.clone().expect("index");
        let importer = RelPath::from("src/a/Main.java");

        let rows = db.writer().import_rows(&importer).expect("rows");
        let mut targets: Vec<&str> = rows.edges.iter().filter_map(|edge| edge.target.as_str()).collect();
        targets.sort_unstable();
        assert_eq!(targets, ["src/b/Util.java", "src/c/One.java", "src/c/Two.java"]);

        assert_eq!((rows.external, rows.unresolved), (0, 0));
        assert!(rows.unresolved_specifiers.len() <= crate::index::keys::MAX_UNRESOLVED_SPECIFIERS);
        let mut manifest = rows.probes.clone();
        manifest.sort_unstable();
        let mut stored: Vec<_> = db
            .scoped_for_test(Part::ImportersByProbe)
            .prefix(&[])
            .filter_map(|row| row.ok())
            .filter(|(key, _)| crate::index::keys::parse_importer_by_probe(key.as_ref()).as_ref() == Some(&importer))
            .map(|(key, _)| {
                <[u8; crate::index::keys::PROBE_HASH_LEN]>::try_from(&key[..crate::index::keys::PROBE_HASH_LEN])
                    .expect("hash")
            })
            .collect();
        stored.sort_unstable();
        assert!(!manifest.is_empty(), "the importer records its probes");
        assert_eq!(manifest, stored, "the manifest names every probe row of the importer");
    }

    #[test]
    fn every_module_resolver_language_builds_a_resolver() {
        for language in [
            "rust",
            "go",
            "proto",
            "starlark",
            "hcl",
            "terraform",
            "bash",
            "java",
            "csharp",
            "kotlin",
            "scala",
            "php",
            "ruby",
            "swift",
            "solidity",
        ] {
            assert!(ModuleResolver::supports(language), "{language}");
            assert!(ModuleResolver::for_language(language).is_some(), "{language}");
        }
        assert!(!ModuleResolver::supports("sql"));
    }

    #[test]
    fn only_a_top_level_go_file_changes_a_root_listing() {
        assert!(ModuleResolver::lists_in_root("app.go"));
        assert!(ModuleResolver::lists_in_root("app_test.go"));
        assert!(!ModuleResolver::lists_in_root("cmd/main.go"));
        assert!(!ModuleResolver::lists_in_root("tsconfig.json"));
        assert!(!ModuleResolver::lists_in_root("main.rs"));
    }
}
