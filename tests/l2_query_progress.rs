use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};

use basemind_engine::extract::l2::{extract_l2, extract_l2_with_progress};
use basemind_engine::lang::QueryKind;

const REPEATS: usize = 512;

fn source() -> String {
    (0..REPEATS)
        .map(|index| format!("/// Item.\nfn item_{index}() {{ callee(); }}\n"))
        .collect()
}

fn continue_parse(_: usize) -> ControlFlow<QueryKind> {
    ControlFlow::Continue(())
}

fn expect_stop(source: &[u8], phase: QueryKind) {
    let mut callbacks = 0;
    let mut passed_calls = 0;
    let outcome = extract_l2_with_progress("rust", source, continue_parse, |kind| {
        if kind == phase {
            callbacks += 1;
            ControlFlow::Break(kind)
        } else {
            passed_calls += 1;
            ControlFlow::Continue(())
        }
    })
    .expect("typed stop is an ordinary result");
    let ControlFlow::Break(stopped) = outcome else {
        panic!("no L2 map may escape a stopped query");
    };
    assert_eq!(stopped, phase);
    assert_eq!(callbacks, 1, "the native query must stop on its first requested stop");
    if matches!(phase, QueryKind::Docs) {
        assert!(passed_calls > 0, "calls must be traversed before the docs stop");
    }
}

#[test]
fn l2_calls_stop_during_native_query_traversal() {
    check_stop_and_reuse(QueryKind::Calls);
}

#[test]
fn l2_docs_stop_during_native_query_traversal() {
    check_stop_and_reuse(QueryKind::Docs);
}

fn check_stop_and_reuse(phase: QueryKind) {
    let source = source();
    let expected = extract_l2("rust", source.as_bytes()).expect("legacy L2 map");
    assert_eq!((expected.calls.len(), expected.docs.len()), (REPEATS, REPEATS));
    expect_stop(source.as_bytes(), phase);

    let mut callbacks = 0;
    let result = extract_l2_with_progress("rust", source.as_bytes(), continue_parse, |kind| {
        callbacks += usize::from(kind == phase);
        ControlFlow::Continue(())
    })
    .expect("reuse the same native query cursor");
    assert!(matches!(result, ControlFlow::Continue(map) if map == expected));
    assert!(callbacks > 1, "the complete walk must advance past the stop");
}

#[test]
fn l2_query_callback_panic_resumes_after_releasing_the_cursor() {
    let source = source();
    let expected = extract_l2("rust", source.as_bytes()).expect("legacy L2 map");
    let panic = catch_unwind(AssertUnwindSafe(|| {
        extract_l2_with_progress("rust", source.as_bytes(), continue_parse, |_| {
            panic!("native query progress fixture");
        })
    }))
    .expect_err("the query callback panic reaches Rust");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"native query progress fixture"));
    let result = extract_l2_with_progress("rust", source.as_bytes(), continue_parse, |_| ControlFlow::Continue(()))
        .expect("reuse the cursor after panic");
    assert!(matches!(result, ControlFlow::Continue(map) if map == expected));
}

#[test]
fn l2_query_progress_keeps_macro_calls_and_markdown_references() {
    let rust = b"cfg_rt! { pub fn spawn() { helper(); } }\n";
    let markdown = b"# Heading\n\nSee [[Target#Section|label]] and [a note](My%20Note.md).\n";
    for (language, source, callee) in [
        ("rust", rust.as_slice(), "helper"),
        ("markdown", markdown.as_slice(), "My Note"),
    ] {
        let expected = extract_l2(language, source).expect("legacy L2 map");
        assert_eq!(expected.calls.iter().filter(|call| call.callee == callee).count(), 1);
        let result = extract_l2_with_progress(language, source, continue_parse, |_| ControlFlow::Continue(()))
            .expect("extract L2 with progress");
        assert!(matches!(result, ControlFlow::Continue(map) if map == expected));
    }
}
