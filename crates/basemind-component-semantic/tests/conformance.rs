//! The conformance suite against the real `semantic` binary (ADR-0063, ADR-0065, #857).
//!
//! The suite's own crate cannot reach this binary: a test binary only sees its own package's
//! `CARGO_BIN_EXE_*`. Driving it from here proves the shared contract holds for a component that
//! links xberg's embedding stack and the engine's Lance store rather than the fault component's
//! stubs.
//!
//! Protocol 6's vector operations are this component's own surface, so the suite's static table
//! does not carry them: `cases.rs` documents that a component with more than the shared contract to
//! prove keeps those checks in its crate against the same [`Session`], which is what
//! `should_answer_the_vector_operations` does over raw frames.

#![cfg(feature = "vector")]

use std::path::Path;

use basemind_component_conformance::{Identity, Launcher, Session, run};
use basemind_component_protocol::sidecar::{METHOD_CALL, pack_call};
use basemind_component_protocol::{
    Request, Response, VectorClear, VectorCleared, VectorDelete, VectorDeleteResult, VectorFilter, VectorLexed,
    VectorLexical, VectorPresent, VectorPresented, VectorRow, VectorSearch, VectorSearchResult, VectorSpan,
    VectorStamp, VectorStamped, VectorStamps, VectorStats, VectorStatsResult, VectorStore, VectorStoreRef,
    VectorUpsert, VectorUpsertResult, decode_response, encode_request, encode_vectors,
};
use basemind_engine::lance::backend::{LanceBackend, LancePaths};
use basemind_engine::vector_backend::{
    Collection, Filter, ModelId, RowBatch, VectorBackend, VectorNamespace, VectorRow as Row, doc_row_key,
    memory_row_key,
};

const MODEL: &str = "fixture";
const DIM: u16 = 4;

#[test]
fn should_conform_over_stdio() {
    let identity = Identity::new("semantic", env!("CARGO_PKG_VERSION"));
    let outcomes = run(Path::new(env!("CARGO_BIN_EXE_basemind-component-semantic")), &identity);
    for outcome in &outcomes {
        println!(
            "{} {:<20} {:>6} ms  {}",
            if outcome.ok { "ok  " } else { "FAIL" },
            outcome.name,
            outcome.millis,
            outcome.detail
        );
    }
    let failures: Vec<String> = outcomes
        .iter()
        .filter(|outcome| !outcome.ok)
        .map(|outcome| format!("{}: {} ({} ms)", outcome.name, outcome.detail, outcome.millis))
        .collect();
    assert!(
        failures.is_empty(),
        "semantic fails {} of {} conformance cases:\n{}",
        failures.len(),
        outcomes.len(),
        failures.join("\n")
    );
}

/// The binary advertises the vector operations and answers all eight over the wire, against the
/// datasets the test wrote through the engine's own backend in the directories it names.
#[test]
fn should_answer_the_vector_operations() {
    let identity = Identity::new("semantic", env!("CARGO_PKG_VERSION"));
    let mut session = Launcher::new(env!("CARGO_BIN_EXE_basemind-component-semantic"), identity)
        .start()
        .expect("the sidecar starts");
    session.handshake().expect("the handshake");
    let describe = session.describe_call(1).expect("the component describes itself");
    let vector = describe
        .capabilities
        .iter()
        .find(|capability| capability.capability == "vector")
        .expect("the descriptor advertises the vector capability");
    assert_eq!(vector.engine, "lancedb");
    assert!(!vector.engine_version.is_empty());
    assert!(
        describe
            .capabilities
            .iter()
            .any(|capability| capability.capability == "embed"),
        "the embedding capability is still advertised"
    );

    // The dataset this test owns: four dimensions, a model no preset owns, one content and two of
    // its chunks — written through the engine, which is what the helper will read.
    let temp = tempfile::tempdir().expect("a temp dir");
    let dir = temp.path().join("vectors");
    let namespace = VectorNamespace {
        partition: "fixture".into(),
        model: ModelId(MODEL.into()),
        dim: DIM,
    };
    LanceBackend::at(LancePaths::one(&dir), MODEL, DIM)
        .upsert(
            &namespace,
            Collection::Code,
            RowBatch(vec![
                Row {
                    parent: Some("hash-a".into()),
                    text: "fn alpha() {}".into(),
                    ..Row::new("hash-a:0", vec![1.0, 0.0, 0.0, 0.0])
                },
                Row {
                    parent: Some("hash-a".into()),
                    text: "fn beta() {}".into(),
                    ..Row::new("hash-a:1", vec![0.0, 1.0, 0.0, 0.0])
                },
            ]),
        )
        .expect("the fixture");
    let store = VectorStoreRef {
        store: VectorStore::Code,
        dir: dir.to_string_lossy().into_owned(),
        model: MODEL.into(),
        dim: DIM,
    };

    let Response::VectorStated(VectorStatsResult {
        dim,
        model,
        rows,
        store_version,
    }) = exchange(
        &mut session,
        2,
        &Request::VectorStats(VectorStats { store: store.clone() }),
        &[],
    )
    .expect("a stats answer")
    else {
        panic!("stats did not answer with the dataset's state");
    };
    assert_eq!((dim, model.as_str(), rows), (DIM, MODEL, 2));
    assert_eq!(store_version, basemind_engine::lance::VECTOR_STORE_VER);

    let query = encode_vectors(&[vec![1.0, 0.0, 0.0, 0.0]]);
    let Response::VectorSearched(VectorSearchResult { hits }) = exchange(
        &mut session,
        3,
        &Request::VectorSearch(VectorSearch {
            store: store.clone(),
            limit: 1,
            filter: VectorFilter::default(),
        }),
        &query,
    )
    .expect("a search answer") else {
        panic!("a search did not answer with hits");
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "hash-a:0");
    assert_eq!(hits[0].distance, Some(0.0));

    let appended = Row {
        parent: Some("hash-b".into()),
        text: "fn gamma() {}".into(),
        ..Row::new("hash-b:0", vec![0.0, 0.0, 1.0, 0.0])
    };
    let Response::VectorUpserted(VectorUpsertResult { rows }) = exchange(
        &mut session,
        4,
        &Request::VectorUpsert(VectorUpsert {
            store: store.clone(),
            rows: vec![VectorRow {
                id: appended.key.0.clone(),
                parent: appended.parent.clone(),
                path: None,
                span: VectorSpan::default(),
                text: appended.text.clone(),
                metadata: Default::default(),
            }],
        }),
        &encode_vectors(std::slice::from_ref(&appended.vector)),
    )
    .expect("an upsert answer") else {
        panic!("an upsert did not answer with its row count");
    };
    assert_eq!(rows, 1);
    let Response::VectorStated(VectorStatsResult { rows, .. }) = exchange(
        &mut session,
        5,
        &Request::VectorStats(VectorStats { store: store.clone() }),
        &[],
    )
    .expect("a stats answer") else {
        panic!("stats did not answer with the dataset's state");
    };
    assert_eq!(rows, 3, "the helper wrote into the dataset the engine wrote");

    // The three reads protocol 7 adds: which keys already have a row, which write a memory row was
    // embedded from, and the memory group purge. All three over the same frames a host sends.
    let Response::VectorPresented(VectorPresented { present }) = exchange(
        &mut session,
        6,
        &Request::VectorPresent(VectorPresent {
            store: store.clone(),
            keys: vec!["hash-b".into(), "hash-x".into(), "hash-a".into()],
        }),
        &[],
    )
    .expect("a present answer") else {
        panic!("a present did not answer with its keys");
    };
    assert_eq!(
        present,
        ["hash-b", "hash-a"],
        "the keys that have a row, in request order"
    );

    let memory_dir = temp.path().join("memory");
    let memory_ns = VectorNamespace {
        partition: "fixture".into(),
        model: ModelId(MODEL.into()),
        dim: DIM,
    };
    let note = |key: &str, at: i64, vector: [f32; 4]| Row {
        parent: Some("scope-a".into()),
        updated_at: Some(at),
        visibility: Some("group".into()),
        owner: Some(String::new()),
        ..Row::new(memory_row_key("scope-a", "group", "", key).0, vector.to_vec())
    };
    LanceBackend::at(LancePaths::one(&memory_dir), MODEL, DIM)
        .upsert(
            &memory_ns,
            Collection::Memory,
            RowBatch(vec![
                note("note-1", 11, [1.0, 0.0, 0.0, 0.0]),
                note("note-2", 22, [0.0, 1.0, 0.0, 0.0]),
            ]),
        )
        .expect("the memory fixture");
    let memory = VectorStoreRef {
        store: VectorStore::Memory,
        dir: memory_dir.to_string_lossy().into_owned(),
        model: MODEL.into(),
        dim: DIM,
    };

    let Response::VectorStamped(VectorStamped { stamps }) = exchange(
        &mut session,
        7,
        &Request::VectorStamps(VectorStamps {
            store: memory.clone(),
            keys: vec![
                memory_row_key("scope-a", "group", "", "note-2").0,
                memory_row_key("scope-a", "group", "", "gone").0,
                memory_row_key("scope-a", "group", "", "note-1").0,
            ],
        }),
        &[],
    )
    .expect("a stamps answer") else {
        panic!("a stamps call did not answer with its stamps");
    };
    assert_eq!(
        stamps,
        vec![
            VectorStamp {
                id: memory_row_key("scope-a", "group", "", "note-2").0,
                updated_at: 22,
            },
            VectorStamp {
                id: memory_row_key("scope-a", "group", "", "note-1").0,
                updated_at: 11,
            },
        ],
        "one pair per row that has one, in request order, with the absent key omitted"
    );

    let Response::VectorCleared(VectorCleared { deleted }) = exchange(
        &mut session,
        8,
        &Request::VectorClear(VectorClear {
            store: memory.clone(),
            filter: VectorFilter {
                scope: Some("scope-a".into()),
                ..VectorFilter::default()
            },
        }),
        &[],
    )
    .expect("a clear answer") else {
        panic!("a clear did not answer with its count");
    };
    assert_eq!(deleted, 2, "the purge answers the store's own count");
    let Response::VectorStated(VectorStatsResult { rows, .. }) = exchange(
        &mut session,
        9,
        &Request::VectorStats(VectorStats { store: memory }),
        &[],
    )
    .expect("a stats answer") else {
        panic!("stats did not answer with the dataset's state");
    };
    assert_eq!(rows, 0, "the clear removed every memory row of the scope");

    let Response::VectorDeleted(VectorDeleteResult { deleted }) = exchange(
        &mut session,
        10,
        &Request::VectorDelete(VectorDelete {
            store: store.clone(),
            keys: vec!["hash-a".into()],
            filter: VectorFilter::default(),
        }),
        &[],
    )
    .expect("a delete answer") else {
        panic!("a delete did not answer with its count");
    };
    assert_eq!(deleted, 2, "one content key is its two chunk rows");

    // Protocol 8's lexical lane: a document dataset written by the engine, ranked over the wire.
    let docs_dir = temp.path().join("documents");
    let docs_ns = VectorNamespace {
        partition: "fixture".into(),
        model: ModelId(MODEL.into()),
        dim: DIM,
    };
    let chunk = |doc: &str, ord: u32, text: &str, vector: [f32; 4]| Row {
        parent: Some(doc.into()),
        ordinal: ord,
        text: text.into(),
        mime_type: Some("text/markdown".into()),
        mime_group: Some("markdown".into()),
        ..Row::new(doc_row_key(doc, ord).0, vector.to_vec())
    };
    let docs_backend = LanceBackend::at(LancePaths::one(&docs_dir), MODEL, DIM);
    docs_backend
        .upsert(
            &docs_ns,
            Collection::Documents,
            RowBatch(vec![
                chunk("doc-a", 0, "the printer setup guide", [1.0, 0.0, 0.0, 0.0]),
                chunk("doc-a", 1, "the network setup guide", [0.0, 1.0, 0.0, 0.0]),
                chunk("doc-b", 0, "the printer driver download", [0.0, 0.0, 1.0, 0.0]),
            ]),
        )
        .expect("the document fixture");
    // The full-text index a scan builds at the end of its pass.
    docs_backend.maintain(&docs_ns).expect("the lexical index");
    let engine_hits = docs_backend
        .lexical(
            &docs_ns,
            Collection::Documents,
            "printer",
            &Filter::default(),
            10,
            false,
        )
        .expect("the engine's lexical ranking");
    let docs_store = VectorStoreRef {
        store: VectorStore::Documents,
        dir: docs_dir.to_string_lossy().into_owned(),
        model: MODEL.into(),
        dim: DIM,
    };
    let Response::VectorLexed(VectorLexed { hits }) = exchange(
        &mut session,
        11,
        &Request::VectorLexical(VectorLexical {
            store: docs_store,
            text: "printer".into(),
            limit: 10,
            fuzzy: false,
            filter: VectorFilter::default(),
        }),
        &[],
    )
    .expect("a lexical answer") else {
        panic!("a lexical call did not answer with hits");
    };
    assert_eq!(
        hits.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
        engine_hits.iter().map(|hit| hit.key.0.as_str()).collect::<Vec<_>>(),
        "the helper ranks exactly as the engine does"
    );
    assert!(hits.iter().all(|hit| hit.distance.is_none()), "the order is the score");

    // A refused body answers a status and leaves the connection serving: the frame's payload is what
    // the host records, and the dataset is untouched by it.
    let header = encode_request(&Request::VectorUpsert(VectorUpsert {
        store: store.clone(),
        rows: vec![VectorRow {
            id: "hash-c:0".into(),
            parent: Some("hash-c".into()),
            path: None,
            span: VectorSpan::default(),
            text: "fn delta() {}".into(),
            metadata: Default::default(),
        }],
    }))
    .expect("encode");
    let payload = pack_call(&header, &[0x00]).expect("a short body");
    session.send_call(12, METHOD_CALL, &payload).expect("the frame");
    let answer = session.answer_for(12).expect("an answer");
    assert_ne!(answer.status, 0, "a short body is a refusal, not an answer");
    let Response::VectorStated(VectorStatsResult { rows, .. }) =
        exchange(&mut session, 13, &Request::VectorStats(VectorStats { store }), &[]).expect("a stats answer")
    else {
        panic!("stats did not answer with the dataset's state");
    };
    assert_eq!(rows, 1, "the refused batch wrote nothing");
}

/// One request and its answer over the session's binary framing, with a body when the operation
/// carries vectors (the suite's own `call` sends an empty body).
fn exchange(session: &mut Session, id: u64, request: &Request, body: &[u8]) -> Result<Response, String> {
    let header = encode_request(request).map_err(|error| error.to_string())?;
    let payload = pack_call(&header, body).map_err(|error| error.to_string())?;
    session
        .send_call(id, METHOD_CALL, &payload)
        .map_err(|error| error.to_string())?;
    let answer = session.answer_for(id).map_err(|error| error.to_string())?;
    let payload = answer.ok().map_err(|error| error.to_string())?;
    decode_response(&payload).map_err(|error| error.to_string())
}
