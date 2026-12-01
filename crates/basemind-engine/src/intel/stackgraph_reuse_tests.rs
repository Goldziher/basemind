//! Parse-once and scratch-reuse behaviour of the stack-graph engine: the shared-tree and reused-state
//! path must produce exactly what the earlier parse-twice, fresh-state, debug-attribute path did.

use super::scratch::{self, MAX_RETAINED_CAPACITY, Scratch};
use super::*;

fn grammar_missing(lang: LangId) -> bool {
    let _ = crate::lang::ensure_grammars();
    if crate::lang::language(lang).is_ok() {
        return false;
    }
    crate::testing::unavailable(
        "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
        &format!("the {lang} grammar is unavailable"),
    );
    true
}

/// `(language, source, minimum imports, minimum exports)`. Each source has at least one local use
/// the stack graph resolves, so the intra comparison is never over empty edge lists.
const SAMPLES: &[(LangId, &str, usize, usize)] = &[
    (
        "python",
        "def outer(a):\n    b = a\n    def inner(c):\n        return a + b + c\n    return inner(b)\n",
        0,
        1,
    ),
    (
        "python",
        "import os.path\nfrom pkg.mod import helper as h, other\nfrom . import sibling\n__all__ = ['h']\n\n\n\
         def run(x):\n    return h(x) + other(x) + len(os.path.sep)\n",
        3,
        2,
    ),
    (
        "python",
        "def deco(fn):\n    return fn\n\n\nclass Base:\n    attr = 1\n\n    def method(self):\n        return self.attr\n\n\n\
         class Child(Base):\n    @deco\n    def method(self, v):\n        return super().method() + v\n\n\n\
         @deco\ndef free(q):\n    return q\n",
        0,
        4,
    ),
    (
        "python",
        "def pairs(items):\n    squares = [i * i for i in items if i]\n    table = {k: v for k, v in zip(items, squares)}\n\
         \x20   gen = (s for s in squares)\n    return squares, table, gen\n",
        0,
        1,
    ),
    (
        "java",
        "package p;\n\nimport java.util.List;\nimport java.util.Map.Entry;\n\npublic class Box<T> {\n  private T value;\n\
         \x20 public Box(T value) { this.value = value; }\n  public T get() { return value; }\n  static class Inner {\n\
         \x20   int twice(int n) { int m = n; return m + n; }\n  }\n}\n",
        2,
        1,
    ),
    (
        "java",
        "interface Shape { double area(); }\nenum Color { RED, GREEN }\nclass Sq implements Shape {\n\
         \x20 private final double side;\n  Sq(double side) { this.side = side; }\n\
         \x20 public double area() { double s = side; return s * s; }\n}\n",
        0,
        3,
    ),
    (
        "java",
        "import a.b.Foo;\nclass D {\n  void g() { Foo f = null; f.h(); }\n  void h() { g(); }\n}\n",
        1,
        1,
    ),
];

/// The stack-graph engine as it was before parse sharing and state reuse: debug attributes on, fresh
/// state per file, and a second parse for the imports and exports.
fn reference(lang: LangId, src: &str) -> FileResolvedRefs {
    let ts_language = crate::lang::language(lang).expect("grammar loads");
    let tsg = tsg_source(lang).expect("tsg exists");
    let engine = LangEngine {
        sgl: StackGraphLanguage::from_str(ts_language, &tsg).expect("tsg compiles"),
    };
    let (intra, _tree) = stitch_file(&engine, lang, src, &mut Scratch::new()).expect("reference resolves");
    let mut out = FileResolvedRefs::new(lang);
    out.intra = intra;
    populate_imports_exports(lang, src.as_bytes(), &mut out);
    out
}

fn render(refs: &FileResolvedRefs) -> String {
    format!("{:?}|{:?}|{:?}", refs.intra, refs.imports, refs.exports)
}

#[test]
fn shared_tree_and_reused_state_match_the_reference_path() {
    for &(lang, src, min_imports, min_exports) in SAMPLES {
        if grammar_missing(lang) {
            return;
        }
        let expected = reference(lang, src);
        assert!(!expected.intra.is_empty(), "{lang} sample must have edges: {src:?}");
        assert!(expected.imports.len() >= min_imports, "{lang} imports: {src:?}");
        assert!(expected.exports.len() >= min_exports, "{lang} exports: {src:?}");

        let actual = resolve_stackgraph(lang, src.as_bytes()).expect("resolves");
        assert_eq!(render(&actual), render(&expected), "{lang}: {src:?}");
    }
}

#[test]
fn local_use_resolves_to_its_parameter() {
    let cases: &[(LangId, &str, &str, &str)] = &[
        ("python", "def f(a):\n    return a\n", "(a", "return a"),
        (
            "java",
            "class C {\n  int m(int p) {\n    return p;\n  }\n}\n",
            "int p",
            "return p",
        ),
    ];
    for &(lang, src, param_marker, use_marker) in cases {
        if grammar_missing(lang) {
            return;
        }
        let param = (src.find(param_marker).expect("param present") + param_marker.len() - 1) as u32;
        let use_site = (src.find(use_marker).expect("use present") + use_marker.len() - 1) as u32;
        let refs = resolve_stackgraph(lang, src.as_bytes()).expect("resolves");
        let edge = refs
            .intra
            .iter()
            .find(|e| e.use_start == use_site)
            .unwrap_or_else(|| panic!("{lang}: no edge for the use at {use_site}: {:?}", refs.intra));
        assert_eq!(
            (edge.use_end, edge.def_start, edge.def_end),
            (use_site + 1, param, param + 1),
            "{lang}"
        );
    }
}

#[test]
fn each_file_is_parsed_once() {
    for &(lang, src, _, _) in SAMPLES {
        if grammar_missing(lang) {
            return;
        }
        let builder_parses = tree_sitter_stack_graphs::parses_on_this_thread();
        let bounded_parses = crate::lang::PARSE_CALLS.with(std::cell::Cell::get);

        resolve_stackgraph(lang, src.as_bytes()).expect("resolves");

        let builder_after = tree_sitter_stack_graphs::parses_on_this_thread();
        let bounded_after = crate::lang::PARSE_CALLS.with(std::cell::Cell::get);
        assert_eq!(builder_after - builder_parses, 1, "{lang}: the graph build parses once");
        assert_eq!(
            bounded_after - bounded_parses,
            0,
            "{lang}: nothing parses the source again"
        );

        // The hook counts: the reference path's second parse is visible on it.
        let mut out = FileResolvedRefs::new(lang);
        populate_imports_exports(lang, src.as_bytes(), &mut out);
        assert_eq!(
            crate::lang::PARSE_CALLS.with(std::cell::Cell::get) - bounded_after,
            1,
            "{lang}: the reference path parses again"
        );
    }
}

#[test]
fn resolving_a_then_b_then_a_on_one_thread_repeats_a() {
    let (python_a, python_b) = (SAMPLES[2].1, SAMPLES[1].1);
    let (java_a, java_b) = (SAMPLES[4].1, SAMPLES[6].1);
    for (lang, a, b) in [("python", python_a, python_b), ("java", java_a, java_b)] {
        if grammar_missing(lang) {
            return;
        }
        scratch::discard_kept();
        let first_a = render(&resolve_stackgraph(lang, a.as_bytes()).expect("a resolves"));
        assert!(
            scratch::kept_capacity().is_some(),
            "{lang}: a small file keeps its scratch"
        );
        let first_b = render(&resolve_stackgraph(lang, b.as_bytes()).expect("b resolves"));
        let second_a = render(&resolve_stackgraph(lang, a.as_bytes()).expect("a resolves again"));
        let second_b = render(&resolve_stackgraph(lang, b.as_bytes()).expect("b resolves again"));

        assert_ne!(first_a, first_b, "{lang}: the two files must differ");
        assert_eq!(second_a, first_a, "{lang}: a after b");
        assert_eq!(second_b, first_b, "{lang}: b after a");
        assert_eq!(
            first_a,
            render(&reference(lang, a)),
            "{lang}: a matches a fresh resolve"
        );
    }
}

#[test]
fn a_failed_resolve_does_not_poison_the_next_one() {
    if grammar_missing("python") {
        return;
    }
    let good = SAMPLES[0].1;
    let before = render(&resolve_stackgraph("python", good.as_bytes()).expect("resolves"));
    assert!(resolve_stackgraph("python", b"def (:\n  \x00 class").is_none());
    let after = render(&resolve_stackgraph("python", good.as_bytes()).expect("resolves after a failure"));
    assert_eq!(after, before);
}

fn grow(scratch: &mut Scratch, nodes: usize) {
    let file = scratch.graph.get_or_create_file("<grow>");
    for _ in 0..nodes {
        let id = scratch.graph.new_node_id(file);
        scratch.graph.add_scope_node(id, false);
    }
}

#[test]
fn a_kept_scratch_is_empty_and_keeps_its_capacity() {
    scratch::discard_kept();
    let grown = scratch::with_scratch(|s| {
        grow(s, 2_000);
        s.retained_capacity()
    });
    assert!(scratch::kept_capacity().is_some(), "a small scratch is kept");
    scratch::with_scratch(|s| {
        assert_eq!(s.graph.iter_nodes().count(), Scratch::new().graph.iter_nodes().count());
        assert!(s.graph.iter_files().next().is_none());
        assert!(
            s.retained_capacity() >= grown / 2,
            "the reused scratch keeps the capacity the earlier file grew: {} vs {grown}",
            s.retained_capacity()
        );
    });
}

#[test]
fn a_scratch_grown_past_the_cap_is_dropped_not_kept() {
    scratch::discard_kept();
    scratch::with_scratch(|s| grow(s, 10));
    assert!(scratch::kept_capacity().is_some(), "a small scratch is kept");

    scratch::with_scratch(|s| grow(s, MAX_RETAINED_CAPACITY + 1));
    assert_eq!(
        scratch::kept_capacity(),
        None,
        "an oversized scratch must not be retained"
    );

    scratch::with_scratch(|s| grow(s, 10));
    let kept = scratch::kept_capacity().expect("the next small file keeps a fresh scratch");
    assert!(
        kept <= MAX_RETAINED_CAPACITY,
        "kept {kept} over the cap {MAX_RETAINED_CAPACITY}"
    );
}

#[test]
fn releasing_the_workers_drops_every_threads_kept_scratch() {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().expect("pool");
    pool.broadcast(|_| scratch::with_scratch(|s| grow(s, 100)));
    let kept: Vec<_> = pool.broadcast(|_| scratch::kept_capacity());
    assert!(
        kept.iter().all(Option::is_some),
        "every worker keeps its scratch: {kept:?}"
    );

    pool.install(scratch::discard_kept_on_all_workers);

    let after: Vec<_> = pool.broadcast(|_| scratch::kept_capacity());
    assert!(
        after.iter().all(Option::is_none),
        "no worker keeps arenas after release: {after:?}"
    );
}
