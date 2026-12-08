//! Extracted-text-shaped input through the document chunkers: the linear chunker directly, and the
//! full extraction (source-text chunking, line lookup, entity placement) of a file holding the text.
//!
//! Inputs include a single 4 MiB line, an email with only a header, and HTML nested thousands of
//! levels deep. Invariants: no panic or abort; the linear spans are ordered, gap-free and within the
//! window; a chunk never ends before it starts; extraction finishes within its budget; and the same
//! bytes give the same document (or the same error) twice.

#![no_main]

use std::time::{Duration, Instant};

use basemind_engine::extract::ExtractError;
use basemind_engine::extract::doc::{DocConfig, extract_doc};
use basemind_engine::extract::doc_guard::linear_chunk_spans;
use basemind_fuzz_docs::{TextInput, work_dir};
use libfuzzer_sys::fuzz_target;

const EXTRACTION_TIMEOUT_SECS: u64 = 20;

/// Inputs up to this size are extracted twice to prove the result is stable.
const REPEAT_UP_TO_BYTES: usize = 256 * 1024;

fn check_linear_spans(input: &TextInput) {
    let started = Instant::now();
    let spans = linear_chunk_spans(&input.text, input.max_chars, input.overlap);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(20),
        "linear chunking of {} bytes took {elapsed:?}",
        input.text.len()
    );
    let mut previous_start = None;
    let mut previous_end = 0;
    for &(start, end) in &spans {
        assert!(input.text.is_char_boundary(start) && input.text.is_char_boundary(end));
        assert!(
            start < end && end > previous_end,
            "spans advance: ({start}, {end}) after {previous_end}"
        );
        assert!(
            start <= previous_end,
            "a gap before ({start}, {end}); the last span ended at {previous_end}"
        );
        assert!(previous_start.is_none_or(|before| start > before), "starts increase");
        assert!(input.text[start..end].chars().count() <= input.max_chars);
        previous_start = Some(start);
        previous_end = end;
    }
    assert!(spans.len() <= input.text.len() + 1);
}

fn doc_config(input: &TextInput) -> DocConfig {
    DocConfig {
        extraction_timeout_secs: EXTRACTION_TIMEOUT_SECS,
        embed: false,
        max_characters: input.max_chars,
        overlap: input.overlap,
        ..DocConfig::default()
    }
}

fn extract_once(
    path: &std::path::Path,
    mime: &str,
    input: &TextInput,
) -> Result<basemind_engine::extract::doc::FileMapDoc, String> {
    let started = Instant::now();
    let result = extract_doc(path, Some(mime), &doc_config(input));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(EXTRACTION_TIMEOUT_SECS + 8),
        "extraction took {elapsed:?}, past its {EXTRACTION_TIMEOUT_SECS}s budget"
    );
    match result {
        Ok(doc) => Ok(doc),
        Err(ExtractError::DocTimeout(budget)) => panic!("extraction hit its {budget:?} budget"),
        Err(error) => Err(error.to_string()),
    }
}

fn check_document(doc: &basemind_engine::extract::doc::FileMapDoc) {
    assert_eq!(doc.embedding_dim, 0, "embedding is off");
    assert!(doc.processing_warnings.len() <= 8);
    assert!(
        doc.chunks.len() <= doc.content.len() + 1,
        "{} chunks for {} bytes",
        doc.chunks.len(),
        doc.content.len()
    );
    for chunk in &doc.chunks {
        assert!(
            chunk.byte_start <= chunk.byte_end,
            "{} > {}",
            chunk.byte_start,
            chunk.byte_end
        );
        if let (Some(first), Some(last)) = (chunk.line_start, chunk.line_end) {
            assert!(first <= last, "lines {first}..{last}");
        }
    }
}

fn check_extraction(input: &TextInput) {
    let format = input.kind.format();
    let path = work_dir("docs_chunking").join(format!("input.{}", format.extension()));
    std::fs::write(&path, &input.text).expect("write the text");
    let first = extract_once(&path, format.mime(), input);
    if let Ok(doc) = &first {
        check_document(doc);
    }
    if input.text.len() <= REPEAT_UP_TO_BYTES {
        let second = extract_once(&path, format.mime(), input);
        assert_eq!(
            first, second,
            "the same bytes gave a different result the second time ({format:?})"
        );
    }
}

fuzz_target!(|input: TextInput| {
    check_linear_spans(&input);
    check_extraction(&input);
});
