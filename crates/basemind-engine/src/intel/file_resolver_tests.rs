//! The seam: `BuiltInResolver` is today's engines, and the pass takes whatever resolver it is
//! given.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::intel::model::FileResolvedRefs;

#[test]
fn the_built_in_resolver_is_resolve_file() {
    let source = b"function run() { return helper(); }\nfunction helper() { return 1; }\n";
    let path = std::path::Path::new("/repo/a.js");
    let built_in = BuiltInResolver.resolve(ResolveRequest {
        path,
        language: "javascript",
        source,
        precise: false,
    });
    let direct = crate::intel::resolve::resolve_file("javascript", path, source, false);
    assert_eq!(built_in, direct);
}

/// A resolver the pass is given is the one that runs: `resolve_source` does not reach past it to
/// the built-in engines.
#[test]
fn resolve_source_calls_the_resolver_it_is_given() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.py");
    std::fs::write(&file, b"def target():\n    return 1\n").expect("write");

    struct Counting(AtomicUsize);
    impl FileResolver for Counting {
        fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs {
            self.0.fetch_add(1, Ordering::Relaxed);
            let mut facts = FileResolvedRefs::new("python");
            facts.engine = Some(crate::intel::model::ResolveEngine::Locals);
            facts.intra.push(crate::intel::model::ResolvedEdge {
                use_start: 0,
                use_end: 6,
                def_start: 0,
                def_end: 6,
            });
            let _ = (request.path, request.source);
            facts
        }
    }

    let counting = Counting(AtomicUsize::new(0));
    let facts =
        crate::intel::resolve_pass::resolve_source(&file, "a.py", "python", true, None, &counting).expect("facts");
    assert_eq!(counting.0.load(Ordering::Relaxed), 1);
    assert_eq!(facts.intra.len(), 1);
}

/// A resolver that panics is contained: the file's navigation stays name-only instead of taking
/// the scan down.
#[test]
fn a_panicking_resolver_is_contained() {
    struct Panicking;
    impl FileResolver for Panicking {
        fn resolve(&self, _request: ResolveRequest<'_>) -> FileResolvedRefs {
            panic!("boom");
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.py");
    std::fs::write(&file, b"def target():\n    return 1\n").expect("write");
    assert!(crate::intel::resolve_pass::resolve_source(&file, "a.py", "python", true, None, &Panicking).is_none());
}

/// A resolver that overrides nothing still answers a batch: the default asks `resolve` once per
/// file, in order, so an in-process engine needs no batch implementation.
#[test]
fn the_default_batch_resolves_each_file_once_in_order() {
    struct Counting(AtomicUsize);
    impl FileResolver for Counting {
        fn resolve(&self, _request: ResolveRequest<'_>) -> FileResolvedRefs {
            let index = self.0.fetch_add(1, Ordering::Relaxed);
            let mut facts = FileResolvedRefs::new("python");
            facts.dialect = index.to_string();
            facts
        }
    }

    let counting = Counting(AtomicUsize::new(0));
    let requests = [
        ResolveRequest {
            path: std::path::Path::new("/repo/a.py"),
            language: "python",
            source: b"a",
            precise: true,
        },
        ResolveRequest {
            path: std::path::Path::new("/repo/b.py"),
            language: "python",
            source: b"b",
            precise: true,
        },
    ];
    let facts = counting.resolve_batch(&requests);
    assert_eq!(counting.0.load(Ordering::Relaxed), 2);
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].dialect, "0");
    assert_eq!(facts[1].dialect, "1");
}

/// A component helper's out-of-batch read lands in the open resolver recording with the class,
/// path and digest it reported, so the incremental re-stitch sees a helper's inputs exactly as it
/// sees an in-process engine's (#848).
#[test]
fn a_component_read_folds_into_the_open_recording() {
    use std::path::PathBuf;

    let dir = tempfile::tempdir().expect("tempdir");
    let recording = crate::intel::resolver_io::Recording::begin(dir.path(), |_| false);
    let path: PathBuf = dir.path().join("tsconfig.json");
    note_external_read(ExternalObservation {
        path: &path,
        class: ExternalClass::File,
        seen: ExternalSeen::Hashed([7; 16]),
    });
    let recorded = recording.finish();
    let observation = recorded.file("tsconfig.json").expect("the read is recorded");
    assert_eq!(observation.seen, crate::intel::resolver_io::Seen::Hashed([7; 16]));
    assert!(!observation.probed);
}
