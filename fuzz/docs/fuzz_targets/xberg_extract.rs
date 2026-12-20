//! xberg's extraction called directly on the same mutated documents as `docs_scan_file`, without any
//! of basemind's routing, memory gate or chunking. A fault here is xberg's; a fault only in
//! `docs_scan_file` is basemind's.
//!
//! Each input runs twice, once with xberg's markdown chunker on (as the scan configures it) and once
//! with chunking off, so a chunker fault is told from a parser fault. Invariants: no panic or abort;
//! each call returns within the budget; the same bytes give the same text twice.

#![no_main]

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use basemind_fuzz_docs::DocInput;
use libfuzzer_sys::fuzz_target;
use xberg::core::config::processing::{ChunkerType, ChunkingConfig, TableChunkingMode};
use xberg::core::config::{ExtractionConfig, OutputFormat};
use xberg::extractors::security::SecurityLimits;
use xberg::{ExtractInput, extract};

const TIMEOUT_SECS: u64 = 20;
const MAX_PAGES: usize = 500;
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 1000;

/// Inputs up to this size run twice per configuration to prove the text is stable.
const REPEAT_UP_TO_BYTES: usize = 256 * 1024;

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

fn config(chunked: bool) -> ExtractionConfig {
    let chunking = chunked.then(|| ChunkingConfig {
        max_size: 1000,
        overlap: 200,
        embedding: None,
        chunker_type: ChunkerType::Markdown,
        table_chunking: TableChunkingMode::RepeatHeader,
        ..Default::default()
    });
    ExtractionConfig {
        use_cache: false,
        ocr_mode: xberg::core::config::OcrMode::Disabled,
        chunking,
        extraction_timeout_secs: Some(TIMEOUT_SECS),
        security_limits: Some(SecurityLimits {
            max_pages: Some(MAX_PAGES),
            max_archive_size: MAX_ARCHIVE_BYTES,
            max_files_in_archive: MAX_ARCHIVE_ENTRIES,
            ..SecurityLimits::default()
        }),
        output_format: OutputFormat::Markdown,
        ..Default::default()
    }
}

/// The extracted text, or why there is none.
fn run(input: &DocInput, chunked: bool) -> Result<String, String> {
    let request = ExtractInput::from_bytes(input.bytes.clone(), input.labelled_as.mime(), Some(input.file_name()));
    let started = Instant::now();
    let outcome = runtime().block_on(extract(request, &config(chunked)));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(TIMEOUT_SECS + 8),
        "xberg took {elapsed:?} on {} bytes of {:?} (chunked: {chunked}), past its {TIMEOUT_SECS}s budget",
        input.bytes.len(),
        input.format
    );
    match outcome {
        Ok(extraction) => extraction
            .results
            .first()
            .map(|result| result.content.clone())
            .ok_or_else(|| {
                extraction
                    .errors
                    .first()
                    .map_or_else(|| "no result".to_string(), |e| e.message.clone())
            }),
        Err(error) => Err(error.to_string()),
    }
}

fuzz_target!(|data: &[u8]| {
    let Some(input) = DocInput::decode(data) else { return };
    for chunked in [true, false] {
        let first = run(&input, chunked);
        if input.bytes.len() <= REPEAT_UP_TO_BYTES {
            let second = run(&input, chunked);
            assert_eq!(
                first, second,
                "xberg gave a different result the second time ({:?} as {:?}, chunked: {chunked})",
                input.format, input.labelled_as
            );
        }
    }
});
