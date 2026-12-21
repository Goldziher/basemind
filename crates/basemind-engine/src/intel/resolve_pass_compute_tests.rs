use super::*;
use crate::intel::resolve::resolve_file;
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

/// A content hash for the test: equal bytes give equal hashes, distinct bytes distinct ones.
fn hash_of(bytes: &[u8]) -> String {
    let fnv = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |acc, byte| {
        (acc ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{fnv:0>64x}")
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    store: Store,
    files: Vec<FileSnapshot>,
}

/// Write `(rel, source)` files into a fresh tree and snapshot them the way the pass does.
fn fixture(sources: &[(&str, &str)]) -> Fixture {
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let files = sources
        .iter()
        .map(|(rel, source)| {
            std::fs::write(root.join(rel), source).expect("write source");
            FileSnapshot {
                rel: (*rel).to_string(),
                hash_hex: hash_of(source.as_bytes()),
                language: "python".to_string(),
                size_bytes: source.len() as u64,
            }
        })
        .collect();
    let store = Store::open(&root, VIEW_WORKING).expect("open store");
    Fixture {
        _tmp: tmp,
        root,
        store,
        files,
    }
}

/// What resolving every file on its own, in order, yields.
fn independent(fixture: &Fixture, precise: bool) -> Vec<(String, FileResolvedRefs)> {
    fixture
        .files
        .iter()
        .map(|snapshot| {
            let abs = fixture.root.join(&snapshot.rel);
            let bytes = std::fs::read(&abs).expect("read source");
            let mut refs = resolve_file("python", &abs, &bytes, precise);
            CacheKey::new(
                &snapshot.hash_hex,
                "python",
                precise,
                abs.extension().and_then(|e| e.to_str()),
            )
            .stamp(&mut refs);
            (snapshot.rel.clone(), refs)
        })
        .collect()
}

const BIG: &str = "import os\n\ndef big(a, b):\n    total = a + b\n    for i in range(total):\n        total += len(os.sep) + i\n    return total\n";
const SMALL: &str = "def small(x):\n    y = x\n    return y\n";

/// The compute path runs the resolver it is given, once per distinct content: a future
/// `compute_facts` that ignores its parameter would compile and pass every other test.
#[test]
fn compute_facts_runs_the_resolver_it_is_given() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::intel::file_resolver::{FileResolver, ResolveRequest};

    let a = format!("{BIG}# compute-tests-resolver-a\n");
    let b = format!("{SMALL}# compute-tests-resolver-b\n");
    let sources = [("a.py", a.as_str()), ("twin.py", a.as_str()), ("b.py", b.as_str())];
    let fx = fixture(&sources);

    struct Counting(AtomicUsize);
    impl FileResolver for Counting {
        fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs {
            self.0.fetch_add(1, Ordering::Relaxed);
            FileResolvedRefs::new(request.language)
        }
    }

    let counting = Counting(AtomicUsize::new(0));
    let facts = compute_facts(&fx.root, &fx.store, &fx.files, true, &Tally::default(), &counting);
    assert_eq!(facts.len(), 3);
    assert_eq!(
        counting.0.load(Ordering::Relaxed),
        2,
        "two distinct contents; the twin reuses its leader"
    );
}

#[test]
fn twins_and_scheduling_leave_the_chunk_output_identical_to_independent_resolution() {
    let twin = "def twin(q):\n    r = q\n    return r  # compute-tests-twin\n";
    // The blob cache is content-addressed and shared by every test in the process, so this test's
    // distinct contents carry a marker no sibling test uses; otherwise a sibling that resolved
    // `BIG` or `SMALL` first turns this test's expected misses into hits.
    let big = format!("{BIG}# compute-tests-twins-big\n");
    let small = format!("{SMALL}# compute-tests-twins-small\n");
    let sources = [
        ("small.py", small.as_str()),
        ("twin_a.py", twin),
        ("big.py", big.as_str()),
        ("twin_b.py", twin),
        ("twin_c.py", twin),
    ];
    let fx = fixture(&sources);
    let expected = independent(&fx, true);

    let tally = Tally::default();
    let actual = compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &tally,
        &crate::intel::file_resolver::BUILT_IN,
    );

    assert_eq!(actual, expected);
    let (hits, misses) = tally.counts();
    assert_eq!(
        (hits, misses),
        (2, 3),
        "three distinct contents resolve once; two twins reuse"
    );
}

#[test]
fn a_rerun_over_the_same_chunk_is_all_cache_hits_and_still_identical() {
    let sources = [("a.py", BIG), ("b.py", SMALL), ("c.py", BIG)];
    let fx = fixture(&sources);
    let expected = independent(&fx, true);
    let first = Tally::default();
    compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &first,
        &crate::intel::file_resolver::BUILT_IN,
    );

    let second = Tally::default();
    let actual = compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &second,
        &crate::intel::file_resolver::BUILT_IN,
    );

    assert_eq!(actual, expected);
    assert_eq!(second.counts(), (3, 0));
}

#[test]
fn an_unreadable_leader_does_not_take_its_twins_down() {
    let twin = "def lone(z):\n    w = z\n    return w  # compute-tests-unreadable\n";
    let fx = fixture(&[("gone.py", twin), ("kept.py", twin)]);
    std::fs::remove_file(fx.root.join("gone.py")).expect("remove leader");

    let actual = compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &Tally::default(),
        &crate::intel::file_resolver::BUILT_IN,
    );

    let rels: Vec<&str> = actual.iter().map(|(rel, _)| rel.as_str()).collect();
    assert_eq!(rels, vec!["kept.py"]);
}

#[test]
fn files_with_an_unknown_language_are_dropped_and_the_rest_keep_their_order() {
    let mut fx = fixture(&[("a.py", BIG), ("mystery.zzz", SMALL), ("b.py", SMALL)]);
    fx.files[1].language = "no-such-language".to_string();

    let actual = compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &Tally::default(),
        &crate::intel::file_resolver::BUILT_IN,
    );

    let rels: Vec<&str> = actual.iter().map(|(rel, _)| rel.as_str()).collect();
    assert_eq!(rels, vec!["a.py", "b.py"]);
}

/// What the scan's extract phase would have recorded for each file: its real content hash.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn with_content_hashes(mut fx: Fixture) -> Fixture {
    for snapshot in &mut fx.files {
        let bytes = std::fs::read(fx.root.join(&snapshot.rel)).expect("read source");
        snapshot.hash_hex = crate::hashing::hex(&crate::hashing::hash_bytes(&bytes));
    }
    fx
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[test]
fn a_pass_after_the_warm_up_resolves_nothing_and_matches_independent_resolution() {
    let twin = "def twin(q):\n    r = q\n    return r  # compute-tests-warm-twin\n";
    let big = format!("{BIG}# compute-tests-warm-big\n");
    let small = format!("{SMALL}# compute-tests-warm-small\n");
    let fx = with_content_hashes(fixture(&[
        ("small.py", small.as_str()),
        ("twin_a.py", twin),
        ("big.py", big.as_str()),
        ("twin_b.py", twin),
    ]));
    let expected = independent(&fx, true);

    let warmer = crate::intel::resolve_stream::ResolveWarmer::start(
        &fx.root,
        &fx.store,
        true,
        MaxFootprint::Keyword(crate::config::FootprintKeyword::Off),
        3,
        &crate::scanner::ScanCancel::new(),
        &crate::events::Sink::process_default(),
    )
    .expect("a warmer");
    for snapshot in &fx.files {
        warmer.offer(
            &snapshot.rel,
            &snapshot.hash_hex,
            &snapshot.language,
            snapshot.size_bytes,
        );
    }
    warmer.finish();
    let tally = Tally::default();
    let actual = compute_facts(
        &fx.root,
        &fx.store,
        &fx.files,
        true,
        &tally,
        &crate::intel::file_resolver::BUILT_IN,
    );

    assert_eq!(actual, expected);
    assert_eq!(
        tally.counts(),
        (4, 0),
        "every file of the pass is served from the warmed cache"
    );
}

/// Run the chunk driver of the resolve pass over `fx`'s files under `cancel`.
fn drive_resolve(fx: &Fixture, cancel: &crate::scanner::ScanCancel) -> bool {
    resolve_in_chunks(
        &fx.root,
        &fx.store,
        fx.store.index_db.as_ref().expect("index db"),
        &fx.files,
        true,
        MaxFootprint::Keyword(crate::config::FootprintKeyword::Off),
        &crate::events::Sink::process_default(),
        cancel,
        drop,
    )
}

#[test]
fn a_resolve_pass_under_a_tripped_token_stops_before_its_first_chunk_and_is_not_complete() {
    let small = format!("{SMALL}# compute-tests-cancel-small\n");
    let big = format!("{BIG}# compute-tests-cancel-big\n");
    let fx = fixture(&[("small.py", small.as_str()), ("big.py", big.as_str())]);
    assert!(
        drive_resolve(&fx, &crate::scanner::ScanCancel::new()),
        "control: the same pass under a live token completes"
    );

    let cancel = crate::scanner::ScanCancel::new();
    cancel.cancel();

    assert!(!drive_resolve(&fx, &cancel));
}

#[test]
fn a_resolve_pass_stopped_by_its_parent_token_is_not_complete() {
    let source = format!("{SMALL}# compute-tests-cancel-child\n");
    let fx = fixture(&[("small.py", source.as_str())]);
    let parent = crate::scanner::ScanCancel::new();
    let pass = parent.child();
    parent.cancel();

    assert!(!drive_resolve(&fx, &pass));
}
