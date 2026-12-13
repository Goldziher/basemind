use std::time::Duration;

use super::super::fixture::{Doc, def, reference};
use super::super::proto::parse_document;
use super::*;

const SOURCE: &str = "package a\n\nfunc Foo() {}\nfunc Bar() { Foo() }\n";
const FOO: &str = "scip-go gomod m v1 a/Foo().";
const BAR: &str = "scip-go gomod m v1 a/Bar().";

fn fixture() -> Doc {
    Doc::new(
        "a.go",
        vec![def(2, 5, 8, FOO), def(3, 5, 8, BAR), reference(3, 13, 16, FOO)],
    )
}

fn verdict_of(
    doc: &Doc,
    source: &str,
    source_modified: Option<SystemTime>,
    index_modified: Option<SystemTime>,
) -> Result<Basis, StaleReason> {
    let encoded = doc.encode();
    let document = parse_document(&encoded).expect("decode");
    let lines = LineIndex::new(source.as_bytes()).expect("lines");
    check(&document, source.as_bytes(), &lines, source_modified, index_modified)
}

#[test]
fn matching_recorded_text_is_fresh_by_text() {
    let doc = fixture().with_text(SOURCE);
    assert_eq!(verdict_of(&doc, SOURCE, None, None), Ok(Basis::Text));
}

#[test]
fn recorded_text_that_differs_is_stale_even_when_the_definitions_would_match() {
    let doc = fixture().with_text(SOURCE);
    let edited = format!("{SOURCE}// edited\n");
    assert_eq!(verdict_of(&doc, &edited, None, None), Err(StaleReason::TextDiffers));
}

#[test]
fn without_text_matching_definitions_are_fresh_by_sample() {
    assert_eq!(verdict_of(&fixture(), SOURCE, None, None), Ok(Basis::Sampled));
}

#[test]
fn a_definition_that_moved_makes_the_document_stale() {
    let moved = format!("// header\n{SOURCE}");
    assert_eq!(
        verdict_of(&fixture(), &moved, None, None),
        Err(StaleReason::SampleMismatch)
    );
}

#[test]
fn a_renamed_definition_makes_the_document_stale() {
    let renamed = SOURCE.replace("Foo() {}", "Fox() {}");
    assert_eq!(
        verdict_of(&fixture(), &renamed, None, None),
        Err(StaleReason::SampleMismatch)
    );
}

#[test]
fn a_definition_past_the_end_of_the_file_makes_the_document_stale() {
    assert_eq!(
        verdict_of(&fixture(), "package a\n", None, None),
        Err(StaleReason::SampleMismatch)
    );
}

#[test]
fn a_file_newer_than_the_index_is_stale_without_text() {
    let index = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let newer = index + Duration::from_secs(1);
    assert_eq!(
        verdict_of(&fixture(), SOURCE, Some(newer), Some(index)),
        Err(StaleReason::SourceNewerThanIndex)
    );
    assert_eq!(
        verdict_of(&fixture(), SOURCE, Some(index), Some(newer)),
        Ok(Basis::Sampled)
    );
}

#[test]
fn a_file_newer_than_the_index_is_fresh_when_the_recorded_text_equals_it() {
    let index = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let doc = fixture().with_text(SOURCE);
    assert_eq!(
        verdict_of(&doc, SOURCE, Some(index + Duration::from_secs(5)), Some(index)),
        Ok(Basis::Text)
    );
}

#[test]
fn locals_and_constructors_are_not_sampled_against_a_name() {
    let doc = Doc::new(
        "a.go",
        vec![
            def(0, 0, 3, "local 1"),
            def(0, 0, 3, "scip-java maven g v1 Foo#`<init>`()."),
        ],
    );
    assert_eq!(verdict_of(&doc, "xyz\n", None, None), Ok(Basis::Sampled));
}

#[test]
fn a_local_definition_outside_the_file_is_still_stale() {
    let doc = Doc::new("a.go", vec![def(9, 0, 3, "local 1")]);
    assert_eq!(verdict_of(&doc, "xyz\n", None, None), Err(StaleReason::SampleMismatch));
}

#[test]
fn use_matches_checks_a_reference_against_its_symbols_name() {
    let encoded = fixture().encode();
    let document = parse_document(&encoded).expect("decode");
    let lines = LineIndex::new(SOURCE.as_bytes()).expect("lines");
    let use_site = &document.occurrences[2];
    assert!(use_matches(&document, SOURCE.as_bytes(), &lines, use_site));
    let shifted = format!("// x\n{SOURCE}");
    let shifted_lines = LineIndex::new(shifted.as_bytes()).expect("lines");
    assert!(!use_matches(&document, shifted.as_bytes(), &shifted_lines, use_site));
}

fn many_definitions(wrong: usize) -> Doc {
    let occurrences = (0..200)
        .map(|line| {
            let end = if line as usize == wrong { 2 } else { 1 };
            def(line, 0, end, "scip-go gomod m v1 a/x.")
        })
        .collect();
    Doc::new("a.go", occurrences)
}

#[test]
fn only_an_evenly_spaced_sample_of_the_definitions_is_verified() {
    let source = "x\n".repeat(200);
    // 200 definitions with a step of 7: index 1 is never sampled, index 7 is.
    assert_eq!(
        verdict_of(&many_definitions(1), &source, None, None),
        Ok(Basis::Sampled)
    );
    assert_eq!(
        verdict_of(&many_definitions(7), &source, None, None),
        Err(StaleReason::SampleMismatch)
    );
}
