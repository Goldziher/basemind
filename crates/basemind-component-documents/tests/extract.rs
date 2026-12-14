//! The component's own answers: which files it covers, what text it extracts, and how one batch's
//! outcomes line up with its files.

use basemind_component_documents::{COMPONENT, DocumentsComponent, Format, covers, extract};
use basemind_component_protocol::{
    BasemindComponent, BatchFile, Configure, ExtractBatch, ExtractOutcome, Request, Response, decode_describe,
    decode_response, encode_request, sidecar::pack_call,
};

/// The fixture `name` under `tests/fixtures`.
fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(path).expect("a fixture")
}

#[test]
fn should_render_markdown_text_and_notebooks_itself_and_hand_the_rest_to_xberg() {
    assert_eq!(Format::of("docs/guide.md"), Format::Markdown);
    assert_eq!(Format::of("GUIDE.MD"), Format::Markdown);
    assert_eq!(Format::of("notes.txt"), Format::Text);
    assert_eq!(Format::of("analysis.ipynb"), Format::Notebook);
    assert_eq!(Format::of("report.docx"), Format::Document);
    assert_eq!(Format::of("no-extension"), Format::Document);
}

/// An image is covered only when OCR is compiled in: without it xberg returns metadata and no
/// text, so the core's extractor answers instead. HEIC and HEIF also need the `heic` feature.
#[test]
fn an_image_is_covered_exactly_when_ocr_is_compiled_in() {
    assert_eq!(covers("image/png"), cfg!(feature = "ocr"));
    assert_eq!(covers("image/jpeg"), cfg!(feature = "ocr"));
    assert_eq!(covers("image/heic"), cfg!(feature = "heic"));
    assert_eq!(covers("image/heif"), cfg!(feature = "heic"));
    // SVG is covered as XML text, not as a raster image, with or without OCR.
    assert!(covers("image/svg+xml"));
}

/// OCR needs Tesseract's trained data. Run it with a directory holding `eng.traineddata`:
///
/// ```sh
/// BASEMIND_TESSDATA_DIR=/opt/homebrew/share/tessdata \
///   cargo test -p basemind-component-documents --features ocr --test extract -- --ignored
/// ```
#[cfg(feature = "ocr")]
#[test]
#[ignore = "needs BASEMIND_TESSDATA_DIR with eng.traineddata"]
fn an_image_is_ocrd_and_its_text_comes_back() {
    let dir = std::env::var_os("BASEMIND_TESSDATA_DIR").expect("BASEMIND_TESSDATA_DIR must name tessdata");
    assert!(
        std::path::Path::new(&dir).join("eng.traineddata").is_file(),
        "eng.traineddata in {dir:?}"
    );
    let bytes = fixture("notice.png");
    let document = extract("notice.png", "image/png", &bytes).expect("the image OCRs");
    let text = document.text.to_lowercase();
    assert!(text.contains("retry"), "{}", document.text);
    assert!(text.contains("upload"), "{}", document.text);
    assert!(!document.chunks.is_empty(), "the text is chunked");
}

/// The pure-Rust formats this build links are covered; HEIC and HEIF follow the `heic` feature,
/// and a format outside the document tier is declined per file (#855).
#[test]
fn should_cover_every_pure_rust_document_format() {
    for mime in [
        "text/markdown",
        "text/plain",
        "text/html",
        "text/mdx",
        "application/xml",
        "application/xhtml+xml",
        "application/x-ipynb+json",
        "message/rfc822",
        "application/pdf",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "application/vnd.oasis.opendocument.text",
        "application/rtf",
        "application/msword",
    ] {
        assert!(covers(mime), "{mime} should be covered");
    }
    assert_eq!(covers("image/png"), cfg!(feature = "ocr"));
    assert_eq!(covers("image/heic"), cfg!(feature = "heic"));
    assert_eq!(covers("image/heif"), cfg!(feature = "heic"));
    assert!(!covers("application/octet-stream"));
}

#[test]
fn a_plain_text_file_is_its_own_extraction() {
    let bytes = fixture("notes.txt");
    let extracted = extract("notes.txt", "text/plain", &bytes).expect("text extracts");
    assert_eq!(extracted.text.as_bytes(), bytes.as_slice());
    assert_eq!(extracted.pages, 0);
    assert_eq!(extracted.ocr_pages, 0);
    assert!(extracted.warnings.is_empty());
}

#[test]
fn markdown_is_rendered_to_markdown() {
    let bytes = fixture("guide.md");
    let extracted = extract("guide.md", "text/markdown", &bytes).expect("markdown extracts");
    assert!(extracted.text.contains("# Documents helper"), "{}", extracted.text);
    assert!(extracted.text.contains("basemind component install documents"));
    assert!(extracted.text.contains("Research & development"), "{}", extracted.text);
    // The fenced block keeps its entity: inside code it is literal content.
    assert!(
        extracted.text.contains("R&amp;D is literal here."),
        "{}",
        extracted.text
    );
    assert_eq!(extracted.chunks.len(), 1, "the fixture fits one chunk");
    assert_eq!(
        extracted.chunks[0].source.as_deref(),
        Some("heading"),
        "the answer carries xberg's chunk classification"
    );
    assert_eq!(
        extracted.chunks[0].section,
        vec!["Documents helper".to_string()],
        "the answer carries the heading trail"
    );
    assert!(extracted.text.contains("```"), "{}", extracted.text);
    // At most eight warnings are kept, the same cap the core applies.
    assert!(extracted.warnings.len() <= 8);
}

#[test]
fn a_notebook_is_rendered_from_its_cells() {
    let bytes = fixture("analysis.ipynb");
    let extracted = extract("analysis.ipynb", "application/x-ipynb+json", &bytes).expect("a notebook extracts");
    assert!(extracted.text.contains("# Notebook fixture"), "{}", extracted.text);
    assert!(extracted.text.contains("def total(values)"), "{}", extracted.text);
}

#[test]
fn a_notebook_that_does_not_parse_fails_with_its_reason() {
    let reason = extract("broken.ipynb", "application/x-ipynb+json", b"{ not json").expect_err("invalid JSON");
    assert!(reason.contains("broken.ipynb"), "{reason}");
}

#[test]
fn describe_names_the_component_and_the_extract_capability() {
    let describe = decode_describe(&DocumentsComponent::new().describe().expect("describe")).expect("decodes");
    assert_eq!(describe.component, COMPONENT);
    assert_eq!(describe.protocol, basemind_component_protocol::PROTOCOL_VERSION);
    assert_eq!(describe.capabilities.len(), 1);
    assert_eq!(describe.capabilities[0].capability, "extract");
    assert!(
        describe.capabilities[0].languages.is_empty(),
        "a format is not a language"
    );
}

/// One batch: the covered file extracts, the uncovered one is declined, and each outcome stays
/// paired with its file.
#[test]
fn a_batch_answers_one_outcome_per_file_in_order() {
    let markdown = fixture("guide.md");
    let start = u32::try_from(markdown.len()).expect("a fixture fits a u32");
    let files = vec![
        BatchFile {
            path: "docs/guide.md".to_string(),
            language: "text/markdown".to_string(),
            digest: blake3::hash(&markdown).to_hex().to_string(),
            start: 0,
            len: start,
        },
        BatchFile {
            path: "docs/archive.zip".to_string(),
            language: "application/zip".to_string(),
            digest: String::new(),
            start,
            len: 0,
        },
    ];
    let header = encode_request(&Request::Extract(ExtractBatch {
        // No `Configure` arrived, so the session's generation is the host's unconfigured `0`.
        config_id: 0,
        engine: "xberg".to_string(),
        files,
    }))
    .expect("encode");
    let payload = pack_call(&header, &markdown).expect("pack");
    let (header, body) = basemind_component_protocol::sidecar::unpack_call(&payload).expect("split");
    let answer = DocumentsComponent::new().call(header, body).expect("a call");
    let Response::Extracted(result) = decode_response(&answer).expect("decode") else {
        panic!("an extraction answer");
    };
    assert_eq!(result.items.len(), 2);
    assert!(matches!(result.items[0], ExtractOutcome::Extracted(_)));
    assert!(matches!(result.items[1], ExtractOutcome::Declined(_)));
    assert!(
        result.reads.is_empty(),
        "a documents helper reads nothing outside its batch"
    );
}

/// A body that does not match the digest the host declared is refused for that file: extracting the
/// wrong bytes would index text the file does not hold.
#[test]
fn a_file_whose_body_does_not_match_its_digest_fails() {
    let bytes = fixture("guide.md");
    let header = encode_request(&Request::Extract(ExtractBatch {
        config_id: 0,
        engine: "xberg".to_string(),
        files: vec![BatchFile {
            path: "docs/guide.md".to_string(),
            language: "text/markdown".to_string(),
            digest: blake3::hash(b"other").to_hex().to_string(),
            start: 0,
            len: u32::try_from(bytes.len()).expect("a fixture fits a u32"),
        }],
    }))
    .expect("encode");
    let payload = pack_call(&header, &bytes).expect("pack");
    let (header, body) = basemind_component_protocol::sidecar::unpack_call(&payload).expect("split");
    let answer = DocumentsComponent::new().call(header, body).expect("a call");
    let Response::Extracted(result) = decode_response(&answer).expect("decode") else {
        panic!("an extraction answer");
    };
    assert!(
        matches!(&result.items[0], ExtractOutcome::Failed(reason) if reason.contains("digest")),
        "{:?}",
        result.items
    );
}

/// One extraction batch of the Markdown fixture, built under `config_id`.
fn markdown_batch(config_id: u64, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let header = encode_request(&Request::Extract(ExtractBatch {
        config_id,
        engine: "xberg".to_string(),
        files: vec![BatchFile {
            path: "docs/guide.md".to_string(),
            language: "text/markdown".to_string(),
            digest: blake3::hash(bytes).to_hex().to_string(),
            start: 0,
            len: u32::try_from(bytes.len()).expect("a fixture fits a u32"),
        }],
    }))
    .expect("encode");
    let payload = pack_call(&header, bytes).expect("pack");
    let (header, body) = basemind_component_protocol::sidecar::unpack_call(&payload).expect("split");
    (header.to_vec(), body.to_vec())
}

/// The batch names the configuration generation it was built under: a batch from another generation
/// is not extracted, because the configuration it assumed is no longer the session's.
#[test]
fn a_batch_from_another_configuration_generation_fails_every_file() {
    let bytes = fixture("guide.md");
    let component = DocumentsComponent::new();
    let configure = encode_request(&Request::Configure(Configure {
        config_id: 4,
        fingerprint: "f".to_string(),
        toml: String::new(),
    }))
    .expect("encode");
    let answer = component.call(&configure, &[]).expect("a configure");
    assert_eq!(
        decode_response(&answer).expect("decode"),
        Response::Configured,
        "the session records the generation"
    );

    let (header, body) = markdown_batch(4, &bytes);
    let answer = component.call(&header, &body).expect("a call");
    let Response::Extracted(result) = decode_response(&answer).expect("decode") else {
        panic!("an extraction answer");
    };
    assert!(
        matches!(result.items[0], ExtractOutcome::Extracted(_)),
        "the configured generation extracts: {:?}",
        result.items
    );

    let (header, body) = markdown_batch(5, &bytes);
    let answer = component.call(&header, &body).expect("a call");
    let Response::Extracted(result) = decode_response(&answer).expect("decode") else {
        panic!("an extraction answer");
    };
    assert!(
        matches!(
            &result.items[0],
            ExtractOutcome::Failed(reason)
                if reason.contains("generation 5") && reason.contains("generation 4")
        ),
        "{:?}",
        result.items
    );
}

/// The component answers the enrichment the host would otherwise compute: the text fixture is
/// English, so the detector reports it beside the chunks the host stores.
#[test]
fn a_text_document_carries_its_chunks_and_enrichment() {
    let bytes = fixture("notes.txt");
    let extracted = extract("notes.txt", "text/plain", &bytes).expect("text extracts");
    assert_eq!(extracted.detected_languages.first().map(String::as_str), Some("eng"));
    assert!(!extracted.chunks.is_empty(), "the answer carries chunks");
    assert!(extracted.chunks.len() > 1, "the fixture is longer than one chunk");
    assert_eq!(
        extracted.chunks[0].line_start,
        Some(1),
        "a text chunk cites its source lines"
    );
}

/// A malformed request is still answered with a well-formed document, never a panic across the
/// process boundary: the fault component's conformance run drives its own stub, and this pins the
/// shape the documents binary answers.
#[test]
fn the_batch_answer_is_a_well_formed_document() {
    let bytes = fixture("guide.md");
    let (header, body) = markdown_batch(0, &bytes);
    let answer = DocumentsComponent::new().call(&header, &body).expect("a call");
    let Response::Extracted(result) = decode_response(&answer).expect("decode") else {
        panic!("an extraction answer");
    };
    let ExtractOutcome::Extracted(document) = &result.items[0] else {
        panic!("the covered file extracts: {:?}", result.items);
    };
    assert!(document.text.contains("# Documents helper"), "{}", document.text);
    assert!(
        document.chunks[0].text.starts_with("# Documents helper"),
        "the first chunk indexes the document's start"
    );
    assert_eq!(document.pages, 0);
}
