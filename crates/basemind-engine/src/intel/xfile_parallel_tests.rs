//! The parallel cross-file stitch against its sequential reference: a repository of about fifty
//! TS, JS and Python files with relative imports, barrels, re-export cycles, tsconfig path aliases
//! and a workspace package. The reference runs the importers one after another with every probe
//! reaching the file system; the parallel run shares one probe memo across the pool's workers.

use std::fs;
use std::path::Path;

use ahash::AHashMap;
use tempfile::TempDir;

use super::parallel::{Exec, stitch};
use super::*;
use crate::index::ResolutionRow;
use crate::index::keys::{importers_by_probe_prefix, probe_hash, refs_by_def_prefix};
use crate::intel::model::{FileResolvedRefs, NamedReexport, ResolvedEdge};
use crate::intel::resolver::FsProbeCache;
use crate::path::RelPath;
use crate::store::{FileEntry, Store, VIEW_WORKING, init_isolated_cache};

/// A salt for one test's blob hashes: the blob namespace is shared by every test of the process, so
/// each test's hashes carry a salt of their own.
fn next_salt() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0x5717_c400);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// One file of the fixture repository: its text on disk and its resolution facts.
struct Spec {
    rel: String,
    language: &'static str,
    source: String,
    imports: Vec<ImportEdge>,
    exports: Vec<ExportEdge>,
    reexports: Vec<ReexportEdge>,
    uses: Vec<ResolvedEdge>,
    /// Whether the stitch is handed this file's facts; a file that is not is a hop, read from its blob.
    resident: bool,
}

impl Spec {
    fn new(rel: &str, language: &'static str) -> Self {
        Self {
            rel: rel.to_string(),
            language,
            source: format!("// {rel}\n"),
            imports: Vec::new(),
            exports: Vec::new(),
            reexports: Vec::new(),
            uses: Vec::new(),
            resident: true,
        }
    }

    fn hop(mut self) -> Self {
        self.resident = false;
        self
    }

    fn exporting(mut self, name: &str, start: u32) -> Self {
        self.exports.push(ExportEdge {
            name: name.to_string(),
            name_start: start,
        });
        self
    }

    fn importing(mut self, edge: ImportEdge) -> Self {
        let local_start = edge.local_start;
        self.imports.push(edge);
        for offset in [1, 2] {
            self.uses.push(ResolvedEdge {
                use_start: local_start + 1000 * offset,
                use_end: local_start + 1000 * offset + 1,
                def_start: local_start,
                def_end: local_start + 1,
            });
        }
        self
    }

    fn forwarding(mut self, reexport: ReexportEdge) -> Self {
        self.reexports.push(reexport);
        self
    }

    fn refs(&self) -> FileResolvedRefs {
        let mut refs = FileResolvedRefs::new(self.language);
        refs.imports = self.imports.clone();
        refs.exports = self.exports.clone();
        refs.reexports = self.reexports.clone();
        refs
    }
}

fn import(local: &str, specifier: &str, imported: Option<&str>, start: u32) -> ImportEdge {
    ImportEdge {
        local: local.to_string(),
        specifier: specifier.to_string(),
        imported: imported.map(str::to_string),
        is_type: false,
        local_start: start,
        module_only: false,
    }
}

fn type_import(local: &str, specifier: &str, start: u32) -> ImportEdge {
    ImportEdge {
        is_type: true,
        ..import(local, specifier, Some(local), start)
    }
}

fn side_effect(specifier: &str, start: u32) -> ImportEdge {
    ImportEdge {
        module_only: true,
        ..import("", specifier, None, start)
    }
}

fn star(specifier: &str, start: u32) -> ReexportEdge {
    ReexportEdge {
        specifier: specifier.to_string(),
        specifier_start: start,
        named: None,
        is_type: false,
    }
}

fn named(specifier: &str, start: u32, exported: &str, imported: &str) -> ReexportEdge {
    ReexportEdge {
        named: Some(NamedReexport {
            exported: exported.to_string(),
            imported: imported.to_string(),
        }),
        ..star(specifier, start)
    }
}

const TSCONFIG: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;

/// The repository: every indexed file of the fixture.
fn repository() -> Vec<Spec> {
    let mut files = vec![
        // The workspace package `@acme/ui`, entered through a barrel that forwards two modules.
        Spec::new("packages/ui/src/index.ts", "typescript")
            .forwarding(star("./button", 10))
            .forwarding(named("./fmt", 30, "format", "fmt"))
            .hop(),
        Spec::new("packages/ui/src/button.ts", "typescript").exporting("Button", 5),
        Spec::new("packages/ui/src/fmt.ts", "typescript").exporting("fmt", 7),
        // The files the importers share.
        Spec::new("src/util.ts", "typescript")
            .exporting("helper", 3)
            .exporting("default", 40),
        Spec::new("src/dflt.ts", "typescript").exporting("default", 9),
        Spec::new("src/types.ts", "typescript").exporting("T", 12),
        Spec::new("src/side.ts", "typescript"),
        // A cycle of star re-exports, and an import of a name neither file defines.
        Spec::new("src/loop1.ts", "typescript")
            .forwarding(star("./loop2", 1))
            .hop(),
        Spec::new("src/loop2.ts", "typescript")
            .forwarding(star("./loop1", 1))
            .hop(),
        Spec::new("src/loop_user.ts", "typescript").importing(import("nothing", "./loop1", Some("nothing"), 11)),
        // Two files importing each other's exports.
        Spec::new("src/cyc_a.ts", "typescript")
            .exporting("a", 4)
            .importing(import("b", "./cyc_b", Some("b"), 20)),
        Spec::new("src/cyc_b.ts", "typescript")
            .exporting("b", 6)
            .importing(import("a", "./cyc_a", Some("a"), 22)),
        Spec::new("src/sub/deep.ts", "typescript")
            .importing(import("helper", "../util", Some("helper"), 5))
            .importing(import("a1", "../../lib/a1", Some("a1"), 50)),
        Spec::new("src/legacy.js", "javascript").importing(import("helper", "./util.js", Some("helper"), 8)),
    ];
    let mut barrel = Spec::new("lib/index.ts", "typescript").hop();
    for i in 0..8 {
        files.push(Spec::new(&format!("lib/a{i}.ts"), "typescript").exporting(&format!("a{i}"), 10 + i));
        barrel = barrel.forwarding(star(&format!("./a{i}"), 100 + i));
    }
    files.push(barrel);
    for i in 0..12u32 {
        let alias = format!("a{}", i % 8);
        files.push(
            Spec::new(&format!("src/m{i}.ts"), "typescript")
                .importing(import("Button", "@acme/ui", Some("Button"), 10))
                .importing(import("format", "@acme/ui", Some("format"), 30))
                .importing(import(&alias, &format!("@lib/a{}", i % 8), Some(&alias), 50))
                .importing(import("a3", "../lib", Some("a3"), 70))
                .importing(import("helper", "./util", Some("helper"), 90))
                .importing(import("dflt", "./dflt", None, 110))
                .importing(type_import("T", "./types", 130))
                .importing(side_effect("./side", 150))
                .importing(import("gone", "./nope", Some("gone"), 170))
                .importing(import("React", "react", Some("React"), 190)),
        );
    }
    files.extend(python_files());
    files
}

fn python_files() -> Vec<Spec> {
    let mut files = vec![
        Spec::new("pkg/__init__.py", "python")
            .importing(import("run", ".core", Some("run"), 6))
            .hop(),
        Spec::new("pkg/core.py", "python").exporting("run", 4),
        Spec::new("pkg/views.py", "python").exporting("view", 4),
        Spec::new("pkg/sub/__init__.py", "python"),
        Spec::new("pkg/sub/leaf.py", "python").exporting("leaf", 4),
        Spec::new("app/helpers.py", "python").exporting("h", 4),
    ];
    for i in 0..6 {
        files.push(
            Spec::new(&format!("app/m{i}.py"), "python")
                .importing(import("run", "pkg", Some("run"), 10))
                .importing(import("views", "pkg", Some("views"), 30))
                .importing(import("run", "pkg.core", Some("run"), 50))
                .importing(import("leaf", "pkg.sub", Some("leaf"), 70))
                .importing(import("pkg", "pkg.core", None, 90))
                .importing(import("h", ".helpers", Some("h"), 110))
                .importing(import("sibling", ".", Some("helpers"), 130)),
        );
    }
    files
}

/// The fixture written under a fresh root and indexed in a fresh store, with the facts of the files
/// the stitch is handed.
struct World {
    _tmp: TempDir,
    store: Store,
    importers: AHashMap<String, FileFacts>,
}

fn write(root: &Path, rel: &str, body: &str) {
    let abs = root.join(rel);
    fs::create_dir_all(abs.parent().expect("parent")).expect("mkdir");
    fs::write(abs, body).expect("write");
}

fn world(salt: u64) -> World {
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write(root, "tsconfig.json", TSCONFIG);
    write(root, "pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    write(
        root,
        "packages/ui/package.json",
        r#"{"name":"@acme/ui","main":"src/index.ts"}"#,
    );
    let mut store = Store::open(root, VIEW_WORKING).expect("open store");
    let mut importers = AHashMap::new();
    for (index, spec) in repository().into_iter().enumerate() {
        write(root, &spec.rel, &spec.source);
        let hash_hex = format!("{salt:016x}{index:048x}");
        store
            .write_resolved_hex(&hash_hex, &spec.refs())
            .expect("write the facts blob");
        store.upsert(
            spec.rel.as_str(),
            FileEntry {
                hash_hex,
                language: spec.language.to_string(),
                size_bytes: spec.source.len() as u64,
                mtime: 0,
                extract_epoch: 0,
                content_key: None,
                lines: 1,
                git_oid: None,
                chunk_stamp: None,
            },
        );
        if spec.resident && !spec.imports.is_empty() {
            let import_uses = ImportUses::from_edges(&spec.imports, &spec.uses);
            importers.insert(
                spec.rel.clone(),
                FileFacts {
                    imports: spec.imports,
                    exports: spec.exports,
                    reexports: spec.reexports,
                    import_uses,
                },
            );
        }
    }
    World {
        _tmp: tmp,
        store,
        importers,
    }
}

/// Stitch a fresh world with `exec` and return every resolution row it wrote.
fn rows_of(exec: Exec, salt: u64) -> Vec<ResolutionRow> {
    let world = world(salt);
    let index_db = world.store.index_db.as_ref().expect("index db");
    assert!(stitch(
        world.store.root.as_path(),
        &world.store,
        index_db,
        &world.importers,
        exec,
        &crate::scanner::ScanCancel::new(),
    ));
    index_db.resolution_rows().expect("rows")
}

fn rows_in(rows: &[ResolutionRow], keyspace: &str) -> usize {
    rows.iter().filter(|(name, _, _)| *name == keyspace).count()
}

fn on_pool<R: Send>(threads: usize, work: impl FnOnce() -> R + Send) -> R {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("pool")
        .install(work)
}

#[test]
fn the_parallel_stitch_writes_the_rows_of_the_sequential_reference() {
    let salt = next_salt();
    let reference = rows_of(Exec::Reference, salt);
    let parallel = on_pool(4, || rows_of(Exec::Parallel, salt));

    assert!(
        rows_in(&reference, "refs_by_def") > 100,
        "the fixture must bind edges, or the comparison proves nothing: {} rows",
        rows_in(&reference, "refs_by_def")
    );
    assert!(rows_in(&reference, "import_targets") > 50);
    assert!(rows_in(&reference, "importers_by_probe") > 50);
    assert!(
        reference == parallel,
        "the parallel stitch diverged from the sequential reference"
    );
}

#[test]
fn a_stitch_under_a_tripped_token_stages_nothing_and_is_not_complete() {
    let world = world(next_salt());
    let index_db = world.store.index_db.as_ref().expect("index db");
    let cancel = crate::scanner::ScanCancel::new();
    cancel.cancel();

    let complete = on_pool(4, || {
        stitch(
            world.store.root.as_path(),
            &world.store,
            index_db,
            &world.importers,
            Exec::Parallel,
            &cancel,
        )
    });

    assert!(
        !complete,
        "a stitch that stopped before its first chunk is not a complete one"
    );
    assert!(
        index_db.resolution_rows().expect("rows").is_empty(),
        "a stopped stitch stages no edges"
    );
}

#[test]
fn the_fixture_binds_what_each_resolution_path_should() {
    let rows = rows_of(Exec::Parallel, next_salt());
    let defined = |rel: &str, start: u32| {
        let prefix = refs_by_def_prefix(&RelPath::from(rel), start);
        rows.iter()
            .filter(|(name, key, _)| *name == "refs_by_def" && key.starts_with(&prefix))
            .count()
    };
    // Every binding stages the import and its two use sites.
    assert!(
        defined("src/util.ts", 3) >= (12 + 2) * 3,
        "a relative import, `../util` and `./util.js`"
    );
    assert!(defined("src/dflt.ts", 9) >= 12 * 3, "a default import binds `default`");
    assert!(
        defined("packages/ui/src/button.ts", 5) >= 12 * 3,
        "a workspace package through a star re-export"
    );
    assert!(
        defined("packages/ui/src/fmt.ts", 7) >= 12 * 3,
        "a named re-export renames"
    );
    assert!(defined("lib/a3.ts", 13) >= 12 * 3, "a tsconfig alias and a barrel");
    assert!(
        defined("pkg/core.py", 4) >= 6 * 3 * 2,
        "a Python package re-export and a direct import"
    );
    assert_eq!(defined("src/types.ts", 12), 0, "a type-only import binds nothing");

    let probed = |rel: &str| {
        let prefix = importers_by_probe_prefix(&probe_hash(rel));
        rows.iter()
            .any(|(name, key, _)| *name == "importers_by_probe" && key.starts_with(&prefix))
    };
    assert!(probed("src/util.ts"), "a hit is a probe");
    assert!(probed("src/nope.ts"), "a failed candidate is a probe");
    assert!(probed("tsconfig.json"), "the governing tsconfig is a probe");
}

#[test]
fn repeated_parallel_runs_on_pools_of_any_size_write_identical_rows() {
    let salt = next_salt();
    let first = on_pool(2, || rows_of(Exec::Parallel, salt));
    for run in 0..6 {
        let threads = [1, 2, 3, 5, 8, 16][run];
        let again = on_pool(threads, || rows_of(Exec::Parallel, salt));
        assert!(first == again, "run {run} on {threads} threads wrote different rows");
    }
}

#[test]
fn a_probed_path_is_stated_once_per_pass_however_many_importers_resolve_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "src/util.ts", "export const helper = 1;\n");
    for i in 0..4 {
        write(tmp.path(), &format!("src/m{i}.ts"), "");
    }
    let cache = std::sync::Arc::new(FsProbeCache::default());
    let resolver = SpecifierResolver::for_language_cached("typescript", &cache).expect("resolver");
    let request = import("helper", "./util", Some("helper"), 0);
    let resolve = |importer: &str| {
        resolver.begin_importer();
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(tmp.path(), importer, &request, &mut probes);
        (hit, probes.hashes())
    };

    let (hit, probes) = resolve("src/m0.ts");
    let after_first = cache.fs_calls();
    assert_eq!(
        hit.and_then(|rel| rel.as_str().map(str::to_string)),
        Some("src/util.ts".to_string())
    );
    assert!(after_first > 0, "the first resolution must reach the file system");

    let (again_hit, again_probes) = resolve("src/m0.ts");
    assert_eq!(
        cache.fs_calls(),
        after_first,
        "the same resolution again must not touch the file system"
    );
    assert_eq!(again_probes, probes, "the memo must not change what is recorded");
    assert!(again_hit.is_some());

    let (_, _) = resolve("src/m1.ts");
    let after_sibling = cache.fs_calls();
    assert!(
        after_sibling - after_first <= after_first,
        "a sibling importer reuses the stats of `src/util.ts` and its extensions: {after_first} then {}",
        after_sibling - after_first
    );
}

#[test]
fn a_python_candidate_is_stated_once_per_pass() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "pkg/core.py", "def run(): ...\n");
    for i in 0..3 {
        write(tmp.path(), &format!("app/m{i}.py"), "");
    }
    let cache = std::sync::Arc::new(FsProbeCache::default());
    let resolver = SpecifierResolver::for_language_cached("python", &cache).expect("resolver");
    let request = import("run", "pkg.core", Some("run"), 0);
    let mut calls = Vec::new();
    for i in 0..3 {
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(tmp.path(), &format!("app/m{i}.py"), &request, &mut probes);
        assert_eq!(
            hit.and_then(|rel| rel.as_str().map(str::to_string)),
            Some("pkg/core.py".to_string())
        );
        assert!(
            probes.contains("pkg/core.py"),
            "a cached answer is still a recorded probe"
        );
        calls.push(cache.fs_calls());
    }
    assert!(calls[0] > 0);
    assert_eq!(calls, vec![calls[0]; 3], "importers 2 and 3 are answered from the memo");
}

#[test]
fn directory_listings_and_shared_parses_resolve_exactly_as_per_path_stats_do() {
    let tmp = TempDir::new().expect("tempdir");
    write(
        tmp.path(),
        "package.json",
        r#"{"private":true,"workspaces":["packages/*"]}"#,
    );
    write(
        tmp.path(),
        "packages/ui/package.json",
        r#"{"name":"@acme/ui","main":"src/index"}"#,
    );
    write(tmp.path(), "packages/ui/src/index.ts", "");
    write(tmp.path(), "packages/ui/src/button.tsx", "");
    write(tmp.path(), "src/app.ts", "");
    write(tmp.path(), "src/util/index.ts", "");
    write(tmp.path(), "src/Mixed.ts", "");
    write(tmp.path(), "src/data.json", "{}");
    let specifiers = [
        "./util",
        "./util/index",
        "./Mixed",
        "./mixed",
        "./data.json",
        "./absent",
        "../packages/ui/src/button",
        "@acme/ui",
        "@acme/ui/button",
        "@acme/missing",
        "left-pad",
    ];
    let resolve_all = |cache: FsProbeCache| {
        let cache = std::sync::Arc::new(cache);
        let resolver = SpecifierResolver::for_language_cached("typescript", &cache).expect("resolver");
        specifiers
            .iter()
            .map(|specifier| {
                resolver.begin_importer();
                let mut probes = ProbeSet::default();
                let hit = resolver.resolve(
                    tmp.path(),
                    "src/app.ts",
                    &import("x", specifier, Some("x"), 0),
                    &mut probes,
                );
                (hit.and_then(|rel| rel.as_str().map(str::to_string)), probes.hashes())
            })
            .collect::<Vec<_>>()
    };

    let cached = resolve_all(FsProbeCache::default());
    let reference = resolve_all(FsProbeCache::disabled());

    assert_eq!(cached, reference);
    assert!(
        cached
            .iter()
            .any(|(hit, _)| hit.as_deref() == Some("src/util/index.ts"))
    );
    assert!(
        cached
            .iter()
            .any(|(hit, _)| hit.as_deref() == Some("packages/ui/src/index.ts"))
    );
}
