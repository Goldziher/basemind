use super::*;

#[test]
fn preset_dim_for_balanced_returns_768() {
    let dim = preset_dim("balanced").expect("balanced preset");
    assert_eq!(dim, 768);
}

/// A cached doc embedded under `balanced` (dim 768) must NOT be reused when the configured
/// preset switches to `multilingual` (also dim 768, different model) — the dim matches, so only
/// the model check closes the stale-vector hole. It stays reusable when the preset is unchanged.
#[test]
fn cached_doc_not_reusable_when_preset_model_differs_at_same_dim() {
    use crate::extract::doc::{DocChunk, FileMapDoc};
    let doc = FileMapDoc {
        config_digest: String::new(),
        linear_chunked: false,
        text_fallback: false,
        embed_failed: false,
        processing_warnings: Vec::new(),
        schema_ver: 0,
        mime_type: "application/pdf".to_string(),
        content: "hello".to_string(),
        metadata: Vec::new(),
        detected_languages: Vec::new(),
        chunks: vec![DocChunk {
            byte_start: 0,
            byte_end: 5,
            text: "hello".to_string(),
            embedding: vec![0.0_f32; 768],
            ..DocChunk::default()
        }],
        embedding_model: crate::embeddings::model_key("balanced").into_owned(),
        embedding_dim: 768,
        keywords: Vec::new(),
        entities: Vec::new(),
        summary: None,
        language_confidences: Vec::new(),
    };

    let same = DocumentsConfig {
        embedding_preset: "balanced".to_string(),
        ..DocumentsConfig::default()
    };
    assert!(
        cached_doc_is_reusable(&doc, &same, true, "d"),
        "same preset (balanced) must reuse the cached vectors"
    );

    let switched = DocumentsConfig {
        embedding_preset: "multilingual".to_string(),
        ..DocumentsConfig::default()
    };
    assert!(
        !cached_doc_is_reusable(&doc, &switched, true, "d"),
        "switching balanced -> multilingual (same dim, different model) must force recompute"
    );

    assert!(
        cached_doc_is_reusable(&doc, &switched, false, "d"),
        "embedding off: cached doc is always reusable"
    );

    let remapped = FileMapDoc {
        embedding_model: "balanced@000000000000".to_string(),
        ..doc
    };
    assert!(
        !cached_doc_is_reusable(&remapped, &same, true, "d"),
        "another model under the preset name `balanced` must force recompute"
    );
}

/// Structural regression guard for the streaming-flush memory fix: the accumulated per-file
/// descriptor must stay metadata-only. This exhaustive struct literal names EXACTLY the metadata
/// fields — re-introducing a `rows: Vec<DocRows>` (or any embedding payload) field would
/// break this compile, catching a regression back to the corpus-wide accumulation that held
/// multiple GB resident on a large repo.
#[test]
fn pending_doc_batch_is_metadata_only() {
    let batch = PendingDocBatch {
        rel_path: "docs/manual.pdf".to_string(),
        chunk_count: 3,
        embedding_dim: 768,
        emit_rows: true,
        embedded: true,
        embed_attempted: true,
        reused: false,
        degraded: false,
        text_fallback: false,
        over_chunk_cap: false,
        warnings: 0,
    };
    assert!(batch.emit_rows);
    assert_eq!(batch.chunk_count, 3);
}

/// Build a minimal document fixture: `chunk_count` chunks, each carrying an `embedding_dim`-long
/// vector (dim `0` leaves the chunks vectorless — the failed-embed shape).
fn doc_fixture(chunk_count: usize, embedding_dim: u16) -> crate::extract::doc::FileMapDoc {
    use crate::extract::doc::{DocChunk, FileMapDoc};
    let chunks = (0..chunk_count)
        .map(|i| DocChunk {
            byte_start: i as u32,
            byte_end: i as u32 + 1,
            text: format!("chunk {i}"),
            embedding: vec![0.0_f32; embedding_dim as usize],
            ..DocChunk::default()
        })
        .collect();
    FileMapDoc {
        config_digest: String::new(),
        linear_chunked: false,
        text_fallback: false,
        embed_failed: false,
        processing_warnings: Vec::new(),
        schema_ver: 0,
        mime_type: "application/pdf".to_string(),
        content: "body".to_string(),
        metadata: Vec::new(),
        detected_languages: Vec::new(),
        chunks,
        embedding_model: if embedding_dim > 0 {
            "balanced".to_string()
        } else {
            String::new()
        },
        embedding_dim,
        keywords: Vec::new(),
        entities: Vec::new(),
        summary: None,
        language_confidences: Vec::new(),
    }
}

/// GAP-2 regression (#44 follow-up): a fresh extraction that asked to embed but got zero vectors
/// back (an unembeddable body) is recorded as *attempted* — so the fast path can stop
/// re-extracting it every scan — while `embedded` stays false because no vectors exist. An
/// embedder that failed is not an attempt: the document owes its vectors. A successful embed sets
/// both; an embed-off pass sets neither attempt nor a false `embedded`.
#[test]
fn pending_from_doc_marks_a_failed_embed_as_attempted_not_embedded() {
    let cfg = DocumentsConfig::default();

    let failed = doc_fixture(3, 0);
    let batch = pending_from_doc(&failed, "docs/a.pdf", &cfg, true, false);
    assert!(!batch.embedded, "no vectors => not embedded");
    assert!(
        batch.embed_attempted,
        "a fresh embed-requested extraction counts as an attempt"
    );
    assert!(!batch.emit_rows, "a vectorless doc emits no LanceDB rows");

    let ok = doc_fixture(3, 768);
    let batch = pending_from_doc(&ok, "docs/a.pdf", &cfg, true, false);
    assert!(
        batch.embedded && batch.embed_attempted,
        "a successful embed sets both flags"
    );

    let off = pending_from_doc(&failed, "docs/a.pdf", &cfg, false, false);
    assert!(off.embedded, "embed off leaves the requirement trivially satisfied");
    assert!(!off.embed_attempted, "embed off ran no attempt");

    let reused = pending_from_doc(&ok, "docs/a.pdf", &cfg, true, true);
    assert!(
        !reused.embed_attempted,
        "a reused blob ran no fresh attempt (already embedded)"
    );

    let owed = FileMapDoc {
        embed_failed: true,
        processing_warnings: Vec::new(),
        ..doc_fixture(3, 0)
    };
    let batch = pending_from_doc(&owed, "docs/a.pdf", &cfg, true, false);
    assert!(
        !batch.embedded && !batch.embed_attempted,
        "a failed embedder leaves the vectors owed"
    );
}

/// A document xberg extracted only in part (it says so through `processing_warnings`) is indexed as
/// degraded and counted, where it used to pass as a complete extraction.
#[test]
fn a_document_with_processing_warnings_is_degraded_and_counted() {
    let cfg = DocumentsConfig::default();
    let clean = pending_from_doc(&doc_fixture(2, 0), "docs/a.html", &cfg, false, false);
    assert!(!clean.degraded);
    assert_eq!(clean.warnings, 0);

    let partial = FileMapDoc {
        mime_type: "text/html".to_string(),
        processing_warnings: vec!["html: DOM traversal reached the depth limit".to_string()],
        ..doc_fixture(2, 0)
    };
    let batch = pending_from_doc(&partial, "docs/a.html", &cfg, false, false);
    assert!(batch.degraded, "a partial extraction counts under docs_degraded");
    assert_eq!(batch.warnings, 1);
    assert!(!batch.text_fallback, "it is not a text/plain re-read");
}

/// GAP-2 regression (#44 follow-up): the fast-path predicate must treat an already-attempted doc
/// as settled so a deterministically-unembeddable file stops thrashing, while a legacy entry
/// (attempt flag absent, deserialized `false`) still heals exactly once, and a content-hash or
/// preset change re-opens the attempt.
#[test]
fn doc_entry_settled_backs_off_after_a_failed_embed_attempt() {
    use crate::store::DocEntry;
    let base = DocEntry {
        config_digest: String::new(),
        hash_hex: "h".to_string(),
        embedding_preset: "balanced".to_string(),
        size_bytes: 10,
        mtime: 0,
        embedded: false,
        embed_attempted: true,
    };
    assert!(
        doc_entry_settled(&base, "h", "balanced", true, "", false),
        "attempted-but-vectorless: settled, do not re-extract every scan"
    );

    let legacy = DocEntry {
        config_digest: String::new(),
        embed_attempted: false,
        ..base.clone()
    };
    assert!(
        !doc_entry_settled(&legacy, "h", "balanced", true, "", false),
        "a pre-field entry heals exactly once (attempt flag defaults false)"
    );

    assert!(
        !doc_entry_settled(&base, "h2", "balanced", true, "", false),
        "a content-hash change re-opens the attempt"
    );
    assert!(
        !doc_entry_settled(&base, "h", "multilingual", true, "", false),
        "a preset change re-opens the attempt"
    );
    assert!(
        doc_entry_settled(&legacy, "h", "balanced", false, "", false),
        "no embed requested this pass: settled regardless of the attempt flag"
    );
}

fn filters_for(documents: DocumentsConfig) -> Filters {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.documents = documents;
    Filters::build(&config, Vec::new(), crate::scanner_vectors::test_retrieval()).expect("build filters")
}

/// `doc_embed_requested` is the single gate both `extract_and_persist_doc` and the
/// `process_doc` unchanged fast path consult; this truth table is the contract that keeps the
/// two sides agreeing about "will this pass embed this rel" (a disagreement is the #44 loop).
#[test]
fn doc_embed_requested_truth_table() {
    let on = DocumentsConfig {
        embed: true,
        ..DocumentsConfig::default()
    };
    let on_filters = filters_for(on.clone());
    assert!(
        !doc_embed_requested("docs/a.pdf", &on, EmbedMode::Deferred, &on_filters),
        "Deferred pass never embeds"
    );
    assert!(
        doc_embed_requested("docs/a.pdf", &on, EmbedMode::Inline, &on_filters),
        "Inline + embed on must embed"
    );

    let off = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    assert!(
        !doc_embed_requested("docs/a.pdf", &off, EmbedMode::Inline, &filters_for(off.clone())),
        "Inline with embed off must not embed"
    );

    let excluded = DocumentsConfig {
        embed: true,
        embed_exclude: vec!["docs/**".to_string()],
        ..DocumentsConfig::default()
    };
    let excluded_filters = filters_for(excluded.clone());
    assert!(
        !doc_embed_requested("docs/a.pdf", &excluded, EmbedMode::Inline, &excluded_filters),
        "embed_exclude match must not embed"
    );
    assert!(
        doc_embed_requested("notes/a.pdf", &excluded, EmbedMode::Inline, &excluded_filters),
        "non-excluded path still embeds"
    );

    let included = DocumentsConfig {
        embed: true,
        embed_include: vec!["docs/**".to_string()],
        embed_exclude: vec!["docs/private/**".to_string()],
        ..DocumentsConfig::default()
    };
    let included_filters = filters_for(included.clone());
    assert!(doc_embed_requested(
        "docs/a.pdf",
        &included,
        EmbedMode::Inline,
        &included_filters
    ));
    assert!(
        !doc_embed_requested("notes/a.pdf", &included, EmbedMode::Inline, &included_filters),
        "outside embed_include must not embed"
    );
    assert!(
        !doc_embed_requested("docs/private/a.pdf", &included, EmbedMode::Inline, &included_filters),
        "embed_exclude beats embed_include"
    );
}

/// A changed extraction digest or a changed embed policy must defeat the unchanged fast path; a
/// legacy entry (empty digest) is re-checked once so its blob can be stamped.
#[test]
fn doc_entry_settled_requires_current_digest_and_honours_reflush() {
    use crate::store::DocEntry;
    let entry = DocEntry {
        config_digest: "d1".to_string(),
        hash_hex: "h".to_string(),
        embedding_preset: "balanced".to_string(),
        size_bytes: 10,
        mtime: 0,
        embedded: true,
        embed_attempted: true,
    };
    assert!(doc_entry_settled(&entry, "h", "balanced", true, "d1", false));
    assert!(
        !doc_entry_settled(&entry, "h", "balanced", true, "d2", false),
        "digest change re-processes"
    );
    assert!(
        !doc_entry_settled(&entry, "h", "balanced", false, "d2", false),
        "digest change re-processes even when nothing is embedded"
    );
    let legacy = DocEntry {
        config_digest: String::new(),
        ..entry.clone()
    };
    assert!(
        !doc_entry_settled(&legacy, "h", "balanced", true, "d1", false),
        "legacy entry is re-checked once"
    );
    assert!(
        !doc_entry_settled(&entry, "h", "balanced", true, "d1", true),
        "policy change re-flushes docs that want vectors"
    );
    assert!(
        doc_entry_settled(&entry, "h", "balanced", false, "d1", true),
        "policy change leaves docs that no longer want vectors alone"
    );
}

#[test]
fn cached_doc_is_reusable_rejects_a_foreign_digest_but_adopts_a_legacy_blob() {
    let mut doc = doc_fixture(2, 768);
    let cfg = DocumentsConfig::default();
    assert!(
        cached_doc_is_reusable(&doc, &cfg, false, "cur"),
        "legacy blob adoptable"
    );
    doc.config_digest = "cur".to_string();
    assert!(cached_doc_is_reusable(&doc, &cfg, false, "cur"));
    assert!(
        !cached_doc_is_reusable(&doc, &cfg, false, "other"),
        "blob built under different chunk settings is stale"
    );
}

#[test]
fn extension_denylist_accepts_leading_dot_and_any_case() {
    let cfg = DocumentsConfig {
        extension_denylist: vec![".PDF".to_string(), "Docx".to_string()],
        ..DocumentsConfig::default()
    };
    assert!(is_denied_binary_or_archive(
        Path::new("a/b.pdf"),
        "application/pdf",
        &cfg
    ));
    assert!(is_denied_binary_or_archive(
        Path::new("a/b.DOCX"),
        "application/msword",
        &cfg
    ));
    assert!(!is_denied_binary_or_archive(Path::new("a/b.md"), "text/markdown", &cfg));
}

#[test]
fn preset_dim_for_unknown_errors() {
    let err = preset_dim("does-not-exist").expect_err("unknown preset");
    let msg = err.to_string();
    assert!(
        msg.contains("does-not-exist"),
        "error should name the preset; got: {msg}"
    );
}

#[test]
fn archives_stay_denied_whatever_extract_archives_says() {
    for extract_archives in [false, true] {
        let cfg = DocumentsConfig {
            extract_archives,
            ..DocumentsConfig::default()
        };
        assert!(
            is_denied_binary_or_archive(Path::new("bundle.zip"), "application/zip", &cfg),
            "archive extraction is not compiled in (extract_archives = {extract_archives})"
        );
        assert!(
            is_denied_binary_or_archive(Path::new("bundle.tgz"), "application/gzip", &cfg),
            "archive extraction is not compiled in (extract_archives = {extract_archives})"
        );
        assert!(is_denied_binary_or_archive(
            Path::new("libfoo.so"),
            "application/x-sharedlib",
            &cfg
        ));
    }
}

#[test]
fn matches_mime_exact_and_prefix() {
    assert!(matches_mime("application/pdf", "application/pdf"));
    assert!(matches_mime("image/", "image/png"));
    assert!(matches_mime("image/", "image/jpeg"));
    assert!(!matches_mime("image/", "video/mp4"));
    assert!(!matches_mime("application/pdf", "application/json"));
    assert!(!matches_mime("image/", "imageprocessing/x"));
}

#[test]
fn doc_config_from_propagates_language_settings() {
    use crate::config::DocLanguageConfig;
    let cfg = DocumentsConfig {
        language: DocLanguageConfig {
            auto_detect: true,
            min_confidence: 0.5,
            detect_multiple: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let doc_cfg = doc_config_from(&cfg, &ResourcesConfig::default(), cfg.embed);
    assert!(doc_cfg.language.auto_detect);
    assert_eq!(doc_cfg.language.min_confidence, 0.5);
    assert!(doc_cfg.language.detect_multiple);
}

#[test]
fn doc_config_from_propagates_extraction_limits() {
    let cfg = DocumentsConfig {
        max_pages: 37,
        extraction_timeout_secs: 42,
        ..Default::default()
    };
    let doc_cfg = doc_config_from(&cfg, &ResourcesConfig::default(), cfg.embed);
    assert_eq!(doc_cfg.max_pages, 37);
    assert_eq!(doc_cfg.extraction_timeout_secs, 42);
}

#[test]
fn doc_config_from_propagates_summarization() {
    use crate::config::{SummarizationConfig, SummarizationStrategy};
    let cfg = DocumentsConfig {
        summarization: SummarizationConfig {
            enabled: true,
            strategy: SummarizationStrategy::Abstractive,
            max_tokens: Some(150),
        },
        ..Default::default()
    };
    let doc_cfg = doc_config_from(&cfg, &ResourcesConfig::default(), cfg.embed);
    assert!(doc_cfg.summarization.enabled);
    assert_eq!(doc_cfg.summarization.max_tokens, Some(150));
}

#[test]
fn should_extract_document_respects_disabled_flag() {
    let cfg = DocumentsConfig {
        enabled: false,
        ..Default::default()
    };
    let out = should_extract_document(Path::new("dummy.pdf"), &cfg);
    assert!(out.is_none());
}

#[test]
fn should_extract_document_rejects_archives_and_binaries() {
    let cfg = DocumentsConfig::default();
    for path in [
        "vendor/lib.zip",
        "target/app.jar",
        "dist/bundle.tar.gz",
        "build/libfoo.so",
        "pkg/module.wasm",
        "out/Main.class",
        "wheels/pkg-1.0.whl",
        "bin/tool.exe",
        "obj/thing.o",
    ] {
        assert!(
            should_extract_document(Path::new(path), &cfg).is_none(),
            "archive/binary must be denied: {path}"
        );
    }
}

#[test]
fn should_extract_document_allows_real_documents() {
    let cfg = DocumentsConfig::default();
    for path in ["docs/manual.pdf", "notes/readme.txt", "report.csv"] {
        assert!(
            should_extract_document(Path::new(path), &cfg).is_some(),
            "extractable document must pass: {path}"
        );
    }
}

#[test]
fn should_extract_document_honors_extension_denylist_override() {
    let cfg = DocumentsConfig {
        extension_denylist: vec!["pdf".to_string()],
        ..Default::default()
    };
    assert!(should_extract_document(Path::new("docs/manual.pdf"), &cfg).is_none());
    assert!(should_extract_document(Path::new("vendor/lib.zip"), &cfg).is_none());
}

#[test]
fn audio_and_video_are_denied() {
    let cfg = DocumentsConfig::default();
    assert!(should_extract_document(Path::new("clips/audio.mp3"), &cfg).is_none());
    assert!(should_extract_document(Path::new("clips/movie.mp4"), &cfg).is_none());
}

#[cfg(feature = "documents-ocr")]
#[test]
fn images_pass_only_when_ocr_is_enabled_in_an_ocr_build() {
    let mut cfg = DocumentsConfig::default();
    assert!(
        should_extract_document(Path::new("assets/photo.png"), &cfg).is_none(),
        "OCR is off by default, so a raster image has no text to index"
    );
    cfg.ocr.enabled = true;
    assert!(should_extract_document(Path::new("assets/photo.png"), &cfg).is_some());
}

#[cfg(not(feature = "documents-ocr"))]
#[test]
fn images_are_denied_without_the_ocr_tier_but_svg_is_text() {
    let cfg = DocumentsConfig::default();
    for path in ["assets/photo.png", "assets/photo.jpg", "scans/page.tiff", "a/b.webp"] {
        assert!(
            should_extract_document(Path::new(path), &cfg).is_none(),
            "an image has no text without OCR: {path}"
        );
    }
    assert_eq!(
        should_extract_document(Path::new("assets/diagram.svg"), &cfg).as_deref(),
        Some("image/svg+xml")
    );
    let allowlisted = DocumentsConfig {
        mime_allowlist: vec!["image/".to_string()],
        ..DocumentsConfig::default()
    };
    assert!(
        should_extract_document(Path::new("assets/photo.png"), &allowlisted).is_none(),
        "the allowlist cannot route an image to an extractor that is not compiled in"
    );
}

/// The post-extraction check compares against what `read_working_tree` reported, so the two must
/// agree on an untouched file and disagree once it is rewritten.
#[test]
fn file_stamp_matches_the_read_until_the_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let abs = dir.path().join("notes.md");
    std::fs::write(&abs, b"# Notes\n").unwrap();
    let (_, size, mtime) = crate::scanner_file::read_working_tree(dir.path(), "notes.md", 1 << 20, false).unwrap();
    assert_eq!(file_stamp(&abs), Some((size, mtime)));
    std::fs::write(&abs, b"# Notes, edited\n").unwrap();
    assert_ne!(file_stamp(&abs), Some((size, mtime)));
    assert_eq!(file_stamp(&dir.path().join("gone.md")), None);
}

/// A document over the chunk cap is never embedded: it counts as attempted, so the unchanged fast
/// path settles it, and its blob is reusable without vectors, so a rename does not extract it again.
#[test]
fn a_document_over_the_chunk_cap_is_settled_without_vectors() {
    let cfg = DocumentsConfig {
        max_chunks_per_document: 2,
        ..DocumentsConfig::default()
    };
    let over = doc_fixture(3, 0);
    for reused in [false, true] {
        let batch = pending_from_doc(&over, "docs/big.pdf", &cfg, true, reused);
        assert!(batch.over_chunk_cap);
        assert!(batch.embed_attempted, "reused={reused}: nothing is owed");
        assert!(!batch.embedded && !batch.emit_rows);
    }
    assert!(cached_doc_is_reusable(&over, &cfg, true, ""));
    assert!(!pending_from_doc(&doc_fixture(2, 0), "docs/a.pdf", &cfg, true, false).over_chunk_cap);
}

/// A file that changed under its own extraction, or a blob that could not be stored, is not a verdict
/// on the document: it is deferred so the next scan extracts it again instead of tombstoning it.
#[test]
fn a_file_changed_during_extraction_is_deferred_not_failed() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("notes.md");
    std::fs::write(&file, b"# Notes\n\nPhotosynthesis turns light into sugar.\n").expect("write");
    let store = Store::open(dir.path(), crate::store::VIEW_WORKING).expect("open");
    let documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = filters_for(documents.clone());
    let stale_stamp = (0, 0);
    let error = extract_and_persist_doc(
        &store,
        "notes.md",
        &file,
        &hashing::hash_bytes(b"other"),
        stale_stamp,
        "text/markdown",
        &documents,
        &ResourcesConfig::default(),
        &filters,
        EmbedMode::Inline,
    )
    .expect_err("the stamp no longer matches the file");
    assert!(
        matches!(error.downcast_ref::<ExtractError>(), Some(ExtractError::DocDeferred(_))),
        "{error:#}"
    );
}

/// Every type the unstacked table reports is the one the xberg detector reports.
#[test]
fn every_unstacked_type_is_the_one_the_xberg_detector_reports() {
    for (extension, mime) in crate::scanner_docs_admission::UNSTACKED_MIME {
        let name = format!("sample.{extension}");
        assert_eq!(
            detect_document_mime(Path::new(&name)).as_deref(),
            Some(*mime),
            "{name}: the table and the xberg detector disagree"
        );
    }
}
