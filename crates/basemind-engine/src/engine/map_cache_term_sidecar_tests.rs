//! The persisted term index: what it reads back must be what the outlines project, and nothing but
//! an exact projection of the current file view may be read.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::MapCache;
use crate::engine::name_index;
use crate::engine::term_index::{FileTerms, TermIndex};
use crate::engine::term_index_disk;
use crate::extract::{FileMapL1, Import, Symbol, SymbolKind};
use crate::path::RelPath;
use crate::store::{Store, VIEW_WORKING};

const KINDS: [SymbolKind; 4] = [
    SymbolKind::Function,
    SymbolKind::Class,
    SymbolKind::Method,
    SymbolKind::Route,
];
const WORDS: [&str; 7] = ["get", "user", "Name", "_x", "parse", "unicodé", "ab"];

fn lcg(state: &mut u64) -> usize {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*state >> 33) as usize
}

fn outline(rng: &mut u64, file: usize) -> FileMapL1 {
    // Every fifth file (never the first) has no symbol and no import: the empty record must round-trip too.
    let symbols = if file % 5 == 4 { 0 } else { 1 + lcg(rng) % 9 };
    let imports = if file % 5 == 4 { 0 } else { lcg(rng) % 3 };
    FileMapL1 {
        schema_ver: crate::extract::SCHEMA_VER,
        language: "python".into(),
        size_bytes: 0,
        had_errors: false,
        error_count: 0,
        symbols: (0..symbols)
            .map(|_| Symbol {
                name: (0..1 + lcg(rng) % 3)
                    .map(|_| WORDS[lcg(rng) % WORDS.len()])
                    .collect::<String>(),
                kind: KINDS[lcg(rng) % KINDS.len()],
                start_byte: 0,
                end_byte: 0,
                start_row: 0,
                start_col: 0,
                signature: None,
                decorators: Vec::new(),
                scope: Default::default(),
            })
            .collect(),
        imports: (0..imports)
            .map(|n| Import {
                module: (n % 2 == 0).then(|| format!("pkg.{}", WORDS[lcg(rng) % WORDS.len()])),
                raw: format!("import {}", WORDS[lcg(rng) % WORDS.len()]),
                start_byte: 0,
                end_byte: 0,
            })
            .collect(),
        implementations: Vec::new(),
        rationale: Vec::new(),
        extract_epoch: crate::extract::EXTRACT_EPOCH,
    }
}

fn corpus() -> Vec<(RelPath, FileMapL1)> {
    let mut rng = 11u64;
    (0..40)
        .map(|file| {
            (
                RelPath::from(format!("d{}/f{file:02}.py", file % 4).as_str()),
                outline(&mut rng, file),
            )
        })
        .collect()
}

fn cache_at(files: Vec<(RelPath, FileMapL1)>, sidecar: &Path) -> MapCache {
    MapCache::from_synthetic(files).with_terms_sidecar(sidecar.to_path_buf())
}

/// Everything a reader can observe of a term index.
type Dump = Vec<(RelPath, Vec<u8>, Vec<u32>, Vec<SymbolKind>, Vec<u8>)>;

fn dump(index: &TermIndex) -> Dump {
    index
        .iter()
        .map(|(path, file)| {
            let (names, ends, kinds, imports) = file.parts();
            (
                path.clone(),
                names.to_vec(),
                ends.to_vec(),
                kinds.to_vec(),
                imports.to_vec(),
            )
        })
        .collect()
}

fn load(cache: &MapCache) -> Option<TermIndex> {
    let path = cache.terms_sidecar.as_deref().expect("a sidecar path");
    term_index_disk::load(path, &cache.files, &cache.interning(&cache.files))
}

/// A sidecar written by one map and the directory it lives in.
fn written() -> (tempfile::TempDir, PathBuf, MapCache) {
    let dir = tempfile::tempdir().expect("tempdir");
    let sidecar = dir.path().join("term_index.bin");
    let cache = cache_at(corpus(), &sidecar);
    cache.terms();
    assert!(sidecar.exists(), "building the term index persists it");
    (dir, sidecar, cache)
}

#[test]
fn a_persisted_index_reads_back_as_the_one_it_was_built_as() {
    let (_dir, _sidecar, cache) = written();
    let loaded = load(&cache).expect("the sidecar matches its own view");
    assert_eq!(dump(&loaded), dump(cache.terms()));
    assert_eq!(loaded.len(), cache.len());
}

/// The three ranks of `code_symbols` come from sweeping the index in path order; the loaded one
/// must yield the same candidates in the same order and the same total as the built one.
#[test]
fn a_loaded_index_ranks_every_needle_as_the_rebuilt_one_does() {
    let (_dir, _sidecar, cache) = written();
    let loaded = load(&cache).expect("loadable");
    let rebuilt = MapCache::from_synthetic(corpus());
    let sweep = |index: &TermIndex, needle: &str, kind: Option<SymbolKind>| {
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        let mut ranks: [Vec<(RelPath, usize)>; 3] = Default::default();
        let mut found = 0;
        for (path, file) in index.iter() {
            for symbol in file.matching_symbols(&finder, kind) {
                let name = file.name(symbol);
                let rank = if name == needle.as_bytes() {
                    0
                } else if name.starts_with(needle.as_bytes()) {
                    1
                } else {
                    2
                };
                found += 1;
                ranks[rank].push((path.clone(), symbol));
            }
        }
        let dependents: Vec<RelPath> = index
            .iter()
            .filter(|(_, file)| file.mentions_import(&finder))
            .map(|(path, _)| path.clone())
            .collect();
        (ranks, found, dependents)
    };
    let mut needles: Vec<String> = WORDS.iter().map(|word| (*word).to_string()).collect();
    needles.extend(["getuser", "pkg.get", "import", "é", "zzz"].map(String::from));
    for needle in needles {
        for kind in std::iter::once(None).chain(KINDS.iter().copied().map(Some)) {
            assert_eq!(
                sweep(&loaded, &needle, kind),
                sweep(rebuilt.terms(), &needle, kind),
                "needle={needle:?} kind={kind:?}"
            );
        }
    }
}

#[test]
fn a_sidecar_of_another_file_view_is_never_read() {
    let (_dir, sidecar, _cache) = written();
    let mut changed = corpus();
    changed[3].1.extract_epoch += 1;
    let other_epoch = cache_at(changed, &sidecar);
    assert!(load(&other_epoch).is_none(), "an extract-epoch refresh of one file");
    assert!(!term_index_disk::is_current(&sidecar, &other_epoch.files));

    let mut fewer = corpus();
    fewer.pop();
    assert!(load(&cache_at(fewer, &sidecar)).is_none(), "a deleted file");

    let mut more = corpus();
    more.push((RelPath::from("z/new.py"), outline(&mut 5, 1)));
    assert!(load(&cache_at(more, &sidecar)).is_none(), "an added file");

    let mut renamed = corpus();
    renamed[0].0 = RelPath::from("a/renamed.py");
    assert!(load(&cache_at(renamed, &sidecar)).is_none(), "a renamed file");
}

#[test]
fn a_stale_sidecar_is_rebuilt_from_the_outlines_and_replaced() {
    let (_dir, sidecar, _cache) = written();
    let mut changed = corpus();
    changed[7].1.extract_epoch += 1;
    changed[7].1.symbols.clear();
    let next = cache_at(changed.clone(), &sidecar);
    let expected = dump(MapCache::from_synthetic(changed).terms());
    assert_eq!(
        dump(next.terms()),
        expected,
        "the index answers from the current outlines"
    );
    assert!(
        term_index_disk::is_current(&sidecar, &next.files),
        "and the sidecar now names them"
    );
    assert_eq!(dump(&load(&next).expect("rewritten")), expected);
}

/// Rewrite the trailing digest so it vouches for the (damaged) body.
fn reseal(bytes: &mut [u8]) {
    let body_len = bytes.len() - 32;
    let digest = blake3::hash(&bytes[..body_len]);
    bytes[body_len..].copy_from_slice(digest.as_bytes());
}

/// Ways to leave a file that is not the sidecar of the view, each with whether the digest is
/// resealed afterwards (so the header checks, not the digest, are what refuse it).
const DAMAGES: [(&str, bool); 10] = [
    ("empty", false),
    ("truncated", false),
    ("cut before the digest", false),
    ("trailing byte", false),
    ("magic", false),
    ("magic, resealed", true),
    ("format version, resealed", true),
    ("stamp, resealed", true),
    ("record body", false),
    ("digest", false),
];

fn damage(what: &str, bytes: &mut Vec<u8>) {
    let flip = |bytes: &mut Vec<u8>, at: usize| bytes[at] ^= 0x55;
    match what {
        "empty" => bytes.clear(),
        "truncated" => bytes.truncate(bytes.len() / 2),
        "cut before the digest" => bytes.truncate(bytes.len() - 1),
        "trailing byte" => bytes.push(0),
        "magic" | "magic, resealed" => flip(bytes, 0),
        "format version, resealed" => flip(bytes, 8),
        "stamp, resealed" => flip(bytes, 14),
        "record body" => {
            let at = bytes.len() / 2;
            flip(bytes, at);
        }
        "digest" => {
            let at = bytes.len() - 1;
            flip(bytes, at);
        }
        other => panic!("no damage named {other:?}"),
    }
}

#[test]
fn a_damaged_sidecar_falls_back_to_a_rebuild() {
    let expected = dump(MapCache::from_synthetic(corpus()).terms());
    for (what, resealed) in DAMAGES {
        let (_dir, sidecar, cache) = written();
        let mut bytes = std::fs::read(&sidecar).unwrap();
        damage(what, &mut bytes);
        if resealed {
            reseal(&mut bytes);
        }
        std::fs::write(&sidecar, bytes).unwrap();
        assert!(load(&cache).is_none(), "{what}: refused");

        let reopened = cache_at(corpus(), &sidecar);
        assert_eq!(dump(reopened.terms()), expected, "{what}: rebuilt");
        assert!(load(&reopened).is_some(), "{what}: replaced by a good sidecar");
    }
}

#[test]
fn a_digest_valid_file_that_is_no_projection_is_refused() {
    let (_dir, sidecar, cache) = written();
    let mut bytes = std::fs::read(&sidecar).unwrap();
    // Point the first record's first name end past the names blob, then re-seal the digest.
    let first_file = 8 + 4 + 32 + 8;
    let names_len = u32::from_le_bytes(bytes[first_file..first_file + 4].try_into().unwrap()) as usize;
    let ends_at = first_file + 4 + names_len + 4;
    bytes[ends_at..ends_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    reseal(&mut bytes);
    std::fs::write(&sidecar, bytes).unwrap();
    assert!(load(&cache).is_none());
}

#[test]
fn file_terms_refuse_parts_a_projection_cannot_have() {
    let kinds = || vec![SymbolKind::Function].into_boxed_slice();
    let ok = FileTerms::from_parts(b"ab\0".to_vec().into(), vec![2].into(), kinds(), Vec::new().into());
    assert!(ok.is_some());
    for (names, ends) in [
        (&b"ab\0"[..], vec![9]),
        (&b"ab"[..], vec![2]),
        (&b"ab\0c"[..], vec![2]),
        (&b"ab\0"[..], vec![1]),
        (&b"ab\0"[..], vec![]),
    ] {
        assert!(
            FileTerms::from_parts(names.into(), ends.into(), kinds(), Vec::new().into()).is_none(),
            "{names:?}"
        );
    }
    assert!(
        FileTerms::from_parts(
            b"a\0b\0".to_vec().into(),
            vec![3, 1].into(),
            vec![SymbolKind::Function; 2].into(),
            Vec::new().into()
        )
        .is_none(),
        "name ends must increase"
    );
}

#[test]
fn an_index_missing_a_file_is_not_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let sidecar = dir.path().join("term_index.bin");
    let cache = cache_at(corpus(), &sidecar);
    term_index_disk::write(&sidecar, &cache.files, &TermIndex::default()).expect("a refusal is not an error");
    assert!(!sidecar.exists());
}

#[test]
fn persisting_after_a_patch_replaces_a_sidecar_that_names_the_old_files() {
    let (_dir, sidecar, cache) = written();
    let mut changed = corpus();
    changed[2].1.extract_epoch += 1;
    let next = cache_at(changed, &sidecar);
    next.terms();
    assert!(term_index_disk::is_current(&sidecar, &next.files));
    assert!(!term_index_disk::is_current(&sidecar, &cache.files));
    cache.persist_terms();
    assert!(
        term_index_disk::is_current(&sidecar, &cache.files),
        "persist_terms rewrote it"
    );
}

#[test]
fn a_sidecar_that_cannot_be_written_does_not_fail_the_build() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_at(corpus(), &dir.path().join("missing-dir").join("term_index.bin"));
    assert_eq!(dump(cache.terms()), dump(MapCache::from_synthetic(corpus()).terms()));
}

fn scanned_store(root: &Path) -> Store {
    crate::store::init_isolated_cache();
    for n in 0..4 {
        std::fs::write(
            root.join(format!("f{n}.rs")),
            format!("pub fn term_sidecar_{n}() {{}}\npub struct TermSidecar{n};\n"),
        )
        .unwrap();
    }
    let mut store = Store::open(root, VIEW_WORKING).unwrap();
    rescan(root, &mut store);
    store
}

fn rescan(root: &Path, store: &mut Store) {
    crate::scanner::scan(
        root,
        store,
        &crate::config::ConfigV1::with_defaults(),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");
}

/// A second process over an unchanged index answers from the sidecar: no outline is decoded.
#[test]
fn a_reopened_store_builds_its_term_index_without_decoding_an_outline() {
    let dir = tempfile::tempdir().unwrap();
    let store = scanned_store(dir.path());

    let first = MapCache::build(&store, 0);
    let built = dump(first.terms());
    assert!(first.l1_cache().misses() > 0, "the first build decodes the outlines");
    assert!(store.view_dir.join(super::TERM_INDEX_FILE).exists());

    let second = MapCache::build(&store, 0);
    assert_eq!(dump(second.terms()), built);
    assert_eq!(second.l1_cache().misses(), 0, "the second reads the sidecar instead");
}

fn names_sidecar(sidecar: &Path) -> PathBuf {
    sidecar.with_file_name(super::NAME_INDEX_FILE)
}

#[test]
fn building_the_term_index_persists_the_distinct_names_beside_it() {
    let (_dir, sidecar, cache) = written();
    let names = names_sidecar(&sidecar);
    assert!(names.exists());
    assert!(name_index::is_current(&names, &cache.files));
    let derived = cache.names().expect("derived from the resident term index");
    assert_eq!(name_index::load(&names, &cache.files).as_ref(), Some(&*derived));
    let mut expected: Vec<String> = corpus()
        .iter()
        .flat_map(|(_, map)| map.symbols.iter().map(|symbol| symbol.name.clone()))
        .collect();
    expected.sort();
    expected.dedup();
    assert_eq!(derived.len(), expected.len());
}

#[test]
fn a_reopened_store_reads_the_names_without_building_the_term_index() {
    let dir = tempfile::tempdir().unwrap();
    let store = scanned_store(dir.path());
    let first = MapCache::build(&store, 0);
    first.terms();
    let expected = first.names().expect("names of the first build");

    let second = MapCache::build(&store, 0);
    assert_eq!(second.names(), Some(expected));
    assert!(second.terms.get().is_none(), "the term index stays unbuilt");
    assert_eq!(second.l1_cache().misses(), 0, "no outline is decoded");
}

#[test]
fn names_of_another_file_view_are_never_read_and_are_derived_again() {
    let (_dir, sidecar, _cache) = written();
    let mut changed = corpus();
    changed[3].1.extract_epoch += 1;
    changed[3].1.symbols.clear();
    let next = cache_at(changed, &sidecar);
    assert!(
        next.names().is_none(),
        "no resident term index and a stale list: the sweep answers"
    );
    next.terms();
    let names = next.names().expect("derived from the term index");
    assert!(name_index::is_current(&names_sidecar(&sidecar), &next.files));
    assert_eq!(
        Some(names),
        name_index::load(&names_sidecar(&sidecar), &next.files).map(Arc::new)
    );
}

#[test]
fn a_damaged_names_file_is_replaced_from_the_term_index() {
    let (_dir, sidecar, cache) = written();
    let expected = cache.names().expect("names");
    let path = names_sidecar(&sidecar);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x55;
    std::fs::write(&path, bytes).unwrap();

    let reopened = cache_at(corpus(), &sidecar);
    assert!(reopened.names().is_none(), "damage is refused");
    reopened.terms();
    assert_eq!(reopened.names(), Some(expected));
    assert!(name_index::load(&path, &reopened.files).is_some(), "and rewritten");
}

#[test]
fn a_term_index_missing_a_file_derives_no_names() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_at(corpus(), &dir.path().join("term_index.bin"));
    assert!(cache.derived_names(&TermIndex::default()).is_none());
}

/// A snapshot derived by `with_delta` answers from the edited file, not from the term index and
/// name list of the snapshot it came from.
#[test]
fn with_delta_leaves_no_stale_term_or_name_in_the_derived_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut store = scanned_store(root);
    let before = MapCache::build(&store, 0);
    let old_terms = before.terms();
    let old_dump = dump(old_terms);
    assert!(before.names().is_some(), "the first snapshot holds a name list");

    let edited = RelPath::from("f0.rs");
    std::fs::write(root.join("f0.rs"), "pub fn renamed_after_delta_zz() {}\n").unwrap();
    rescan(root, &mut store);
    let after = before.with_delta(&store, std::slice::from_ref(&edited), &[]);

    assert!(after.names.get().is_none(), "a name list is never carried over");
    let new_terms = after.terms();
    assert!(!std::ptr::eq(old_terms, new_terms), "the index is a new one");
    assert_ne!(dump(new_terms), old_dump);
    assert_eq!(dump(new_terms), dump(MapCache::build(&store, 0).terms()));

    let names = after.names().expect("derived from the patched index");
    let has = |needle: &str| {
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        names.matching(&finder, 16).is_some_and(|found| !found.is_empty())
    };
    assert!(has("renamed_after_delta_zz"));
    assert!(!has("term_sidecar_0"), "the replaced name is gone");
    assert!(has("term_sidecar_1"), "an untouched name stays");
}

const WIDE_FILES: usize = 60;
const RARE_HOLDERS: [usize; 2] = [7, 41];

/// A workspace over a reopened store of `WIDE_FILES` files, two of which define a name starting
/// `rare_prefix_hit`; the term index and name list are persisted before it opens.
fn wide_workspace(root: &Path) -> crate::engine::workspace::Workspace {
    crate::store::init_isolated_cache();
    for n in 0..WIDE_FILES {
        let rare = if RARE_HOLDERS.contains(&n) {
            format!("pub fn rare_prefix_hit_{n}() {{}}\n")
        } else {
            String::new()
        };
        std::fs::write(
            root.join(format!("w{n:02}.rs")),
            format!("pub fn wide_{n}() {{}}\n{rare}"),
        )
        .unwrap();
    }
    let mut store = Store::open(root, VIEW_WORKING).unwrap();
    rescan(root, &mut store);
    MapCache::build(&store, 0).terms();
    crate::engine::workspace::Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        crate::engine::workspace::OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

/// A prefix or rare-name `code_symbols` query reads the outlines of the files that hold a match,
/// about the hit count, and not one per indexed file.
#[test]
fn a_rare_name_query_loads_about_the_hit_count_of_outlines_not_the_file_count() {
    let dir = tempfile::tempdir().unwrap();
    let ws = wide_workspace(dir.path());
    for needle in ["rare_prefix_hit", "rare_prefix_hit_41"] {
        let loaded = ws.cache.load_full().l1_cache().misses();
        let response = ws
            .code_symbols(serde_json::from_value(serde_json::json!({ "name": needle })).expect("arguments"))
            .expect("code_symbols");
        let decoded = ws.cache.load_full().l1_cache().misses() - loaded;
        let hits = response.results.len();
        assert!(hits >= 1, "{needle} matches");
        assert!(
            decoded <= RARE_HOLDERS.len() as u64,
            "{needle}: {decoded} outlines decoded for {hits} hits over {WIDE_FILES} files"
        );
    }
}
