use std::ops::ControlFlow;
use std::panic::{catch_unwind, panic_any};

use basemind_engine::lang::{
    ParseOutcome, parse_with_default_timeout, parse_with_default_timeout_and_progress, with_parser,
};

const FRESH: &[u8] = b"pub struct Fresh;\n";

fn source() -> String {
    let statements = "    let _ = 1u32 + 2;\n".repeat(512);
    format!("pub fn leading() {{\n{statements}}}\npub fn trailing() {{}}\n")
}

fn fingerprint(outcome: ParseOutcome, source_len: usize) -> String {
    let ParseOutcome::Ok(tree) = outcome else {
        panic!("expected a complete syntax tree: {outcome:?}");
    };
    let root = tree.root_node();
    assert!(!root.has_error());
    assert_eq!(root.end_byte(), source_len);
    root.to_sexp()
}

#[test]
fn raw_parse_stops_at_the_first_interior_byte_and_preserves_the_typed_reason() {
    #[derive(Debug, PartialEq, Eq)]
    struct Stopped(usize);

    let source = source();
    with_parser("rust", |parser| {
        let fresh = fingerprint(parse_with_default_timeout(parser, FRESH), FRESH.len());
        let mut offsets = Vec::new();
        let stopped = parse_with_default_timeout_and_progress(parser, source.as_bytes(), |offset| {
            offsets.push(offset);
            if (1..source.len()).contains(&offset) {
                ControlFlow::Break(Stopped(offset))
            } else {
                ControlFlow::Continue(())
            }
        });
        let ControlFlow::Break(reason) = stopped else {
            panic!("the typed stop must be returned instead of a syntax tree");
        };
        let interior: Vec<_> = offsets
            .into_iter()
            .filter(|offset| (1..source.len()).contains(offset))
            .collect();
        assert_eq!(interior, [reason.0]);
        assert_eq!(
            fingerprint(parse_with_default_timeout(parser, FRESH), FRESH.len()),
            fresh
        );

        let mut furthest = 0;
        let ControlFlow::<(), _>::Continue(complete) =
            parse_with_default_timeout_and_progress(parser, source.as_bytes(), |offset| {
                furthest = furthest.max(offset);
                ControlFlow::Continue(())
            })
        else {
            panic!("no stop was requested");
        };
        assert!(furthest > reason.0);
        assert_eq!(
            fingerprint(complete, source.len()),
            fingerprint(parse_with_default_timeout(parser, source.as_bytes()), source.len()),
        );
    })
    .expect("load the pinned Rust parser");
}

#[test]
fn raw_parse_resumes_callback_panic_after_reset() {
    let source = source();
    let fresh = with_parser("rust", |parser| {
        fingerprint(parse_with_default_timeout(parser, FRESH), FRESH.len())
    })
    .expect("load the pinned Rust parser");
    let panic = catch_unwind(|| {
        with_parser("rust", |parser| {
            parse_with_default_timeout_and_progress(parser, source.as_bytes(), |offset| {
                if (1..source.len()).contains(&offset) {
                    panic_any("raw progress callback panic");
                }
                ControlFlow::<()>::Continue(())
            })
        })
    })
    .expect_err("the callback panic reaches the Rust caller");
    assert_eq!(
        panic.downcast_ref::<&str>().copied(),
        Some("raw progress callback panic")
    );
    let after = with_parser("rust", |parser| {
        fingerprint(parse_with_default_timeout(parser, FRESH), FRESH.len())
    })
    .expect("reuse the parser on the same thread");
    assert_eq!(after, fresh);
}
