use super::*;
use crate::chunk::CodeChunkBlobPeek;
use crate::config::ConfigV1;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{ScanSource, scan};
use crate::store::{VIEW_WORKING, init_isolated_cache};

const HASH: &str = "ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12";

fn config(embed: bool) -> Config {
    let mut config = crate::config::default_for_root(std::path::Path::new("."));
    config.code_search.enabled = true;
    config.code_search.embed = embed;
    config
}

fn filters(config: &Config) -> Filters {
    Filters::build(config, Vec::new(), Retrieval::none()).expect("filters")
}

fn open() -> (tempfile::TempDir, Store) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    (dir, store)
}

fn peek(filters: &Filters, dim: u16, model: &str, chunks: usize) -> CodeChunkBlobPeek {
    use serde::de::IgnoredAny;
    CodeChunkBlobPeek {
        schema_ver: crate::extract::SCHEMA_VER,
        embedding_dim: dim,
        embedding_model: model.to_string(),
        chunks: (0..chunks).map(|_| IgnoredAny).collect(),
        embeddings: (0..if dim > 0 { chunks } else { 0 }).map(|_| IgnoredAny).collect(),
        config_digest: filters.code_digest.clone(),
        extract_epoch: crate::extract::EXTRACT_EPOCH,
    }
}

fn write_sidecar(store: &Store, filters: &Filters, chunks: usize) {
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: filters.code_digest.clone(),
        schema_ver: crate::extract::SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 0,
        embedding_model: String::new(),
        chunks: (0..chunks)
            .map(|i| crate::chunk::CodeChunk {
                chunk_id: format!("h:{i}"),
                path: "a.rs".to_string(),
                lang: "rust".to_string(),
                kind: None,
                symbol: None,
                signature: None,
                doc: None,
                byte_start: 0,
                byte_end: 0,
                line_start: 1,
                line_end: 1,
                text: "fn a() {}".to_string(),
                searchable_text: "fn a".to_string(),
            })
            .collect(),
        embeddings: Vec::new(),
    };
    store.write_chunks_hex(HASH, &blob).expect("write sidecar");
}

fn state(store: &Store, config: &Config, filters: &Filters, mode: EmbedMode, stamp: Option<&ChunkStamp>) -> EmbedState {
    embed_state(store, config, filters, "a.rs", HASH, mode, stamp)
}

#[test]
fn a_recorded_stamp_answers_without_a_sidecar_on_disk() {
    let (_dir, store) = open();
    let config = config(false);
    let filters = filters(&config);
    let stamp = ChunkStamp::from_peek(&peek(&filters, 0, "", 3));

    let verdict = state(&store, &config, &filters, EmbedMode::Deferred, Some(&stamp));

    assert_eq!(
        verdict,
        EmbedState {
            satisfied: true,
            learned: None
        },
        "no sidecar exists, so only the stamp can have answered"
    );
}

#[test]
fn an_absent_stamp_falls_back_to_the_sidecar_and_learns_it() {
    let (_dir, store) = open();
    let config = config(false);
    let filters = filters(&config);
    assert_eq!(
        state(&store, &config, &filters, EmbedMode::Deferred, None),
        EmbedState::default(),
        "no stamp and no sidecar is unmet"
    );

    write_sidecar(&store, &filters, 2);
    let verdict = state(&store, &config, &filters, EmbedMode::Deferred, None);

    assert!(verdict.satisfied);
    assert_eq!(verdict.learned, Some(ChunkStamp::from_peek(&peek(&filters, 0, "", 2))));
}

#[test]
fn a_backfilled_stamp_spares_every_later_read_of_the_sidecar() {
    let (_dir, store) = open();
    let config = config(false);
    let filters = filters(&config);
    write_sidecar(&store, &filters, 2);
    let learned = state(&store, &config, &filters, EmbedMode::Deferred, None)
        .learned
        .expect("the first pass learns a stamp");

    std::fs::remove_file(store.blob_path_chunk_hex(HASH)).expect("remove the sidecar");
    let verdict = state(&store, &config, &filters, EmbedMode::Deferred, Some(&learned));

    assert_eq!(
        verdict,
        EmbedState {
            satisfied: true,
            learned: None
        },
        "the second pass learns nothing and reads nothing"
    );
}

#[test]
fn a_stamp_of_another_config_or_a_chunk_only_sidecar_is_not_satisfied() {
    let (_dir, store) = open();
    let config = config(true);
    let filters = filters(&config);
    let mut foreign = peek(&filters, 0, "", 3);
    foreign.config_digest = "another".to_string();
    assert!(
        !state(
            &store,
            &config,
            &filters,
            EmbedMode::Deferred,
            Some(&ChunkStamp::from_peek(&foreign))
        )
        .satisfied
    );

    let chunk_only = ChunkStamp::from_peek(&peek(&filters, 0, "", 3));
    assert!(state(&store, &config, &filters, EmbedMode::Deferred, Some(&chunk_only)).satisfied);
    assert!(
        !state(&store, &config, &filters, EmbedMode::Inline, Some(&chunk_only)).satisfied,
        "an inline pass needs the embeddings the sidecar lacks"
    );

    let embedded = ChunkStamp::from_peek(&peek(&filters, 4, &filters.model_key, 3));
    assert!(state(&store, &config, &filters, EmbedMode::Inline, Some(&embedded)).satisfied);
}

#[test]
fn a_verifying_pass_reads_the_sidecar_instead_of_trusting_the_stamp() {
    let (_dir, store) = open();
    let config = config(false);
    let mut filters = filters(&config);
    filters.verify_blobs = true;
    let stamp = ChunkStamp::from_peek(&peek(&filters, 0, "", 3));

    let verdict = state(&store, &config, &filters, EmbedMode::Deferred, Some(&stamp));

    assert!(!verdict.satisfied, "the sidecar is missing and the pass looked");
}

#[test]
fn chunking_off_needs_no_sidecar() {
    let (_dir, store) = open();
    let mut config = config(false);
    config.code_search.enabled = false;
    let filters = filters(&config);

    assert!(state(&store, &config, &filters, EmbedMode::Deferred, None).satisfied);
}

/// An index whose entries carry no chunk stamp gets them from its first warm pass, which reads each
/// sidecar once; the next pass finds the stamp and reads none.
#[cfg(feature = "code-search")]
#[test]
fn the_first_warm_pass_stamps_an_entry_that_has_none() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("a.rs"), b"pub fn stamped_fixture() -> u32 { 3 }\n").expect("write");
    let mut config = ConfigV1::with_defaults();
    config.code_search.enabled = true;
    config.code_search.embed = false;
    let pass = |store: &mut Store| {
        scan(
            root,
            store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Deferred,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("scan")
    };
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    assert_eq!(pass(&mut store).stats.updated, 1);
    let stamped = store.lookup("a.rs").expect("entry").clone();
    assert!(stamped.chunk_stamp.is_some(), "a written sidecar is stamped");

    store.upsert(
        "a.rs",
        crate::store::FileEntry {
            chunk_stamp: None,
            ..stamped.clone()
        },
    );
    assert_eq!(pass(&mut store).stats.skipped_unchanged, 1);
    assert_eq!(store.lookup("a.rs").expect("entry").chunk_stamp, stamped.chunk_stamp);

    std::fs::remove_file(store.blob_path_chunk_hex(&stamped.hash_hex)).expect("remove the sidecar");
    // A deletion behind the store's back is seen once the cached directory listing expires.
    store.blob_presence.invalidate();
    assert_eq!(
        pass(&mut store).stats.updated,
        1,
        "a sidecar that vanished is found by the presence check, stamp or not"
    );
}
