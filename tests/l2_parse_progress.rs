use std::ops::ControlFlow;

use basemind_engine::extract::l2::{extract_l2, extract_l2_with_parse_progress};

#[test]
fn l2_parse_stops_at_the_first_interior_byte_and_reuses_the_parser() {
    #[derive(Debug, PartialEq, Eq)]
    struct Stopped(usize);

    let statements = "    let _ = 1u32 + 2;\n".repeat(512);
    let source = format!("/// Entry point.\npub fn entry() {{\n{statements}    trailing();\n}}\n");
    let fresh = b"pub fn fresh() { other(); }\n";
    let fresh_map = extract_l2("rust", fresh).expect("parse the fresh control");
    assert!(fresh_map.calls.iter().any(|call| call.callee == "other"));

    let mut interior = Vec::new();
    let stopped = extract_l2_with_parse_progress("rust", source.as_bytes(), |offset| {
        if (1..source.len()).contains(&offset) {
            interior.push(offset);
            ControlFlow::Break(Stopped(offset))
        } else {
            ControlFlow::Continue(())
        }
    })
    .expect("a stop is an ordinary result");
    let ControlFlow::Break(reason) = stopped else {
        panic!("expected a typed stop without an L2 map");
    };
    assert_eq!(interior, [reason.0]);
    assert_eq!(extract_l2("rust", fresh).expect("reuse the same parser"), fresh_map);

    let mut furthest = 0;
    let ControlFlow::<(), _>::Continue(complete) =
        extract_l2_with_parse_progress("rust", source.as_bytes(), |offset| {
            furthest = furthest.max(offset);
            ControlFlow::Continue(())
        })
        .expect("extract complete Rust L2")
    else {
        panic!("no stop was requested");
    };
    assert!(furthest > reason.0);
    assert!(complete.calls.iter().any(|call| call.callee == "trailing"));
    assert!(!complete.docs.is_empty());
    assert_eq!(complete, extract_l2("rust", source.as_bytes()).expect("legacy Rust L2"));

    check_markdown_and_language_errors();
}

fn check_markdown_and_language_errors() {
    let markdown = b"# Heading\n\nSee [[Target#Section|label]] and [a note](My%20Note.md).\n";
    let ControlFlow::<(), _>::Continue(complete) =
        extract_l2_with_parse_progress("markdown", markdown, |_| ControlFlow::Continue(()))
            .expect("extract Markdown L2")
    else {
        panic!("no stop was requested");
    };
    assert!(complete.calls.iter().any(|call| call.callee == "Target"));
    assert!(complete.calls.iter().any(|call| call.callee == "My Note"));
    assert_eq!(complete, extract_l2("markdown", markdown).expect("legacy Markdown L2"));

    // This binary's only test checks missing grammars offline after its cold-cache parses. ~keep
    basemind::config::engine::update(|engine| engine.grammars.offline = true);
    let language = "l2_progress_unknown_language";
    let legacy = extract_l2(language, markdown).expect_err("the legacy API rejects an unknown language");
    let progress = extract_l2_with_parse_progress(language, markdown, |_| -> ControlFlow<()> {
        panic!("no native parser was obtained for this language")
    })
    .expect_err("the progress API rejects the same unknown language");
    assert_eq!(progress.to_string(), legacy.to_string());
}
