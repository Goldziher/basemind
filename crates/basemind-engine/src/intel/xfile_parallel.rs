//! The driver of the cross-file stitch: importers resolve in parallel, rows are staged in order.
//!
//! Resolving one importer reads only shared, read-only state (the resident facts, the catalogue of
//! blobs, the index entries) and writes nothing, so importers are independent. The stitch cuts the
//! sorted importers into weight-bounded chunks ([`crate::chunk_drive`]), resolves each chunk on the
//! scan's rayon pool, and stages the chunk's rows serially, in importer order, before the next chunk
//! starts. What is live at once is one chunk's results, not the corpus's.
//!
//! Determinism: an importer's rows are a function of its own facts and the tree alone, never of which
//! worker resolved it or what that worker resolved before. The resolvers are stateless across
//! importers in what they answer (the JS resolver forgets its cache at [`SpecifierResolver::begin_importer`],
//! the others cache only answers that are the same for every importer), the shared probe memo
//! returns what the file system returned, and the results come back in the order of the sorted keys,
//! so the batch the writer sees is the sequential run's batch.
//!
//! Each worker takes a set of per-language resolvers from the pass's pool for the length of one
//! importer and returns it afterwards. The pool holds at most as many sets as there were workers
//! resolving at once, so a resolver is built a handful of times per pass, not once per importer.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ahash::AHashMap;
use rayon::prelude::*;

use super::{
    COMMIT_BATCH, FactsCatalog, FileEdgesBuilder, FileFacts, Unbound, indexed_submodule, resolve_export_transitively,
};
#[cfg(all(test, feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::chunk_drive::drive_chunks_governed;
use crate::chunk_drive::{ChunkCut, drive_chunks_pipelined};
use crate::index::IndexDb;
use crate::index::keys::{FileEdges, ProbeHash};
use crate::intel::model::ImportEdge;
use crate::intel::resolver::{FsProbeCache, ProbeSet, SpecifierResolver};
use crate::intel::stage_budget::BudgetedWriter;
use crate::path::RelPath;
use crate::scanner_lanes::LANE_RESOLVE_XFILE_STITCH;
use crate::spans;
use crate::store::Store;

/// A chunk keeps at least this many importers per pool worker however heavy they are, so every
/// worker has several importers left until the chunk's last one and the straggler tail stays short.
const STITCH_MIN_IMPORTERS_PER_WORKER: usize = 4;

/// Importers resolved per chunk at most.
const STITCH_CHUNK_IMPORTERS: usize = 1024;

/// Import bindings and in-file use sites a chunk may hold at most; a chunk of generated files with
/// thousands of imports each is cut short of [`STITCH_CHUNK_IMPORTERS`].
const STITCH_CHUNK_WEIGHT: u64 = 32 * 1024;

/// How the importers of a stitch are run.
#[derive(Clone, Copy)]
pub(super) enum Exec {
    /// Chunks resolve on the current rayon pool, all workers sharing one probe memo.
    Parallel,
    /// One importer after another on the calling thread, every probe reaching the file system: the
    /// sequential implementation the parallel one must match row for row.
    #[cfg(all(test, feature = "code-intel-js", feature = "code-intel-stack"))]
    Reference,
}

impl Exec {
    fn probe_cache(self) -> FsProbeCache {
        match self {
            Self::Parallel => FsProbeCache::default(),
            #[cfg(all(test, feature = "code-intel-js", feature = "code-intel-stack"))]
            Self::Reference => FsProbeCache::disabled(),
        }
    }
}

/// One import binding's cross-file edges: the definition it resolved to and every use site that
/// reaches it across the import.
struct Binding {
    def: RelPath,
    name_start: u32,
    use_starts: Vec<u32>,
}

/// Everything one importer's stitch writes, resolved and ready to stage.
struct Stitched {
    importer: RelPath,
    bindings: Vec<Binding>,
    targets: Vec<(u32, RelPath, u32)>,
    probe_hashes: Vec<ProbeHash>,
    /// Whether the importer has `import_targets` / `importers_by_probe` rows to write.
    writes_probes: bool,
    file_edges: FileEdges,
}

type Resolvers = AHashMap<String, Option<SpecifierResolver>>;

/// Sets of per-language resolvers handed to the workers one importer at a time.
#[derive(Default)]
struct ResolverPool {
    idle: Mutex<Vec<Resolvers>>,
}

impl ResolverPool {
    fn take(&self) -> Resolvers {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default()
    }

    fn put(&self, resolvers: Resolvers) {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner).push(resolvers);
    }
}

/// What every worker of one stitch shares.
struct Pass<'a> {
    root: &'a Path,
    store: &'a Store,
    importers: &'a AHashMap<String, FileFacts>,
    catalog: FactsCatalog<'a>,
    fs: std::sync::Arc<FsProbeCache>,
    resolvers: ResolverPool,
    exec: Exec,
}

/// The serial side of the stitch: the batch the rows are staged into.
struct Staging<'a> {
    batch: BudgetedWriter<'a>,
    edges: usize,
}

/// Stitch cross-file edges for `importers` into `index_db`; see [`super::stitch_cross_file_edges`].
pub(super) fn stitch(
    root: &Path,
    store: &Store,
    index_db: &IndexDb,
    importers: &AHashMap<String, FileFacts>,
    exec: Exec,
) -> bool {
    if importers.is_empty() {
        return true;
    }
    let _lane = spans::scan_lane(LANE_RESOLVE_XFILE_STITCH).entered();
    let pass = Pass {
        root,
        store,
        importers,
        catalog: FactsCatalog::new(store, importers),
        fs: std::sync::Arc::new(exec.probe_cache()),
        resolvers: ResolverPool::default(),
        exec,
    };
    pass.warm_workspace();
    let mut keys: Vec<&String> = importers.keys().collect();
    keys.sort_unstable();
    let min_items = STITCH_MIN_IMPORTERS_PER_WORKER * rayon::current_num_threads();
    let cut = || Some(ChunkCut::new(STITCH_CHUNK_IMPORTERS, STITCH_CHUNK_WEIGHT).with_min_items(min_items));
    let span = tracing::Span::current();
    let (committed, edges) = match exec {
        Exec::Parallel => drive_chunks_pipelined(
            &keys,
            cut,
            |key| pass.weight(key),
            |chunk| pass.resolve_chunk(chunk, &span),
            || Staging::new(index_db),
            |staging, resolved| staging.stage(resolved),
            Staging::finish,
        ),
        #[cfg(all(test, feature = "code-intel-js", feature = "code-intel-stack"))]
        Exec::Reference => {
            let mut staging = Staging::new(index_db);
            drive_chunks_governed(
                &mut staging,
                &keys,
                cut,
                |_, key| pass.weight(key),
                |_, chunk| pass.resolve_chunk(chunk, &span),
                |staging, resolved| staging.stage(resolved),
            );
            staging.finish()
        }
    };
    if committed {
        tracing::debug!(edges, "cross-file stitch: staged cross-file resolved edges");
    }
    committed
}

impl Pass<'_> {
    /// Find the JS/TS workspace packages before the workers start, when any importer is JS/TS, so
    /// no worker waits on the walk from inside the parallel phase.
    #[cfg(feature = "code-intel-js")]
    fn warm_workspace(&self) {
        let has_js = self.importers.keys().any(|key| {
            self.store
                .lookup(key)
                .is_some_and(|file| SpecifierResolver::is_js(&file.language))
        });
        if has_js {
            self.fs.workspace(self.root);
        }
    }

    #[cfg(not(feature = "code-intel-js"))]
    fn warm_workspace(&self) {}

    /// The cost of resolving `key`: its import bindings and the use sites the stitch redirects.
    fn weight(&self, key: &str) -> u64 {
        let facts = &self.importers[key];
        u64::try_from(facts.imports.len() + facts.import_uses.len()).unwrap_or(u64::MAX)
    }

    /// Resolve `chunk`'s importers, in key order. Workers run under `span`, the lane's, so their
    /// events stay in its subtree.
    fn resolve_chunk(&self, chunk: &[&String], span: &tracing::Span) -> Vec<Stitched> {
        match self.exec {
            Exec::Parallel => chunk
                .par_iter()
                .filter_map(|key| span.in_scope(|| self.resolve_importer(key)))
                .collect(),
            #[cfg(all(test, feature = "code-intel-js", feature = "code-intel-stack"))]
            Exec::Reference => chunk.iter().filter_map(|key| self.resolve_importer(key)).collect(),
        }
    }

    /// One importer's rows, or `None` when it imports nothing or its language has no resolver.
    fn resolve_importer(&self, key: &str) -> Option<Stitched> {
        let facts = &self.importers[key];
        if facts.imports.is_empty() {
            return None;
        }
        let language = self.store.lookup(key)?.language.clone();
        let mut resolvers = self.resolvers.take();
        let stitched = self.resolve_with(&mut resolvers, &language, key, facts);
        self.resolvers.put(resolvers);
        stitched
    }

    fn resolve_with(
        &self,
        resolvers: &mut Resolvers,
        language: &str,
        key: &str,
        facts: &FileFacts,
    ) -> Option<Stitched> {
        let resolver = resolvers
            .entry(language.to_string())
            .or_insert_with_key(|lang| SpecifierResolver::for_stitch(lang, self.store, &self.fs))
            .as_ref()?;
        resolver.begin_importer();
        let mut run = ImporterRun {
            pass: self,
            resolver,
            key,
            facts,
            probes: ProbeSet::default(),
            targets: Vec::new(),
            file_edges: FileEdgesBuilder::default(),
            bindings: Vec::new(),
        };
        for import in &facts.imports {
            run.stitch_import(import);
        }
        Some(run.finish())
    }
}

/// The resolution of one importer's imports.
struct ImporterRun<'p, 'a> {
    pass: &'p Pass<'a>,
    resolver: &'p SpecifierResolver,
    key: &'p str,
    facts: &'p FileFacts,
    probes: ProbeSet,
    targets: Vec<(u32, RelPath, u32)>,
    file_edges: FileEdgesBuilder,
    bindings: Vec<Binding>,
}

impl ImporterRun<'_, '_> {
    fn stitch_import(&mut self, import: &ImportEdge) {
        let pass = self.pass;
        let (root, store) = (pass.root, pass.store);
        let resolved = self.resolver.resolve(root, self.key, import, &mut self.probes);
        let target_rel = resolved.clone().filter(|target| store.lookup(target).is_some());
        let Some(target_rel) = target_rel else {
            self.unindexed(resolved.as_ref(), import);
            return;
        };
        // A file is never its own import target: `from . import a` in `pkg/__init__.py` resolves the
        // package to the importer itself. It records no file edge, but the name still binds to the
        // package's own exports first and falls back to a submodule when none does.
        if target_rel.as_str() != Some(self.key) {
            self.file_edges.hit(target_rel.clone(), import);
        }
        if import.is_type || import.module_only {
            return;
        }
        let Some(wanted) = import
            .imported
            .as_deref()
            .or_else(|| self.resolver.default_export_name())
        else {
            return;
        };
        let bound = resolve_export_transitively(
            root,
            store,
            &pass.catalog,
            self.resolver,
            target_rel,
            wanted,
            &mut self.probes,
        );
        match bound {
            Ok((def, name_start)) => self.bind(import, def, name_start),
            Err(Unbound::Module | Unbound::Absent) => {}
            Err(Unbound::Package(package, name)) => {
                let terminal = ImportEdge {
                    imported: Some(name),
                    ..import.clone()
                };
                if let Some(submodule) = self.submodule(Some(&package), &terminal) {
                    self.file_edges.hit(submodule, import);
                }
            }
        }
    }

    /// `import` named no indexed file. The module's file decides whether it has submodules, indexed
    /// or not.
    fn unindexed(&mut self, package: Option<&RelPath>, import: &ImportEdge) {
        match self.submodule(package, import) {
            Some(submodule) => self.file_edges.hit(submodule, import),
            None => {
                tracing::debug!(
                    importer = %self.key,
                    specifier = %import.specifier,
                    "cross-file stitch: specifier did not resolve to an indexed file — skipping"
                );
                self.file_edges.miss(import);
            }
        }
    }

    fn submodule(&mut self, package: Option<&RelPath>, import: &ImportEdge) -> Option<RelPath> {
        indexed_submodule(
            self.pass.root,
            self.pass.store,
            self.resolver,
            self.key,
            package,
            import,
            &mut self.probes,
        )
    }

    /// Record `import` as bound to the export at `name_start` of `def`, with every use site of the
    /// binding.
    fn bind(&mut self, import: &ImportEdge, def: RelPath, name_start: u32) {
        self.targets.push((import.local_start, def.clone(), name_start));
        let mut use_starts: Vec<u32> = vec![import.local_start];
        for edge in &self.facts.import_uses {
            if edge.def_start == import.local_start && !use_starts.contains(&edge.use_start) {
                use_starts.push(edge.use_start);
            }
        }
        self.bindings.push(Binding {
            def,
            name_start,
            use_starts,
        });
    }

    fn finish(self) -> Stitched {
        Stitched {
            importer: RelPath::from(self.key),
            bindings: self.bindings,
            writes_probes: !self.probes.is_empty() || !self.targets.is_empty(),
            probe_hashes: self.probes.hashes(),
            targets: self.targets,
            file_edges: self.file_edges.finish(),
        }
    }
}

impl<'a> Staging<'a> {
    fn new(index_db: &'a IndexDb) -> Self {
        Self {
            batch: BudgetedWriter::new(index_db, COMMIT_BATCH, "cross-file stitch"),
            edges: 0,
        }
    }

    /// Commit what is left; whether every commit succeeded, and the edges staged.
    fn finish(self) -> (bool, usize) {
        (self.batch.finish(), self.edges)
    }

    /// Stage a chunk's rows into the batch, importer by importer in the order given.
    fn stage(&mut self, resolved: Vec<Stitched>) {
        for stitched in resolved {
            self.stage_edges(&stitched);
            if stitched.writes_probes {
                self.batch
                    .writer()
                    .upsert_import_probes(&stitched.importer, &stitched.targets, &stitched.probe_hashes);
                self.batch.item_staged();
            }
            self.batch
                .writer()
                .upsert_file_edges(&stitched.importer, &stitched.file_edges);
            self.batch.item_staged();
        }
    }

    fn stage_edges(&mut self, stitched: &Stitched) {
        for binding in &stitched.bindings {
            for &use_start in &binding.use_starts {
                let staged = self.batch.writer().upsert_cross_file_edge(
                    &binding.def,
                    binding.name_start,
                    &stitched.importer,
                    use_start,
                );
                match staged {
                    Ok(()) => {
                        self.edges += 1;
                        self.batch.item_staged();
                    }
                    Err(error) => tracing::warn!(
                        importer = %stitched.importer,
                        target = %binding.def,
                        %error,
                        "cross-file stitch: failed to stage edge — skipping"
                    ),
                }
            }
        }
    }
}
