//! Round trips of every message, and the encoding rules the protocol promises.

use super::*;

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
fn the_protocol_version_is_five() {
    // 5 answers the whole extracted document (chunks and enrichment) from `Extract`; the host
    // refuses any other version before a call.
    assert_eq!(PROTOCOL_VERSION, 5);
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
