use std::ops::ControlFlow;
use std::panic::{catch_unwind, panic_any};

use basemind_engine::extract::l1::{extract_l1, extract_l1_with_parse_progress};

const NEXT_FILE: &[u8] = b"pub struct Fresh;\n";

fn rust_source() -> String {
    let statements = "    let _ = 1u32 + 2;\n".repeat(512);
    format!("pub fn leading() {{\n{statements}}}\npub fn trailing() {{}}\n")
}

fn assert_parser_reusable() {
    let fresh = extract_l1("rust", NEXT_FILE).expect("parse a different file on the same thread");
    let names: Vec<_> = fresh.symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    assert_eq!(names, ["Fresh"]);
    assert_eq!(fresh.size_bytes, NEXT_FILE.len() as u64);
    assert!(!fresh.had_errors);
}

#[test]
fn l1_parse_can_stop_at_an_interior_byte_without_returning_an_outline() {
    let source = rust_source();
    let mut offsets = Vec::new();
    let interrupted = extract_l1_with_parse_progress("rust", source.as_bytes(), |offset| {
        offsets.push(offset);
        if (1..source.len()).contains(&offset) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .expect("stopping is a normal outcome");
    assert!(interrupted.is_none());
    let stopped_at = *offsets.last().expect("observe the native parser");
    assert!((1..source.len()).contains(&stopped_at));
    assert_eq!(
        offsets
            .iter()
            .filter(|offset| (1..source.len()).contains(*offset))
            .count(),
        1,
        "the parser must stop at the first interior callback"
    );
    assert_parser_reusable();

    let mut furthest = 0;
    let complete = extract_l1_with_parse_progress("rust", source.as_bytes(), |offset| {
        furthest = furthest.max(offset);
        ControlFlow::Continue(())
    })
    .expect("extract the same source")
    .expect("no stop requested");
    let names: Vec<_> = complete.symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    assert_eq!(names, ["leading", "trailing"]);
    assert!(!complete.had_errors);
    assert_eq!(
        complete,
        extract_l1("rust", source.as_bytes()).expect("outline without progress")
    );
    assert!(furthest > stopped_at, "the control must parse past the stop offset");
}

#[test]
fn l1_progress_callback_panic_resumes_after_the_parser_is_reset() {
    let source = rust_source();
    let result = catch_unwind(|| {
        extract_l1_with_parse_progress("rust", source.as_bytes(), |offset| {
            if (1..source.len()).contains(&offset) {
                panic_any("progress callback panic");
            }
            ControlFlow::Continue(())
        })
    });
    let panic = result.expect_err("the caller's panic should propagate to Rust");
    assert_eq!(panic.downcast_ref::<&str>().copied(), Some("progress callback panic"));
    assert_parser_reusable();
}
