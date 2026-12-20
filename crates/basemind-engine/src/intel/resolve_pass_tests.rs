use super::*;
use crate::chunk_drive::drive_chunks;

/// The between-chunk release visits every worker of the pool and returns.
#[test]
fn releasing_worker_heaps_runs_on_every_worker_of_the_pool() {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build().expect("a pool");
    let visited = std::sync::atomic::AtomicUsize::new(0);

    pool.install(|| {
        release_worker_heaps();
        rayon::broadcast(|_| visited.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    });

    assert_eq!(visited.load(std::sync::atomic::Ordering::Relaxed), 3);
}

fn snapshot(rel: &str, size_bytes: u64) -> FileSnapshot {
    FileSnapshot {
        rel: rel.to_string(),
        hash_hex: "0".repeat(64),
        language: "typescript".to_string(),
        size_bytes,
    }
}

/// The pass's own constants — not just the driver — must cut on bytes. A handful of
/// machine-generated files carries more resolved edges than a thousand hand-written ones, so a
/// cut that only counted files would materialise all of them at once.
#[test]
fn the_pass_cut_is_byte_aware_and_not_only_count_aware() {
    let heavy: Vec<FileSnapshot> = (0..8)
        .map(|i| snapshot(&format!("src/generated_{i}.ts"), 8 * 1024 * 1024))
        .collect();

    let mut chunk_sizes = Vec::new();
    drive_chunks(
        &heavy,
        resolve_chunk_cut(1),
        |s| s.size_bytes,
        |chunk| {
            chunk_sizes.push(chunk.len());
            Vec::<()>::new()
        },
        |_| {},
    );

    assert!(
        chunk_sizes.len() > 1,
        "eight 8 MiB files must not ride in one chunk under a {RESOLVE_CHUNK_SOURCE_BYTES}-byte budget"
    );
    assert!(
        heavy.len() < RESOLVE_CHUNK_FILES,
        "the file-count bound must not be what cut these chunks"
    );
    assert_eq!(chunk_sizes.iter().sum::<usize>(), heavy.len());
}

/// Every wave of the pool has several files per worker: a chunk of heavy files is not cut short
/// of `RESOLVE_MIN_FILES_PER_WORKER` files per worker by the byte budget, so the chunk barrier's
/// straggler tail does not leave most of the pool idle.
#[test]
fn a_chunk_keeps_several_files_per_worker_whatever_they_weigh() {
    const WORKERS: usize = 18;
    let heavy: Vec<FileSnapshot> = (0..400)
        .map(|i| snapshot(&format!("src/generated_{i}.ts"), 8 * 1024 * 1024))
        .collect();

    let mut chunk_sizes = Vec::new();
    drive_chunks(
        &heavy,
        resolve_chunk_cut(WORKERS),
        |s| s.size_bytes,
        |chunk| {
            chunk_sizes.push(chunk.len());
            Vec::<()>::new()
        },
        |_| {},
    );

    let minimum = RESOLVE_MIN_FILES_PER_WORKER * WORKERS;
    assert_eq!(chunk_sizes.iter().sum::<usize>(), heavy.len());
    let (last, full) = chunk_sizes.split_last().expect("chunks");
    assert!(full.iter().all(|len| *len == minimum), "full chunks: {full:?}");
    assert!(*last <= minimum, "last chunk: {last}");
}

/// The chunk bounds are what keeps the pass's retained facts flat: a corpus of ordinary files
/// is cut into many small chunks, and no chunk takes more than the pinned files or source bytes.
#[test]
fn a_large_corpus_of_ordinary_files_is_cut_into_bounded_chunks() {
    const FILES: usize = 4_000;
    const ORDINARY_FILE_BYTES: u64 = 18 * 1024;
    let corpus: Vec<FileSnapshot> = (0..FILES)
        .map(|i| snapshot(&format!("src/module_{i:05}.rs"), ORDINARY_FILE_BYTES))
        .collect();
    let sizes = std::cell::RefCell::new(Vec::new());
    drive_chunks(
        &corpus,
        resolve_chunk_cut(8),
        |s| s.size_bytes,
        |chunk| {
            sizes
                .borrow_mut()
                .push((chunk.len(), chunk.iter().map(|s| s.size_bytes).sum::<u64>()));
            Vec::<()>::new()
        },
        |_| {},
    );
    let sizes = sizes.into_inner();

    assert_eq!(sizes.iter().map(|(files, _)| files).sum::<usize>(), FILES);
    assert!(
        sizes.iter().all(|(files, _)| *files <= RESOLVE_CHUNK_FILES),
        "a chunk exceeded the file bound: {sizes:?}"
    );
    assert!(
        sizes
            .iter()
            .all(|(_, bytes)| *bytes <= RESOLVE_CHUNK_SOURCE_BYTES + ORDINARY_FILE_BYTES),
        "a chunk exceeded the source-byte bound: {sizes:?}"
    );
    assert!(
        sizes.len() >= 16,
        "4000 ordinary files must take many chunks: {}",
        sizes.len()
    );
}

/// A repo of ordinary files still rides the cheap count bound — the byte budget must not turn
/// every scan into a chunk-per-file commit storm.
#[test]
fn ordinary_files_still_ride_the_count_bound() {
    let light: Vec<FileSnapshot> = (0..RESOLVE_CHUNK_FILES)
        .map(|i| snapshot(&format!("src/hand_written_{i}.ts"), 4 * 1024))
        .collect();

    let mut chunk_sizes = Vec::new();
    drive_chunks(
        &light,
        resolve_chunk_cut(1),
        |s| s.size_bytes,
        |chunk| {
            chunk_sizes.push(chunk.len());
            Vec::<()>::new()
        },
        |_| {},
    );

    assert_eq!(chunk_sizes, vec![RESOLVE_CHUNK_FILES]);
}

/// A language the join resolves in every build that has the join at all.
#[cfg(feature = "code-intel-js")]
const STITCHED_LANGUAGE: &str = "typescript";
#[cfg(all(feature = "code-intel-stack", not(feature = "code-intel-js")))]
const STITCHED_LANGUAGE: &str = "python";

/// The projection that lets a chunk's `FileResolvedRefs` die: what survives into `FileFacts`
/// must be the import-bound *slice* of `intra`, never the whole vector. `FileFacts` has no
/// field that could hold the rest, and this pins the one field that shares its element type.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[test]
fn the_harvest_retains_only_import_bound_edges() {
    use crate::intel::model::{ImportEdge, ResolvedEdge};

    let mut refs = FileResolvedRefs::new(STITCHED_LANGUAGE);
    refs.imports = vec![ImportEdge {
        local: "useThing".to_string(),
        specifier: "./thing".to_string(),
        imported: Some("useThing".to_string()),
        is_type: false,
        local_start: 7,
        module_only: false,
    }];
    refs.intra = (0..256)
        .map(|i| ResolvedEdge {
            use_start: 1000 + i * 16,
            use_end: 1008 + i * 16,
            // Only every 128th edge binds to the import; the rest are ordinary in-file edges.
            def_start: if i.is_multiple_of(128) { 7 } else { 500 },
            def_end: 20,
        })
        .collect();

    let mut harvested = ahash::AHashMap::new();
    harvest_cross_file_facts(vec![("src/app.ts".to_string(), refs)], &mut harvested);

    let facts = harvested.get("src/app.ts").expect("importer must be harvested");
    assert_eq!(
        facts.import_uses.len(),
        2,
        "only the uses bound to an import may survive the chunk"
    );
    assert_eq!(facts.import_uses.use_starts(7), vec![7, 1000, 1000 + 128 * 16]);
}

/// The pass's half of the release invariant, over MANY chunks rather than one: what the harvest
/// accumulates must scale with the corpus's *imports*, never with its resolved edges.
///
/// The guarantee is primarily a TYPE guarantee — `FileFacts` has no field that could hold
/// `intra`, so an accumulator of them cannot be O(corpus edges) however many chunks it sees.
/// The exhaustive destructuring at the end is what asserts that: giving `FileFacts` a field for
/// the full edge set stops this test compiling. The counts above it pin the runtime half, which
/// a filter regression (harvesting every edge instead of the import-bound slice) would break
/// without changing any type.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[test]
fn what_survives_the_chunks_scales_with_imports_not_with_resolved_edges() {
    use crate::intel::model::{ImportEdge, ResolvedEdge};

    const CHUNKS: usize = 8;
    const FILES_PER_CHUNK: usize = 16;
    const EDGES_PER_FILE: u32 = 4096;

    let file_facts = |rel: String| {
        let mut refs = FileResolvedRefs::new(STITCHED_LANGUAGE);
        refs.imports = vec![ImportEdge {
            local: "useThing".to_string(),
            specifier: "./thing".to_string(),
            imported: Some("useThing".to_string()),
            is_type: false,
            local_start: 7,
            module_only: false,
        }];
        refs.intra = (0..EDGES_PER_FILE)
            .map(|i| ResolvedEdge {
                use_start: 1000 + i * 16,
                use_end: 1008 + i * 16,
                def_start: if i == 0 { 7 } else { 500 },
                def_end: 20,
            })
            .collect();
        (rel, refs)
    };

    let mut retained: ahash::AHashMap<String, crate::intel::xfile::FileFacts> = ahash::AHashMap::new();
    for chunk in 0..CHUNKS {
        let computed: Vec<(String, FileResolvedRefs)> = (0..FILES_PER_CHUNK)
            .map(|f| file_facts(format!("src/c{chunk}/f{f}.ts")))
            .collect();
        harvest_cross_file_facts(computed, &mut retained);
    }

    let files = CHUNKS * FILES_PER_CHUNK;
    let computed_edges = files * EDGES_PER_FILE as usize;
    let survived: usize = retained.values().map(|f| f.import_uses.len()).sum();
    assert_eq!(retained.len(), files, "every importer must be harvested");
    assert_eq!(
        survived, files,
        "exactly the one import-bound edge per file may outlive its chunk"
    );
    assert!(
        survived * 1000 < computed_edges,
        "{survived} edges survived {computed_edges} computed — the projection stopped being one"
    );

    let (_rel, facts) = retained.into_iter().next().expect("at least one importer");
    let crate::intel::xfile::FileFacts {
        imports,
        exports,
        reexports,
        import_uses,
    } = facts;
    assert_eq!(imports.len(), 1);
    assert!(exports.is_empty());
    assert!(reexports.is_empty());
    assert_eq!(import_uses.len(), 1);
}

/// A file of a language the join has no resolver for is never an importer, and a file that names it
/// is served from its blob, so the harvest keeps nothing of it however many chunks it sees: what is
/// resident after N chunks of such files is zero, not a function of N.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[test]
fn the_harvest_keeps_nothing_of_files_the_join_cannot_import_from() {
    use crate::intel::model::{ExportEdge, ImportEdge};

    const CHUNKS: usize = 8;
    const FILES_PER_CHUNK: usize = 16;

    let rust_file = |rel: String| {
        let mut refs = FileResolvedRefs::new("rust");
        refs.imports = vec![ImportEdge {
            local: "HashMap".to_string(),
            specifier: "std::collections::HashMap".to_string(),
            imported: Some("HashMap".to_string()),
            is_type: false,
            local_start: 4,
            module_only: false,
        }];
        refs.exports = vec![ExportEdge {
            name: "run".to_string(),
            name_start: 30,
        }];
        (rel, refs)
    };

    let mut retained: ahash::AHashMap<String, crate::intel::xfile::FileFacts> = ahash::AHashMap::new();
    let mut resident_after_chunk = Vec::new();
    for chunk in 0..CHUNKS {
        let computed: Vec<(String, FileResolvedRefs)> = (0..FILES_PER_CHUNK)
            .map(|f| rust_file(format!("src/c{chunk}/f{f}.rs")))
            .collect();
        harvest_cross_file_facts(computed, &mut retained);
        resident_after_chunk.push(crate::intel::xfile::resident_heap_bytes(&retained));
    }

    assert!(retained.is_empty(), "no Rust file may stay resident for the join");
    assert_eq!(resident_after_chunk, vec![0; CHUNKS]);
}

/// The other side of the filter: a file of a joined language keeps its facts, so the stitch finds
/// its importers and exports without a blob read.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[test]
fn the_harvest_keeps_the_facts_of_files_the_join_resolves() {
    use crate::intel::model::ExportEdge;

    let mut refs = FileResolvedRefs::new(STITCHED_LANGUAGE);
    refs.exports = vec![ExportEdge {
        name: "run".to_string(),
        name_start: 30,
    }];

    let mut retained = ahash::AHashMap::new();
    harvest_cross_file_facts(vec![("src/lib.file".to_string(), refs)], &mut retained);

    assert_eq!(retained["src/lib.file"].exports.len(), 1);
}
