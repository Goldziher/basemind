//! Round trips of every message, and the encoding rules the protocol promises.

use super::*;

use crate::sidecar::MAX_PAYLOAD;

fn facts() -> WireFileFacts {
    WireFileFacts {
        language: "python".to_string(),
        precise: true,
        dialect: String::new(),
        supersedes: Some(WireEngine::Stackgraph),
        engine_tag: Some("resolver-python@0.36.0+c4f1e9a07b2d3c815".to_string()),
        degraded: None,
        intra: vec![WireResolvedEdge {
            use_start: 10,
            use_end: 14,
            def_start: 0,
            def_end: 6,
        }],
        imports: vec![WireImportEdge {
            local: "mod".to_string(),
            specifier: "pkg.mod".to_string(),
            imported: None,
            is_type: false,
            local_start: 7,
            module_only: false,
        }],
        exports: vec![WireExportEdge {
            name: "target".to_string(),
            name_start: 0,
        }],
        reexports: vec![WireReexportEdge {
            specifier: "./impl".to_string(),
            specifier_start: 20,
            named: Some(WireNamedReexport {
                exported: "a".to_string(),
                imported: "b".to_string(),
            }),
            is_type: false,
        }],
    }
}

#[test]
fn the_digests_match_the_resolver_io_forms() {
    assert_eq!(hex(&content_digest(b"x")), "3ae7d805f6789a6402acb70ad4096a85");
    assert_eq!(hex(&link_digest("pkg/mod.py")), "21b3d28d3e7f01dc04fef2878f1c16b8");
    // "a" + [is_dir=1, 0] + "b" + [is_dir=0, 0], in sorted order.
    let listing = listing_digest(&[("b".to_string(), false), ("a".to_string(), true)]);
    assert_eq!(hex(&listing), "319945bac0cb77987bd8f7b9f1cba880");

    // Order does not matter; the directory flag does.
    assert_eq!(
        listing,
        listing_digest(&[("a".to_string(), true), ("b".to_string(), false)])
    );
    assert_ne!(
        listing,
        listing_digest(&[("a".to_string(), false), ("b".to_string(), false)])
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn the_protocol_version_is_eleven() {
    // 11 adds NER and token counting, the rest of the retrieval stack a `semantic` helper answers
    // (#854). The host refuses any other version before a call.
    assert_eq!(PROTOCOL_VERSION, 11);
}

/// An embedding batch round trips with its texts, and its answer with the model, the dimension and
/// one vector per text in request order.
#[test]
fn an_embedding_batch_and_its_answer_round_trip() {
    let batch = EmbedBatch {
        config_id: 4,
        engine: "xberg".to_string(),
        model: "fast".to_string(),
        texts: vec!["the first text".to_string(), "the second".to_string()],
    };
    let encoded = encode_request(&Request::Embed(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Embed(batch));

    let answer = EmbedBatchResult {
        model: "fast".to_string(),
        dimensions: 384,
        vectors: vec![vec![0.5, -0.25, 0.125], vec![1.0, 0.0, -1.0]],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Embedded(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Embedded(answer));
}

/// A rerank batch and its answer round trip: the query, the documents and the top hint out, the
/// scored hits in best-first order back.
#[test]
fn a_rerank_batch_and_its_answer_round_trip() {
    let batch = RerankBatch {
        config_id: 4,
        engine: "xberg".to_string(),
        model: "balanced".to_string(),
        query: "retry a failed upload".to_string(),
        documents: vec!["the first passage".to_string(), "the second".to_string()],
        top: 2,
    };
    let encoded = encode_request(&Request::Rerank(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Rerank(batch));

    let answer = RerankResult {
        model: "balanced".to_string(),
        hits: vec![
            RerankHit { index: 1, score: 0.875 },
            RerankHit { index: 0, score: 0.125 },
        ],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Reranked(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Reranked(answer));
}

/// A NER batch round trips: the text and settings out, the located entities back.
#[test]
fn a_ner_batch_and_its_answer_round_trip() {
    let batch = NerBatch {
        config_id: 4,
        engine: "xberg".to_string(),
        model: Some("gliner".to_string()),
        categories: vec!["person".to_string()],
        custom_labels: vec!["Vessel".to_string()],
        text: "Ada Lovelace works at Acme".to_string(),
    };
    let encoded = encode_request(&Request::Ner(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Ner(batch));

    let answer = NerResult {
        model: Some("gliner".to_string()),
        entities: vec![NerEntity {
            text: "Ada Lovelace".to_string(),
            category: "person".to_string(),
            start: 0,
            end: 12,
            confidence: Some(0.75),
        }],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Nered(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Nered(answer));
}

/// A tokenizer batch and its per-text counts round trip.
#[test]
fn a_tokenize_batch_and_its_answer_round_trip() {
    let batch = TokenizeBatch {
        config_id: 4,
        engine: "xberg".to_string(),
        texts: vec!["Hello, world!".to_string(), String::new()],
    };
    let encoded = encode_request(&Request::Tokenize(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Tokenize(batch));

    let answer = TokenizeResult {
        counts: vec![4, 0],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Tokenized(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Tokenized(answer));
}

/// An empty batch is well formed, and so is the empty answer it earns: nothing to embed is not an
/// error.
#[test]
fn an_empty_embedding_batch_round_trips() {
    let batch = EmbedBatch {
        config_id: 0,
        engine: "xberg".to_string(),
        model: "fast".to_string(),
        texts: Vec::new(),
    };
    let encoded = encode_request(&Request::Embed(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Embed(batch));
    let answer = EmbedBatchResult {
        model: "fast".to_string(),
        dimensions: 384,
        vectors: Vec::new(),
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Embedded(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Embedded(answer));
}

/// A vector of a real model's width survives the encoding with every bit intact: the host writes
/// these into its vector store, so an encoding that rounded them would corrupt the index.
#[test]
fn a_wide_vector_keeps_every_bit() {
    let vector: Vec<f32> = (0..3072).map(|index| index as f32 / 3072.0 - 0.5).collect();
    let answer = EmbedBatchResult {
        model: "qwen3-embedding-0.6b".to_string(),
        dimensions: 3072,
        vectors: vec![vector.clone()],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Embedded(answer)).expect("encode");
    let Response::Embedded(decoded) = decode_response(&encoded).expect("decode") else {
        panic!("an embedding answer");
    };
    assert_eq!(decoded.dimensions, 3072);
    let bits = |values: &[f32]| values.iter().map(|value| value.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&decoded.vectors[0]), bits(&vector));
}

/// A document batch round trips with each outcome its answer can carry: extracted text with its
/// counts, a declined file and a failed one.
#[test]
fn a_document_batch_and_its_answer_round_trip() {
    let batch = ExtractBatch {
        config_id: 3,
        engine: "xberg".to_string(),
        files: vec![
            BatchFile {
                path: "docs/guide.md".to_string(),
                language: "text/markdown".to_string(),
                digest: "0123456789abcdef".to_string(),
                start: 0,
                len: 24,
            },
            BatchFile {
                path: "docs/photo.png".to_string(),
                language: "image/png".to_string(),
                digest: "fedcba9876543210".to_string(),
                start: 24,
                len: 8,
            },
        ],
    };
    let encoded = encode_request(&Request::Extract(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Extract(batch));

    let answer = ExtractBatchResult {
        items: vec![
            ExtractOutcome::Extracted(ExtractedDocument {
                text: "# Guide\n\nInstall it.\n".to_string(),
                chunks: vec![ExtractedChunk {
                    text: "# Guide".to_string(),
                    source: Some("heading".to_string()),
                    byte_start: 0,
                    byte_end: 7,
                    line_start: Some(1),
                    line_end: Some(1),
                    section: Vec::new(),
                    page_start: None,
                    page_end: None,
                }],
                keywords: Vec::new(),
                entities: Vec::new(),
                summary: None,
                detected_languages: vec!["eng".to_string()],
                languages: Vec::new(),
                pages: 0,
                ocr_pages: 0,
                warnings: vec!["html: nested past the depth limit".to_string()],
            }),
            ExtractOutcome::Declined("images are not covered".to_string()),
            ExtractOutcome::Failed("the notebook does not parse".to_string()),
        ],
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Extracted(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Extracted(answer));
}

/// The counts and warnings are optional on the wire, so a component that has neither still answers
/// a well-formed outcome.
#[test]
fn an_extracted_outcome_with_only_its_text_decodes() {
    let value = serde_json::json!({
        "extracted": {
            "items": [{ "extracted": { "text": "hi" } }],
            "reads": []
        }
    });
    let bytes = rmp_serde::to_vec_named(&value).expect("encode");
    let Response::Extracted(answer) = decode_response(&bytes).expect("decode") else {
        panic!("an extraction answer");
    };
    assert_eq!(
        answer.items,
        vec![ExtractOutcome::Extracted(ExtractedDocument {
            text: "hi".to_string(),
            chunks: Vec::new(),
            keywords: Vec::new(),
            entities: Vec::new(),
            summary: None,
            detected_languages: Vec::new(),
            languages: Vec::new(),
            pages: 0,
            ocr_pages: 0,
            warnings: Vec::new(),
        })]
    );
}

/// A module batch round trips, defaults included, and one unanswered lookup stays `None`.
#[test]
fn a_module_batch_and_its_answer_round_trip() {
    let batch = ModuleBatch {
        config_id: 7,
        engine: "ty".to_string(),
        lookups: vec![
            ModuleItem {
                importer: "pkg/app.py".to_string(),
                specifier: "pkg.mod".to_string(),
                imported: Some("mod".to_string()),
                submodule: false,
                package: None,
            },
            ModuleItem {
                importer: "pkg/app.py".to_string(),
                specifier: ".".to_string(),
                imported: Some("views".to_string()),
                submodule: true,
                package: Some("pkg/__init__.py".to_string()),
            },
            ModuleItem {
                importer: "pkg/app.py".to_string(),
                specifier: "missing".to_string(),
                imported: None,
                submodule: false,
                package: None,
            },
        ],
    };
    let encoded = encode_request(&Request::ResolveModule(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::ResolveModule(batch));

    let answer = ModuleBatchResult {
        targets: vec![Some("pkg/mod.py".to_string()), Some("pkg/views.py".to_string()), None],
        reads: vec!["pkg".to_string(), "pkg/views.py".to_string()],
    };
    let encoded = encode_response(&Response::Modules(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Modules(answer));
}

/// Every optional field of a module item may be absent from the wire, so a host that records
/// neither `imported` nor `package` still asks a well-formed question.
#[test]
fn a_module_item_with_only_its_required_fields_decodes() {
    let value = serde_json::json!({
        "resolve_module": {
            "engine": "ty",
            "lookups": [{ "importer": "a.py", "specifier": "b" }]
        }
    });
    let bytes = rmp_serde::to_vec_named(&value).expect("encode");
    let Request::ResolveModule(batch) = decode_request(&bytes).expect("decode") else {
        panic!("a module batch");
    };
    assert_eq!(batch.config_id, 0);
    assert_eq!(batch.lookups[0].imported, None);
    assert!(!batch.lookups[0].submodule);
    assert_eq!(batch.lookups[0].package, None);
}

/// The corpus travels once as the paths of the indexed Python sources.
#[test]
fn an_index_round_trips_its_files() {
    let index = ModuleIndex {
        files: vec!["app.py".to_string(), "pkg/__init__.py".to_string()],
    };
    let encoded = encode_request(&Request::Index(index.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::Index(index));
    let encoded = encode_response(&Response::Indexed).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Indexed);
}

/// An empty batch and an empty answer are both valid: a stitch with nothing to ask sends neither
/// work nor probes.
#[test]
fn an_empty_module_batch_round_trips() {
    let batch = ModuleBatch {
        config_id: 0,
        engine: "ty".to_string(),
        lookups: Vec::new(),
    };
    let encoded = encode_request(&Request::ResolveModule(batch.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::ResolveModule(batch));
    let answer = ModuleBatchResult {
        targets: Vec::new(),
        reads: Vec::new(),
    };
    let encoded = encode_response(&Response::Modules(answer.clone())).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), Response::Modules(answer));
}

#[test]
fn a_configure_request_round_trips() {
    let request = Request::Configure(Configure {
        config_id: 7,
        fingerprint: "blake3:abc".to_string(),
        toml: "[code_intel]\nprecise_resolution = true\n".to_string(),
    });
    let encoded = encode_request(&request).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), request);
}

#[test]
fn a_resolve_batch_round_trips() {
    let request = Request::Resolve(ResolveBatch {
        config_id: 1,
        engine: "ty".to_string(),
        threads: 4,
        files: vec![BatchFile {
            path: "pkg/mod.py".to_string(),
            language: "python".to_string(),
            digest: "0123456789abcdef".to_string(),
            start: 0,
            len: 42,
        }],
    });
    let encoded = encode_request(&request).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), request);
}

#[test]
fn a_resolve_result_round_trips_with_each_outcome() {
    let response = Response::Resolved(ResolveBatchResult {
        items: vec![
            FileOutcome::Facts(Box::new(facts())),
            FileOutcome::Declined("no ruleset".to_string()),
            FileOutcome::Failed("timeout".to_string()),
        ],
        reads: vec![ProbeRecord {
            path: "typeshed/stdlib/builtins.pyi".to_string(),
            absolute: false,
            class: ProbeClass::File,
            seen: ProbeSeen::Hashed,
            digest: Some(vec![1; 16]),
        }],
    });
    let encoded = encode_response(&response).expect("encode");
    assert_eq!(decode_response(&encoded).expect("decode"), response);
}

#[test]
fn shutdown_round_trips_both_ways() {
    let request = encode_request(&Request::Shutdown).expect("encode");
    assert_eq!(decode_request(&request).expect("decode"), Request::Shutdown);
    let response = encode_response(&Response::ShuttingDown).expect("encode");
    assert_eq!(decode_response(&response).expect("decode"), Response::ShuttingDown);
}

#[test]
fn trailing_bytes_are_refused() {
    let mut encoded = encode_request(&Request::Shutdown).expect("encode");
    encoded.push(0);
    assert!(matches!(
        decode_request(&encoded),
        Err(ProtocolError::TrailingBytes { extra: 1 })
    ));
}

/// The wire is the named map the committed schema describes, so a non-Rust implementer writes
/// what the schema says, and a field added later is compatible.
#[test]
fn messages_are_named_maps() {
    let encoded = encode_request(&Request::Configure(Configure {
        config_id: 1,
        fingerprint: "f".to_string(),
        toml: String::new(),
    }))
    .expect("encode");
    let value: serde_json::Value = rmp_serde::from_slice(&encoded).expect("a map");
    let configure = value
        .get("configure")
        .and_then(serde_json::Value::as_object)
        .expect("the variant name and its named fields");
    assert!(configure.contains_key("config_id"), "{value}");
    assert!(configure.contains_key("fingerprint"), "{value}");

    // A map with the fields in another order decodes: names, not positions, carry the meaning.
    let reordered = serde_json::json!({
        "configure": {"toml": "", "fingerprint": "f", "config_id": 1}
    });
    let bytes = rmp_serde::to_vec_named(&reordered).expect("encode a map");
    assert!(matches!(decode_request(&bytes), Ok(Request::Configure(_))));
}

#[test]
fn a_truncated_message_is_refused() {
    let encoded = encode_request(&Request::Shutdown).expect("encode");
    assert!(decode_request(&encoded[..encoded.len() - 1]).is_err());
}

/// `describe` is a map, so a later release adds a field and an older host still reads it.
#[test]
fn describe_keeps_named_fields_and_ignores_an_unknown_one() {
    let mut value = serde_json::json!({
        "component": "resolver-python",
        "version": "0.36.0+c4f1e9a07b2d3c815",
        "input_hash": "blake3:9c2e",
        "protocol": PROTOCOL_VERSION,
        "capabilities": [{
            "capability": "resolve.file",
            "languages": ["python"],
            "engine": "ty",
            "engine_version": "0.0.23"
        }],
        "future": true
    });
    let bytes = rmp_serde::to_vec_named(&value).expect("encode a map");
    let describe = decode_describe(&bytes).expect("an unknown field is ignored");
    assert_eq!(describe.component, "resolver-python");
    assert_eq!(describe.capabilities[0].engine, "ty");

    // And the encoding this crate produces is that same named map.
    let encoded = encode_describe(&describe).expect("encode describe");
    let decoded: serde_json::Value = rmp_serde::from_slice(&encoded).expect("a map, not an array");
    value.as_object_mut().expect("object").remove("future");
    assert_eq!(decoded, value);
}

fn batch_file(start: u32, len: u32) -> BatchFile {
    BatchFile {
        path: "a.py".to_string(),
        language: "python".to_string(),
        digest: String::new(),
        start,
        len,
    }
}

#[test]
fn a_batch_file_range_must_lie_inside_the_body() {
    assert_eq!(batch_file(2, 3).body_range(5), Some(2..5));
    assert_eq!(batch_file(5, 0).body_range(5), Some(5..5));
    assert_eq!(batch_file(2, 4).body_range(5), None);
    assert_eq!(batch_file(6, 0).body_range(5), None);
    assert_eq!(
        batch_file(u32::MAX, u32::MAX).body_range(usize::MAX),
        Some(u32::MAX as usize..2 * u32::MAX as usize)
    );
    assert_eq!(batch_file(u32::MAX, u32::MAX).body_range(5), None);
}

fn probe(seen: ProbeSeen, digest: Option<Vec<u8>>) -> ProbeRecord {
    ProbeRecord {
        path: "x".to_string(),
        absolute: false,
        class: ProbeClass::File,
        seen,
        digest,
    }
}

#[test]
fn only_a_hashed_probe_with_a_16_byte_digest_yields_one() {
    assert_eq!(
        probe(ProbeSeen::Hashed, Some(vec![7; 16])).hashed_digest(),
        Some([7; 16])
    );
    assert_eq!(probe(ProbeSeen::Hashed, Some(vec![7; 15])).hashed_digest(), None);
    assert_eq!(probe(ProbeSeen::Hashed, Some(vec![7; 17])).hashed_digest(), None);
    assert_eq!(probe(ProbeSeen::Hashed, None).hashed_digest(), None);
    assert_eq!(probe(ProbeSeen::Present, Some(vec![7; 16])).hashed_digest(), None);
}

/// A code-chunk dataset, as the core names it today: the per-model directory under the group's
/// `code-lance/`, with its recorded model and dimension.
fn code_store(dim: u16) -> VectorStoreRef {
    VectorStoreRef {
        store: VectorStore::Code,
        dir: "/data/basemind/cache/groups/g1/code-lance/fast-384-1a2b3c4d".to_string(),
        model: "fast".to_string(),
        dim,
    }
}

/// One code-chunk row with every field its store records.
fn code_row(id: &str, content: &str) -> VectorRow {
    VectorRow {
        id: id.to_string(),
        parent: Some(content.to_string()),
        path: Some("crates/core/src/lib.rs".to_string()),
        span: VectorSpan {
            byte_start: 10,
            byte_end: 24,
            line_start: Some(2),
            line_end: Some(3),
        },
        text: "fn target() {}".to_string(),
        metadata: VectorMetadata {
            symbol: Some("target".to_string()),
            kind: Some("function".to_string()),
            lang: Some("rust".to_string()),
            ..VectorMetadata::default()
        },
    }
}

/// A vector upsert round trips with every header field, and its body decodes to exactly the
/// vectors it encoded, one per row in order.
#[test]
fn a_vector_upsert_and_its_answer_round_trip() {
    let batch = VectorUpsert {
        store: code_store(4),
        rows: vec![code_row("c1", "h1"), code_row("c2", "h2")],
    };
    let encoded = encode_request(&Request::VectorUpsert(batch.clone())).expect("encode");
    assert_eq!(
        decode_request(&encoded).expect("decode"),
        Request::VectorUpsert(batch.clone())
    );

    let vectors = vec![vec![0.5, -0.25, 0.125, 1.0], vec![0.0, 0.0, 0.0, -1.0]];
    let body = encode_vectors(&vectors);
    assert_eq!(batch.body_len().expect("a body length"), body.len());
    assert_eq!(batch.vectors(&body).expect("the vectors"), vectors);

    let answer = VectorUpsertResult { rows: 2 };
    let encoded = encode_response(&Response::VectorUpserted(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorUpserted(answer)
    );
}

/// A search round trips with its limit and current-view filter, and its one query vector decodes
/// from the body.
#[test]
fn a_vector_search_and_its_answer_round_trip() {
    let search = VectorSearch {
        store: code_store(4),
        limit: 20,
        filter: VectorFilter {
            parents: Some(vec!["h1".to_string(), "h2".to_string()]),
            ..VectorFilter::default()
        },
    };
    let encoded = encode_request(&Request::VectorSearch(search.clone())).expect("encode");
    assert_eq!(
        decode_request(&encoded).expect("decode"),
        Request::VectorSearch(search.clone())
    );

    let query = vec![0.25, -0.5, 0.75, 1.0];
    let body = encode_vectors(std::slice::from_ref(&query));
    assert_eq!(search.query(&body).expect("the query vector"), query);

    let answer = VectorSearchResult {
        hits: vec![VectorHit {
            id: "c1".to_string(),
            parent: Some("h1".to_string()),
            path: Some("crates/core/src/lib.rs".to_string()),
            span: VectorSpan {
                byte_start: 10,
                byte_end: 24,
                line_start: Some(2),
                line_end: Some(3),
            },
            text: None,
            metadata: VectorMetadata {
                symbol: Some("target".to_string()),
                kind: Some("function".to_string()),
                lang: Some("rust".to_string()),
                ..VectorMetadata::default()
            },
            distance: Some(0.5),
        }],
    };
    let encoded = encode_response(&Response::VectorSearched(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorSearched(answer)
    );
}

/// A delete round trips its keys and its memory identity filter, and its answer round trips the
/// count.
#[test]
fn a_vector_delete_and_its_answer_round_trip() {
    let delete = VectorDelete {
        store: VectorStoreRef {
            store: VectorStore::Memory,
            dir: "/data/basemind/cache/groups/g1/code-lance/fast-384-1a2b3c4d".to_string(),
            model: "fast".to_string(),
            dim: 384,
        },
        keys: vec!["group\u{1}individual\u{1}agent-1\u{1}note".to_string()],
        filter: VectorFilter {
            scope: Some("g1".to_string()),
            visibility: Some("individual".to_string()),
            owner: Some("agent-1".to_string()),
            ..VectorFilter::default()
        },
    };
    let encoded = encode_request(&Request::VectorDelete(delete.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::VectorDelete(delete));

    let answer = VectorDeleteResult { deleted: 1 };
    let encoded = encode_response(&Response::VectorDeleted(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorDeleted(answer)
    );
}

/// A stats question round trips its dataset, and its answer the recorded dimension, model, row
/// count and store version.
#[test]
fn a_vector_stats_and_its_answer_round_trip() {
    let stats = VectorStats { store: code_store(384) };
    let encoded = encode_request(&Request::VectorStats(stats.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::VectorStats(stats));

    let answer = VectorStatsResult {
        dim: 384,
        model: "fast".to_string(),
        rows: 42,
        store_version: 1001,
    };
    let encoded = encode_response(&Response::VectorStated(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorStated(answer)
    );
}

/// A present question round trips its keys, and its answer the subset that has a row — in request
/// order, which is what a caller zips against.
#[test]
fn a_vector_present_and_its_answer_round_trip() {
    let present = VectorPresent {
        store: code_store(384),
        keys: vec!["h2".to_string(), "h1".to_string(), "h-absent".to_string()],
    };
    let encoded = encode_request(&Request::VectorPresent(present.clone())).expect("encode");
    assert_eq!(
        decode_request(&encoded).expect("decode"),
        Request::VectorPresent(present)
    );

    let answer = VectorPresented {
        present: vec!["h2".to_string(), "h1".to_string()],
    };
    let encoded = encode_response(&Response::VectorPresented(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorPresented(answer)
    );
}

/// A stamps question round trips its keys, and its answer one `(id, updated_at)` per row that has
/// one: a key with no row is absent from the list rather than stamped 0.
#[test]
fn a_vector_stamps_and_its_answer_round_trip() {
    let identity = "g1\u{1}group\u{1}\u{1}note".to_string();
    let stamps = VectorStamps {
        store: VectorStoreRef {
            store: VectorStore::Memory,
            dir: "/data/basemind/cache/groups/g1/code-lance/fast-384-1a2b3c4d".to_string(),
            model: "fast".to_string(),
            dim: 384,
        },
        keys: vec![identity.clone(), "g1\u{1}group\u{1}\u{1}gone".to_string()],
    };
    let encoded = encode_request(&Request::VectorStamps(stamps.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::VectorStamps(stamps));

    let answer = VectorStamped {
        stamps: vec![VectorStamp {
            id: identity,
            updated_at: 1_763_000_000_000_000,
        }],
    };
    let encoded = encode_response(&Response::VectorStamped(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorStamped(answer)
    );
}

/// A clear round trips the filter it removes by, and its answer the count the store reported.
#[test]
fn a_vector_clear_and_its_answer_round_trip() {
    let clear = VectorClear {
        store: VectorStoreRef {
            store: VectorStore::Memory,
            dir: "/data/basemind/cache/groups/g1/code-lance/fast-384-1a2b3c4d".to_string(),
            model: "fast".to_string(),
            dim: 384,
        },
        filter: VectorFilter {
            scope: Some("g1".to_string()),
            ..VectorFilter::default()
        },
    };
    let encoded = encode_request(&Request::VectorClear(clear.clone())).expect("encode");
    assert_eq!(decode_request(&encoded).expect("decode"), Request::VectorClear(clear));

    let answer = VectorCleared { deleted: 3 };
    let encoded = encode_response(&Response::VectorCleared(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorCleared(answer)
    );
}

/// A lexical question round trips its text, limit, fuzzy flag and filter in the header, and its
/// answer the ranked hits — best first, with no distance, because the order is the score.
#[test]
fn a_vector_lexical_and_its_answer_round_trip() {
    let lexical = VectorLexical {
        store: VectorStoreRef {
            store: VectorStore::Documents,
            dir: "/data/basemind/cache/groups/g1/lance/fast-384-1a2b3c4d".to_string(),
            model: "fast".to_string(),
            dim: 384,
        },
        text: "installing the printer".to_string(),
        limit: 10,
        fuzzy: true,
        filter: VectorFilter {
            parents: Some(vec!["doc-a".to_string()]),
            ..VectorFilter::default()
        },
    };
    let encoded = encode_request(&Request::VectorLexical(lexical.clone())).expect("encode");
    assert_eq!(
        decode_request(&encoded).expect("decode"),
        Request::VectorLexical(lexical)
    );

    let answer = VectorLexed {
        hits: vec![
            VectorHit {
                id: "doc-a\u{1}0".to_string(),
                parent: None,
                path: None,
                span: VectorSpan::default(),
                text: None,
                metadata: VectorMetadata::default(),
                distance: None,
            },
            VectorHit {
                id: "doc-a\u{1}2".to_string(),
                parent: None,
                path: None,
                span: VectorSpan::default(),
                text: None,
                metadata: VectorMetadata::default(),
                distance: None,
            },
        ],
    };
    let encoded = encode_response(&Response::VectorLexed(answer.clone())).expect("encode");
    assert_eq!(
        decode_response(&encoded).expect("decode"),
        Response::VectorLexed(answer)
    );
}

/// A store kind the protocol does not name is refused: a default would write a row into the wrong
/// dataset, so an unknown name must never decode.
#[test]
fn an_unknown_vector_store_is_refused_not_defaulted() {
    let value = serde_json::json!({
        "vector_stats": {
            "store": {"store": "blobs", "dir": "/d", "model": "fast", "dim": 4}
        }
    });
    let bytes = rmp_serde::to_vec_named(&value).expect("encode");
    assert!(
        decode_request(&bytes).is_err(),
        "a store kind the protocol does not name decoded successfully"
    );

    // The named kinds do decode, so the refusal is about the unknown one and not the shape.
    for store in ["code", "memory", "documents"] {
        let value = serde_json::json!({
            "vector_stats": {
                "store": {"store": store, "dir": "/d", "model": "fast", "dim": 4}
            }
        });
        let bytes = rmp_serde::to_vec_named(&value).expect("encode");
        assert!(decode_request(&bytes).is_ok(), "{store} must decode");
    }
}

/// The body is exactly `rows × dim × 4` bytes: shorter or longer than the header declares is a
/// refused call, never a partial write.
#[test]
fn a_vector_body_of_another_length_is_refused() {
    let batch = VectorUpsert {
        store: code_store(4),
        rows: vec![code_row("c1", "h1"), code_row("c2", "h2")],
    };
    let declared = batch.body_len().expect("a declared length");
    assert_eq!(declared, 2 * 4 * 4);

    let short = vec![0u8; declared - 4];
    let long = vec![0u8; declared + 4];
    let exact = vec![0u8; declared];
    assert_eq!(
        batch.vectors(&short),
        Err(VectorBodyError::Short {
            declared,
            actual: declared - 4,
        })
    );
    assert_eq!(
        batch.vectors(&long),
        Err(VectorBodyError::Long {
            declared,
            actual: declared + 4,
        })
    );
    assert!(
        batch.vectors(&exact).is_ok(),
        "a body of exactly the declared length is the batch"
    );
}

/// A query carries exactly one vector, and a body of any other length is refused.
#[test]
fn a_query_body_of_another_length_is_refused() {
    let search = VectorSearch {
        store: code_store(4),
        limit: 5,
        filter: VectorFilter::default(),
    };
    assert_eq!(search.body_len().expect("a declared length"), 16);
    assert_eq!(
        search.query(&[0u8; 12]),
        Err(VectorBodyError::Short {
            declared: 16,
            actual: 12,
        })
    );
    assert_eq!(
        search.query(&[0u8; 20]),
        Err(VectorBodyError::Long {
            declared: 16,
            actual: 20,
        })
    );
}

/// A batch whose body reaches the frame cap is refused before it is built, and one just under the
/// cap is accepted. The header and its length prefix travel beside the body, so a body filling the
/// cap can never pack.
#[test]
fn a_vector_batch_at_the_frame_cap_is_refused() {
    let per_row = 4096 * std::mem::size_of::<f32>();
    let rows =
        |count: usize| -> Vec<VectorRow> { (0..count).map(|index| code_row(&format!("c{index}"), "h")).collect() };

    let at_cap = VectorUpsert {
        store: code_store(4096),
        rows: rows(MAX_PAYLOAD / per_row),
    };
    assert_eq!(
        at_cap.body_len(),
        Err(VectorBodyError::TooLarge {
            bytes: MAX_PAYLOAD,
            cap: MAX_PAYLOAD,
        })
    );

    let under = VectorUpsert {
        store: code_store(4096),
        rows: rows(MAX_PAYLOAD / per_row - 1),
    };
    let declared = under.body_len().expect("a batch just under the cap");
    assert_eq!(declared, MAX_PAYLOAD - per_row);
    let body = vec![0u8; declared];
    assert_eq!(under.vectors(&body).expect("the body").len(), MAX_PAYLOAD / per_row - 1);
}

/// A store that declares no dimensions cannot have a vector of that length, so both operations
/// refuse it rather than answering an empty, plausible result.
#[test]
fn a_store_with_no_dimensions_is_refused() {
    let batch = VectorUpsert {
        store: code_store(0),
        rows: Vec::new(),
    };
    assert_eq!(batch.body_len(), Err(VectorBodyError::ZeroDimension));
    let search = VectorSearch {
        store: code_store(0),
        limit: 1,
        filter: VectorFilter::default(),
    };
    assert_eq!(search.body_len(), Err(VectorBodyError::ZeroDimension));
}

/// The body is raw little-endian `f32`s, so every bit survives the trip, including a negative zero
/// and a NaN payload a rounded encoding would rewrite.
#[test]
fn a_vector_body_keeps_every_bit() {
    let vector = vec![0.0, -0.0, 1.0, f32::NAN, f32::from_bits(0x7fc0_0001), f32::MAX];
    let search = VectorSearch {
        store: code_store(vector.len() as u16),
        limit: 1,
        filter: VectorFilter::default(),
    };
    let body = encode_vectors(std::slice::from_ref(&vector));
    assert_eq!(&body[..4], &0.0f32.to_le_bytes(), "the first coordinate, little-endian");
    assert_eq!(
        &body[4..8],
        &(-0.0f32).to_le_bytes(),
        "a negative zero keeps its sign bit"
    );
    let decoded = search.query(&body).expect("the query vector");
    let bits = |values: &[f32]| values.iter().map(|value| value.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&decoded), bits(&vector));
}
