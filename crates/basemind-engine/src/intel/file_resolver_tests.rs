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
    let facts = crate::intel::resolve_pass::resolve_source(
        &file,
        "a.py",
        "python",
        true,
        None,
        &counting,
    )
    .expect("facts");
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
    assert!(
        crate::intel::resolve_pass::resolve_source(&file, "a.py", "python", true, None, &Panicking).is_none()
    );
}
