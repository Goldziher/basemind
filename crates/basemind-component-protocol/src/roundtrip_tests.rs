//! Property tests: every message round trips, every truncation is refused, and no decoder panics
//! on arbitrary bytes.

use proptest::prelude::*;

use super::sidecar::{PayloadError, pack_call, unpack_call};
use super::*;

fn text() -> impl Strategy<Value = String> {
    any::<String>()
}

fn engine() -> impl Strategy<Value = WireEngine> {
    prop_oneof![
        Just(WireEngine::Oxc),
        Just(WireEngine::Stackgraph),
        Just(WireEngine::Locals),
        Just(WireEngine::None),
    ]
}

fn resolved_edge() -> impl Strategy<Value = WireResolvedEdge> {
    (any::<u32>(), any::<u32>(), any::<u32>(), any::<u32>()).prop_map(|(use_start, use_end, def_start, def_end)| {
        WireResolvedEdge {
            use_start,
            use_end,
            def_start,
            def_end,
        }
    })
}

fn import_edge() -> impl Strategy<Value = WireImportEdge> {
    (
        text(),
        text(),
        proptest::option::of(text()),
        any::<bool>(),
        any::<u32>(),
        any::<bool>(),
    )
        .prop_map(
            |(local, specifier, imported, is_type, local_start, module_only)| WireImportEdge {
                local,
                specifier,
                imported,
                is_type,
                local_start,
                module_only,
            },
        )
}

fn export_edge() -> impl Strategy<Value = WireExportEdge> {
    (text(), any::<u32>()).prop_map(|(name, name_start)| WireExportEdge { name, name_start })
}

fn reexport_edge() -> impl Strategy<Value = WireReexportEdge> {
    let named = proptest::option::of(
        (text(), text()).prop_map(|(exported, imported)| WireNamedReexport { exported, imported }),
    );
    (text(), any::<u32>(), named, any::<bool>()).prop_map(|(specifier, specifier_start, named, is_type)| {
        WireReexportEdge {
            specifier,
            specifier_start,
            named,
            is_type,
        }
    })
}

fn facts() -> impl Strategy<Value = WireFileFacts> {
    let header = (
        text(),
        any::<bool>(),
        text(),
        proptest::option::of(engine()),
        proptest::option::of(text()),
        proptest::option::of(text()),
    );
    let edges = (
        proptest::collection::vec(resolved_edge(), 0..4),
        proptest::collection::vec(import_edge(), 0..3),
        proptest::collection::vec(export_edge(), 0..3),
        proptest::collection::vec(reexport_edge(), 0..3),
    );
    (header, edges).prop_map(
        |((language, precise, dialect, supersedes, engine_tag, degraded), (intra, imports, exports, reexports))| {
            WireFileFacts {
                language,
                precise,
                dialect,
                supersedes,
                engine_tag,
                degraded,
                intra,
                imports,
                exports,
                reexports,
            }
        },
    )
}

fn probe() -> impl Strategy<Value = ProbeRecord> {
    let class = prop_oneof![
        Just(ProbeClass::File),
        Just(ProbeClass::Directory),
        Just(ProbeClass::Canonical),
        Just(ProbeClass::Link),
    ];
    let seen = prop_oneof![
        Just(ProbeSeen::Absent),
        Just(ProbeSeen::Present),
        Just(ProbeSeen::Hashed),
        Just(ProbeSeen::Unstable),
    ];
    let digest = proptest::option::of(proptest::collection::vec(any::<u8>(), 0..32));
    (text(), any::<bool>(), class, seen, digest).prop_map(|(path, absolute, class, seen, digest)| ProbeRecord {
        path,
        absolute,
        class,
        seen,
        digest,
    })
}

fn batch_file() -> impl Strategy<Value = BatchFile> {
    (text(), text(), text(), any::<u32>(), any::<u32>()).prop_map(|(path, language, digest, start, len)| BatchFile {
        path,
        language,
        digest,
        start,
        len,
    })
}

fn module_item() -> impl Strategy<Value = ModuleItem> {
    (
        text(),
        text(),
        proptest::option::of(text()),
        any::<bool>(),
        proptest::option::of(text()),
    )
        .prop_map(|(importer, specifier, imported, submodule, package)| ModuleItem {
            importer,
            specifier,
            imported,
            submodule,
            package,
        })
}

fn module_batch() -> impl Strategy<Value = ModuleBatch> {
    (any::<u64>(), text(), proptest::collection::vec(module_item(), 0..4)).prop_map(|(config_id, engine, lookups)| {
        ModuleBatch {
            config_id,
            engine,
            lookups,
        }
    })
}

fn extract_batch() -> impl Strategy<Value = ExtractBatch> {
    (any::<u64>(), text(), proptest::collection::vec(batch_file(), 0..4)).prop_map(|(config_id, engine, files)| {
        ExtractBatch {
            config_id,
            engine,
            files,
        }
    })
}

fn extracted_chunk() -> impl Strategy<Value = ExtractedChunk> {
    (
        text(),
        proptest::option::of(text()),
        any::<u32>(),
        any::<u32>(),
        proptest::option::of(any::<u32>()),
        proptest::option::of(any::<u32>()),
        proptest::collection::vec(text(), 0..3),
    )
        .prop_map(
            |(text, source, byte_start, byte_end, line_start, line_end, section)| ExtractedChunk {
                text,
                source,
                byte_start,
                byte_end,
                line_start,
                line_end,
                section,
                page_start: None,
                page_end: None,
            },
        )
}

fn extracted_document() -> impl Strategy<Value = ExtractedDocument> {
    (
        text(),
        proptest::collection::vec(extracted_chunk(), 0..4),
        proptest::collection::vec((text(), finite_f32(), text()), 0..3),
        proptest::collection::vec((text(), text(), any::<u32>()), 0..3),
        proptest::option::of(text()),
        proptest::collection::vec(text(), 0..3),
        proptest::collection::vec((text(), finite_f64()), 0..3),
        any::<u32>(),
        any::<u32>(),
        proptest::collection::vec(text(), 0..3),
    )
        .prop_map(
            |(text, chunks, keywords, entities, summary, detected_languages, languages, pages, ocr_pages, warnings)| {
                ExtractedDocument {
                    text,
                    chunks,
                    keywords: keywords
                        .into_iter()
                        .map(|(term, score, algorithm)| ExtractedKeyword { term, score, algorithm })
                        .collect(),
                    entities: entities
                        .into_iter()
                        .map(|(text, category, count)| ExtractedEntity { text, category, count })
                        .collect(),
                    summary,
                    detected_languages,
                    languages: languages
                        .into_iter()
                        .map(|(language, confidence)| ExtractedLanguage { language, confidence })
                        .collect(),
                    pages,
                    ocr_pages,
                    warnings,
                }
            },
        )
}

fn extract_outcome() -> impl Strategy<Value = ExtractOutcome> {
    prop_oneof![
        extracted_document().prop_map(ExtractOutcome::Extracted),
        text().prop_map(ExtractOutcome::Declined),
        text().prop_map(ExtractOutcome::Failed),
    ]
}

/// A float that survives a round trip and an equality check: `NaN` is unequal to itself, so it is
/// excluded rather than encoded and compared.
fn finite_f32() -> impl Strategy<Value = f32> {
    any::<u32>()
        .prop_map(f32::from_bits)
        .prop_filter("a finite float", |value| value.is_finite())
}

fn finite_f64() -> impl Strategy<Value = f64> {
    any::<u64>()
        .prop_map(f64::from_bits)
        .prop_filter("a finite float", |value| value.is_finite())
}

/// The vectors of a real model's width: a small dimension in the property test, so a failing case
/// reads, and the wide case is pinned by its own unit test.
fn vector() -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(finite_f32(), 1..12)
}

fn embed_batch() -> impl Strategy<Value = EmbedBatch> {
    (any::<u64>(), text(), text(), proptest::collection::vec(text(), 0..4)).prop_map(
        |(config_id, engine, model, texts)| EmbedBatch {
            config_id,
            engine,
            model,
            texts,
        },
    )
}

fn vector_store() -> impl Strategy<Value = VectorStore> {
    prop_oneof![
        Just(VectorStore::Code),
        Just(VectorStore::Memory),
        Just(VectorStore::Documents),
    ]
}

fn vector_store_ref() -> impl Strategy<Value = VectorStoreRef> {
    (vector_store(), text(), text(), any::<u16>()).prop_map(|(store, dir, model, dim)| VectorStoreRef {
        store,
        dir,
        model,
        dim,
    })
}

fn vector_span() -> impl Strategy<Value = VectorSpan> {
    (
        any::<u32>(),
        any::<u32>(),
        proptest::option::of(any::<u32>()),
        proptest::option::of(any::<u32>()),
    )
        .prop_map(|(byte_start, byte_end, line_start, line_end)| VectorSpan {
            byte_start,
            byte_end,
            line_start,
            line_end,
        })
}

fn vector_metadata() -> impl Strategy<Value = VectorMetadata> {
    let code = (
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
    );
    let document = (
        proptest::option::of(any::<u32>()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(any::<u32>()),
        proptest::option::of(any::<u32>()),
        proptest::option::of(text()),
    );
    let document_metadata = (
        proptest::collection::vec(text(), 0..3),
        proptest::option::of(text()),
        proptest::collection::vec(text(), 0..3),
        proptest::option::of(text()),
        proptest::option::of(text()),
    );
    let memory = (
        proptest::collection::vec(text(), 0..3),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(any::<i64>()),
        proptest::option::of(any::<i64>()),
    );
    (code, document, document_metadata, memory).prop_map(
        |(
            (symbol, kind, lang),
            (ordinal, mime_type, mime_group, chunk_kind, page_start, page_end, section),
            (entity_categories, title, keywords, package, package_version),
            (tags, visibility, owner, created_at, updated_at),
        )| VectorMetadata {
            symbol,
            kind,
            lang,
            ordinal,
            mime_type,
            mime_group,
            chunk_kind,
            page_start,
            page_end,
            section,
            entity_categories,
            title,
            keywords,
            package,
            package_version,
            tags,
            visibility,
            owner,
            created_at,
            updated_at,
        },
    )
}

fn vector_row() -> impl Strategy<Value = VectorRow> {
    (
        text(),
        proptest::option::of(text()),
        proptest::option::of(text()),
        vector_span(),
        text(),
        vector_metadata(),
    )
        .prop_map(|(id, parent, path, span, text, metadata)| VectorRow {
            id,
            parent,
            path,
            span,
            text,
            metadata,
        })
}

fn vector_filter() -> impl Strategy<Value = VectorFilter> {
    (
        proptest::option::of(proptest::collection::vec(text(), 0..4)),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::collection::vec(text(), 0..3),
    )
        .prop_map(
            |(parents, scope, mime_type, mime_group, entity_category, visibility, owner, tags)| VectorFilter {
                parents,
                scope,
                mime_type,
                mime_group,
                entity_category,
                visibility,
                owner,
                tags,
            },
        )
}

fn vector_upsert() -> impl Strategy<Value = VectorUpsert> {
    (vector_store_ref(), proptest::collection::vec(vector_row(), 0..4))
        .prop_map(|(store, rows)| VectorUpsert { store, rows })
}

fn vector_search() -> impl Strategy<Value = VectorSearch> {
    (vector_store_ref(), any::<u32>(), vector_filter()).prop_map(|(store, limit, filter)| VectorSearch {
        store,
        limit,
        filter,
    })
}

fn vector_delete() -> impl Strategy<Value = VectorDelete> {
    (
        vector_store_ref(),
        proptest::collection::vec(text(), 0..4),
        vector_filter(),
    )
        .prop_map(|(store, keys, filter)| VectorDelete { store, keys, filter })
}

fn vector_present() -> impl Strategy<Value = VectorPresent> {
    (vector_store_ref(), proptest::collection::vec(text(), 0..4))
        .prop_map(|(store, keys)| VectorPresent { store, keys })
}

fn vector_stamps() -> impl Strategy<Value = VectorStamps> {
    (vector_store_ref(), proptest::collection::vec(text(), 0..4)).prop_map(|(store, keys)| VectorStamps { store, keys })
}

fn vector_stamp() -> impl Strategy<Value = VectorStamp> {
    (text(), any::<i64>()).prop_map(|(id, updated_at)| VectorStamp { id, updated_at })
}

fn vector_clear() -> impl Strategy<Value = VectorClear> {
    (vector_store_ref(), vector_filter()).prop_map(|(store, filter)| VectorClear { store, filter })
}

fn vector_lexical() -> impl Strategy<Value = VectorLexical> {
    (vector_store_ref(), text(), any::<u32>(), any::<bool>(), vector_filter()).prop_map(
        |(store, text, limit, fuzzy, filter)| VectorLexical {
            store,
            text,
            limit,
            fuzzy,
            filter,
        },
    )
}

fn vector_hit() -> impl Strategy<Value = VectorHit> {
    (
        text(),
        proptest::option::of(text()),
        proptest::option::of(text()),
        vector_span(),
        proptest::option::of(text()),
        vector_metadata(),
        proptest::option::of(finite_f32()),
    )
        .prop_map(|(id, parent, path, span, text, metadata, distance)| VectorHit {
            id,
            parent,
            path,
            span,
            text,
            metadata,
            distance,
        })
}

fn request() -> impl Strategy<Value = Request> {
    let configure = (any::<u64>(), text(), text()).prop_map(|(config_id, fingerprint, toml)| {
        Request::Configure(Configure {
            config_id,
            fingerprint,
            toml,
        })
    });
    let resolve = (
        any::<u64>(),
        text(),
        any::<u16>(),
        proptest::collection::vec(batch_file(), 0..4),
    )
        .prop_map(|(config_id, engine, threads, files)| {
            Request::Resolve(ResolveBatch {
                config_id,
                engine,
                threads,
                files,
            })
        });
    let resolve_module = module_batch().prop_map(Request::ResolveModule);
    let index = proptest::collection::vec(text(), 0..5).prop_map(|files| Request::Index(ModuleIndex { files }));
    let extract = extract_batch().prop_map(Request::Extract);
    let embed = embed_batch().prop_map(Request::Embed);
    let upsert = vector_upsert().prop_map(Request::VectorUpsert);
    let search = vector_search().prop_map(Request::VectorSearch);
    let delete = vector_delete().prop_map(Request::VectorDelete);
    let stats = vector_store_ref().prop_map(|store| Request::VectorStats(VectorStats { store }));
    let present = vector_present().prop_map(Request::VectorPresent);
    let stamps = vector_stamps().prop_map(Request::VectorStamps);
    let clear = vector_clear().prop_map(Request::VectorClear);
    let lexical = vector_lexical().prop_map(Request::VectorLexical);
    prop_oneof![
        configure,
        resolve,
        index,
        resolve_module,
        extract,
        embed,
        upsert,
        search,
        delete,
        stats,
        present,
        stamps,
        clear,
        lexical,
        Just(Request::Shutdown)
    ]
}

fn outcome() -> impl Strategy<Value = FileOutcome> {
    prop_oneof![
        facts().prop_map(|facts| FileOutcome::Facts(Box::new(facts))),
        text().prop_map(FileOutcome::Declined),
        text().prop_map(FileOutcome::Failed),
    ]
}

fn response() -> impl Strategy<Value = Response> {
    let resolved = (
        proptest::collection::vec(outcome(), 0..3),
        proptest::collection::vec(probe(), 0..3),
    )
        .prop_map(|(items, reads)| Response::Resolved(ResolveBatchResult { items, reads }));
    let modules = (
        proptest::collection::vec(proptest::option::of(text()), 0..4),
        proptest::collection::vec(text(), 0..4),
    )
        .prop_map(|(targets, reads)| Response::Modules(ModuleBatchResult { targets, reads }));
    let extracted = (
        proptest::collection::vec(extract_outcome(), 0..3),
        proptest::collection::vec(probe(), 0..3),
    )
        .prop_map(|(items, reads)| Response::Extracted(ExtractBatchResult { items, reads }));
    let embedded = (
        text(),
        any::<u32>(),
        proptest::collection::vec(vector(), 0..4),
        proptest::collection::vec(probe(), 0..3),
    )
        .prop_map(|(model, dimensions, vectors, reads)| {
            Response::Embedded(EmbedBatchResult {
                model,
                dimensions,
                vectors,
                reads,
            })
        });
    let upserted = any::<u32>().prop_map(|rows| Response::VectorUpserted(VectorUpsertResult { rows }));
    let searched = proptest::collection::vec(vector_hit(), 0..4)
        .prop_map(|hits| Response::VectorSearched(VectorSearchResult { hits }));
    let deleted = any::<u64>().prop_map(|deleted| Response::VectorDeleted(VectorDeleteResult { deleted }));
    let stated = (any::<u16>(), text(), any::<u64>(), any::<u32>()).prop_map(|(dim, model, rows, store_version)| {
        Response::VectorStated(VectorStatsResult {
            dim,
            model,
            rows,
            store_version,
        })
    });
    let presented = proptest::collection::vec(text(), 0..4)
        .prop_map(|present| Response::VectorPresented(VectorPresented { present }));
    let stamped = proptest::collection::vec(vector_stamp(), 0..4)
        .prop_map(|stamps| Response::VectorStamped(VectorStamped { stamps }));
    let cleared = any::<u64>().prop_map(|deleted| Response::VectorCleared(VectorCleared { deleted }));
    let lexed =
        proptest::collection::vec(vector_hit(), 0..4).prop_map(|hits| Response::VectorLexed(VectorLexed { hits }));
    prop_oneof![
        Just(Response::Configured),
        Just(Response::Indexed),
        resolved,
        modules,
        extracted,
        embedded,
        upserted,
        searched,
        deleted,
        stated,
        presented,
        stamped,
        cleared,
        lexed,
        Just(Response::ShuttingDown)
    ]
}

fn describe() -> impl Strategy<Value = Describe> {
    let capability = (text(), proptest::collection::vec(text(), 0..3), text(), text()).prop_map(
        |(capability, languages, engine, engine_version)| Capability {
            capability,
            languages,
            engine,
            engine_version,
        },
    );
    (
        text(),
        text(),
        text(),
        any::<u16>(),
        proptest::collection::vec(capability, 0..3),
    )
        .prop_map(|(component, version, input_hash, protocol, capabilities)| Describe {
            component,
            version,
            input_hash,
            protocol,
            capabilities,
        })
}

proptest! {
    #[test]
    fn a_request_round_trips(request in request()) {
        let encoded = encode_request(&request).expect("encode");
        prop_assert_eq!(decode_request(&encoded).expect("decode"), request);
    }

    #[test]
    fn a_response_round_trips(response in response()) {
        let encoded = encode_response(&response).expect("encode");
        prop_assert_eq!(decode_response(&encoded).expect("decode"), response);
    }

    #[test]
    fn a_describe_round_trips(describe in describe()) {
        let encoded = encode_describe(&describe).expect("encode");
        prop_assert_eq!(decode_describe(&encoded).expect("decode"), describe);
    }

    #[test]
    fn every_truncation_of_a_request_is_refused(request in request()) {
        let encoded = encode_request(&request).expect("encode");
        for cut in 0..encoded.len() {
            prop_assert!(decode_request(&encoded[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn every_truncation_of_a_response_is_refused(response in response()) {
        let encoded = encode_response(&response).expect("encode");
        for cut in 0..encoded.len() {
            prop_assert!(decode_response(&encoded[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn every_truncation_of_a_describe_is_refused(describe in describe()) {
        let encoded = encode_describe(&describe).expect("encode");
        for cut in 0..encoded.len() {
            prop_assert!(decode_describe(&encoded[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn trailing_bytes_after_a_request_are_counted(
        request in request(),
        extra in proptest::collection::vec(any::<u8>(), 1..16),
    ) {
        let mut encoded = encode_request(&request).expect("encode");
        encoded.extend_from_slice(&extra);
        match decode_request(&encoded) {
            Err(ProtocolError::TrailingBytes { extra: counted }) => prop_assert_eq!(counted, extra.len()),
            other => prop_assert!(false, "expected trailing bytes, got {other:?}"),
        }
    }

    #[test]
    fn no_decoder_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode_request(&bytes);
        let _ = decode_response(&bytes);
        let _ = decode_describe(&bytes);
        let _ = unpack_call(&bytes);
    }

    #[test]
    fn a_call_payload_splits_back_into_its_parts(
        header in proptest::collection::vec(any::<u8>(), 0..64),
        body in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let packed = pack_call(&header, &body).expect("pack");
        prop_assert_eq!(unpack_call(&packed).expect("unpack"), (header.as_slice(), body.as_slice()));
    }

    #[test]
    fn a_call_payload_cut_inside_its_header_is_refused(
        header in proptest::collection::vec(any::<u8>(), 0..64),
        body in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let packed = pack_call(&header, &body).expect("pack");
        for cut in 0..(4 + header.len()) {
            let refusal = unpack_call(&packed[..cut]);
            if cut < 4 {
                prop_assert_eq!(refusal, Err(PayloadError::TooShort));
            } else {
                prop_assert!(matches!(refusal, Err(PayloadError::HeaderOverrun { .. })), "cut at {cut}");
            }
        }
    }

    #[test]
    fn an_unpacked_payload_accounts_for_every_byte(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        if let Ok((header, body)) = unpack_call(&bytes) {
            prop_assert_eq!(4 + header.len() + body.len(), bytes.len());
        }
    }
}
