use std::cell::Cell;
use std::path::Path;

use super::*;
use crate::intel::model::ResolvedEdge;
use crate::intel::resolve::resolve_file;
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

const PYTHON_SRC: &[u8] = b"import os\n\ndef outer(a):\n    count = 1\n    return count + a + len(os.sep)\n";
const TS_SRC: &[u8] =
    b"import { helper } from './util';\nexport function f() {\n  const x = 1;\n  return x + helper();\n}\n";

thread_local! {
    /// The salt of the test running on this thread: the blob namespace is shared by every test of the
    /// process, so each test's hashes carry a salt of their own.
    static SALT: Cell<u64> = const { Cell::new(0) };
}

fn hash(c: char) -> String {
    format!("{:016x}{}", SALT.with(Cell::get), c.to_string().repeat(48))
}

fn store() -> (tempfile::TempDir, Store) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_SALT: AtomicU64 = AtomicU64::new(1);
    SALT.with(|salt| salt.set(NEXT_SALT.fetch_add(1, Ordering::Relaxed)));
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    (tmp, store)
}

fn edge(use_start: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start,
        use_end: use_start + 1,
        def_start: 0,
        def_end: 1,
    }
}

/// Facts with one intra edge, standing in for an engine's output.
fn facts(lang: &str) -> FileResolvedRefs {
    let mut refs = FileResolvedRefs::new(lang);
    refs.intra.push(edge(7));
    refs
}

/// Resolve through the cache with an engine that counts its calls.
fn run(store: &Store, key: &CacheKey<'_>, engine_calls: &Cell<usize>, lang: &str) -> (FileResolvedRefs, Outcome) {
    let (refs, outcome) = resolve_cached(store, key, || {
        engine_calls.set(engine_calls.get() + 1);
        Some(facts(lang))
    });
    (refs.expect("facts"), outcome)
}

fn key(hash_hex: &str) -> CacheKey<'_> {
    CacheKey::new(hash_hex, "python", true, Some("py"))
}

#[test]
fn an_unchanged_file_is_served_from_the_cache_without_running_the_engine() {
    let (_tmp, store) = store();
    let hash_hex = hash('a');
    let calls = Cell::new(0);

    let (first, first_outcome) = run(&store, &key(&hash_hex), &calls, "python");
    let (second, second_outcome) = run(&store, &key(&hash_hex), &calls, "python");

    assert_eq!((first_outcome, second_outcome), (Outcome::Miss, Outcome::Hit));
    assert_eq!(calls.get(), 1, "the engine ran once: the second resolve was a hit");
    assert_eq!(first, second, "a hit returns exactly what the miss computed");
}

#[test]
fn a_changed_key_part_misses_and_runs_the_engine_again() {
    type Change = fn(CacheKey<'_>) -> CacheKey<'_>;
    let changes: [(&str, Change); 7] = [
        ("language", |k| CacheKey { lang: "java", ..k }),
        ("precise switch", |k| CacheKey { precise: false, ..k }),
        ("python resolver", |k| CacheKey {
            python_resolver: PythonResolver::Hybrid,
            ..k
        }),
        ("dialect", |k| CacheKey {
            dialect: "pyi".to_string(),
            ..k
        }),
        ("resolver version", |k| CacheKey {
            version: RESOLVER_VERSION + 1,
            ..k
        }),
        ("ruleset stamp", |k| CacheKey {
            ruleset: k.ruleset.wrapping_add(1),
            ..k
        }),
        ("content hash", |k| CacheKey {
            hash_hex: "b".repeat(64).leak(),
            ..k
        }),
    ];
    for (name, change) in changes {
        let (_tmp, store) = store();
        let hash_hex = hash('a');
        let calls = Cell::new(0);
        run(&store, &key(&hash_hex), &calls, "python");

        let (_, outcome) = run(&store, &change(key(&hash_hex)), &calls, "python");

        assert_eq!(outcome, Outcome::Miss, "a changed {name} must miss");
        assert_eq!(calls.get(), 2, "a changed {name} must run the engine again");
    }
}

#[test]
fn a_blob_written_under_another_version_is_replaced_not_trusted() {
    let (_tmp, store) = store();
    let hash_hex = hash('a');
    let calls = Cell::new(0);
    let newer = CacheKey {
        version: RESOLVER_VERSION + 1,
        ..key(&hash_hex)
    };
    run(&store, &newer, &calls, "python");
    assert_eq!(run(&store, &key(&hash_hex), &calls, "python").1, Outcome::Miss);
    assert_eq!(
        run(&store, &key(&hash_hex), &calls, "python").1,
        Outcome::Hit,
        "the rewrite under the current version is now served"
    );
}

#[test]
fn a_file_with_no_facts_is_cached_so_it_is_not_reanalysed() {
    let (_tmp, store) = store();
    let hash_hex = hash('c');
    let calls = Cell::new(0);
    let empty = |calls: &Cell<usize>| {
        resolve_cached(&store, &key(&hash_hex), || {
            calls.set(calls.get() + 1);
            Some(FileResolvedRefs::new("python"))
        })
    };

    let (_, first) = empty(&calls);
    let (cached, second) = empty(&calls);

    assert_eq!((first, second), (Outcome::Miss, Outcome::Hit));
    assert_eq!(calls.get(), 1);
    assert!(cached.expect("cached").is_empty());
}

#[test]
fn a_failed_compute_is_not_cached() {
    let (_tmp, store) = store();
    let hash_hex = hash('d');
    let calls = Cell::new(0);
    for _ in 0..2 {
        let (refs, outcome) = resolve_cached(&store, &key(&hash_hex), || {
            calls.set(calls.get() + 1);
            None
        });
        assert_eq!((refs, outcome), (None, Outcome::Miss));
    }
    assert_eq!(
        calls.get(),
        2,
        "an unreadable or panicking file is retried on the next pass"
    );
}

#[test]
fn a_corrupt_or_torn_entry_recomputes_to_the_uncached_result() {
    type Damage = fn(&Path);
    let damages: [(&str, Damage); 3] = [
        ("garbage", |path| {
            std::fs::write(path, b"not a blob at all").expect("write garbage")
        }),
        ("truncated to a torn header", |path| {
            let bytes = std::fs::read(path).expect("read blob");
            std::fs::write(path, &bytes[..3]).expect("truncate");
        }),
        ("flipped payload byte", |path| {
            let mut bytes = std::fs::read(path).expect("read blob");
            let last = bytes.len() - 1;
            bytes[last] ^= 0xff;
            std::fs::write(path, bytes).expect("flip a byte");
        }),
    ];
    for (name, damage) in damages {
        let (_tmp, store) = store();
        let hash_hex = hash('e');
        let calls = Cell::new(0);
        let (original, _) = run(&store, &key(&hash_hex), &calls, "python");
        damage(&store.blob_path_rref_hex(&hash_hex));

        let (recomputed, outcome) = run(&store, &key(&hash_hex), &calls, "python");

        assert_eq!(outcome, Outcome::Miss, "{name}: a damaged entry degrades to a miss");
        assert_eq!(calls.get(), 2, "{name}: the engine recomputes");
        assert_eq!(
            recomputed, original,
            "{name}: the recomputed result equals the original"
        );
        assert_eq!(
            run(&store, &key(&hash_hex), &calls, "python").1,
            Outcome::Hit,
            "{name}: the entry is repaired"
        );
    }
}

#[test]
fn cached_results_equal_the_uncached_path_for_real_sources() {
    let _ = crate::lang::ensure_grammars();
    let cases: [(&str, &str, &[u8]); 2] = [("python", "app.py", PYTHON_SRC), ("typescript", "app.ts", TS_SRC)];
    for (lang, file, src) in cases {
        let (_tmp, store) = store();
        let hash_hex = hash('f');
        let path = Path::new(file);
        let ext = path.extension().and_then(|e| e.to_str());
        let cache_key = CacheKey::new(&hash_hex, lang, true, ext);
        let mut uncached = resolve_file(lang, path, src, true);
        cache_key.stamp(&mut uncached);
        uncached.intra.sort_by_key(|edge| (edge.use_start, edge.use_end));

        let calls = Cell::new(0);
        let compute = || {
            calls.set(calls.get() + 1);
            Some(resolve_file(lang, path, src, true))
        };
        let (mut miss, miss_outcome) = resolve_cached(&store, &cache_key, compute);
        let (mut hit, hit_outcome) = resolve_cached(&store, &cache_key, compute);
        // The engines list edges in no fixed order, so the comparison fixes one.
        for refs in miss.iter_mut().chain(hit.iter_mut()) {
            refs.intra.sort_by_key(|edge| (edge.use_start, edge.use_end));
        }

        assert_eq!((miss_outcome, hit_outcome), (Outcome::Miss, Outcome::Hit), "{lang}");
        assert_eq!(calls.get(), 1, "{lang}: the resolver ran once");
        assert_eq!(
            miss.as_ref(),
            Some(&uncached),
            "{lang}: the miss equals the uncached path"
        );
        assert_eq!(
            hit.as_ref(),
            Some(&uncached),
            "{lang}: the hit equals the uncached path"
        );
    }
}

#[test]
fn the_dialect_is_the_lower_cased_extension_for_js_ts_only() {
    let cases = [
        ("typescript", Some("TS"), "ts"),
        ("tsx", Some("tsx"), "tsx"),
        ("javascript", Some("MJS"), "mjs"),
        ("javascript", None, ""),
        ("python", Some("py"), ""),
    ];
    for (lang, ext, want) in cases {
        assert_eq!(CacheKey::new("h", lang, true, ext).dialect, want, "{lang} {ext:?}");
    }
}

#[test]
fn the_tally_counts_each_outcome() {
    let tally = Tally::default();
    for outcome in [Outcome::Hit, Outcome::Hit, Outcome::Miss] {
        tally.record(outcome);
    }
    assert_eq!(tally.counts(), (2, 1));
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn a_stack_graph_language_has_a_ruleset_stamp_and_others_have_none() {
    let cases = [
        ("python", true),
        ("go", true),
        ("c", true),
        ("cpp", true),
        ("kotlin", true),
        ("proto", true),
        ("rust", true),
        ("typescript", false),
    ];
    for (lang, has_ruleset) in cases {
        assert_eq!(ruleset_stamp(lang) != 0, has_ruleset, "{lang}");
        assert_eq!(
            CacheKey::new("h", lang, true, None).ruleset,
            ruleset_stamp(lang),
            "{lang}"
        );
    }
    assert_ne!(
        ruleset_stamp("python"),
        ruleset_stamp("java"),
        "each ruleset has its own stamp"
    );
    assert_eq!(
        ruleset_stamp("hcl"),
        ruleset_stamp("terraform"),
        "the two share one ruleset"
    );
    assert_ne!(rulesets_stamp(), 0);
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn facts_cached_under_other_rules_are_recomputed_and_other_languages_are_untouched() {
    let (_tmp, store) = store();
    let hash_hex = hash('a');
    let calls = Cell::new(0);
    run(&store, &key(&hash_hex), &calls, "python");

    let edited = CacheKey {
        ruleset: key(&hash_hex).ruleset.wrapping_add(1),
        ..key(&hash_hex)
    };
    let (_, outcome) = run(&store, &edited, &calls, "python");
    assert_eq!(outcome, Outcome::Miss, "a rule edit invalidates the file's facts");

    let untouched = hash('b');
    let ts_key = || CacheKey::new(&untouched, "typescript", true, Some("ts"));
    run(&store, &ts_key(), &calls, "typescript");
    let (_, outcome) = run(&store, &ts_key(), &calls, "typescript");
    assert_eq!(outcome, Outcome::Hit, "a language without a ruleset keeps its cache");
}

#[cfg(feature = "code-intel-proto")]
#[test]
fn the_proto_engine_choice_picks_the_resolver_and_is_part_of_the_stamp() {
    use crate::config::ProtoResolver;
    use crate::intel::model::ResolveEngine;
    use crate::intel::resolve::{proto_resolver, proto_stamp, resolve_file_with};

    let source = b"syntax = \"proto3\";\nmessage A {}\nmessage B {\n  A a = 1;\n}\n";
    let engine = |choice| resolve_file_with("proto", Path::new("a.proto"), source, true, choice).engine;
    assert_eq!(engine(ProtoResolver::Stackgraph), Some(ResolveEngine::Stackgraph));
    assert_eq!(engine(ProtoResolver::Protox), Some(ResolveEngine::Protox));

    let stack = stack_ruleset_stamp("proto");
    assert_eq!(proto_stamp(stack, ProtoResolver::Stackgraph), stack);
    assert_ne!(proto_stamp(stack, ProtoResolver::Protox), stack);
    assert_eq!(ruleset_stamp("proto"), proto_stamp(stack, proto_resolver()));
}
