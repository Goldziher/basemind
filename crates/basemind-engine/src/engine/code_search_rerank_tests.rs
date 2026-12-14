//! The rerank stage of `code_search` runs the workspace's [`Reranker`]: a host's own scores the
//! hits, and [`NoReranker`] leaves the fused order and says the stage was skipped.

use std::sync::Arc;

use super::tests::{UNFILTERED, keyword_seeds, read_only_workspace, scanned};
use super::*;
use crate::rerank_seam::{NoReranker, RerankControl, Reranker};
use crate::scan_retrieval::RetrievalError;

const PRESET: &str = "bge-reranker-base";

/// Ranks the documents in reverse order, the last one best.
#[derive(Debug)]
struct Reverse;

impl Reranker for Reverse {
    fn rerank(
        &self,
        _query: &str,
        docs: &[&str],
        top: usize,
        _control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        Ok((0..docs.len().min(top))
            .rev()
            .map(|index| (index, f32::from(u8::try_from(index).unwrap())))
            .collect())
    }
}

fn two_hits() -> (Workspace, Vec<CodeSearchHit>, Vec<String>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// Retry a failed upload with backoff.\npub fn retry_upload(n: u32) -> u32 {\n    n * 2\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.rs"),
        "/// Retry an upload after a timeout.\npub fn retry_after_timeout(n: u32) -> u32 {\n    n + 7\n}\n",
    )
    .unwrap();
    let store = scanned(dir.path());
    let seeds = keyword_seeds(&store, "retry upload");
    let hydrated = hydrate_hits(&store, seeds, 10, 10, &UNFILTERED, None, &|| false).expect("hydrated");
    let workspace = read_only_workspace(store, dir.path());
    (workspace, hydrated.hits, hydrated.texts, dir)
}

fn ids(hits: &[CodeSearchHit]) -> Vec<String> {
    hits.iter().map(|hit| hit.chunk_id.clone()).collect()
}

#[test]
fn a_host_reranker_reorders_the_hits() {
    let (workspace, hits, texts, _dir) = two_hits();
    assert!(hits.len() >= 2, "the fixture ranks two chunks");
    let mut expected = ids(&hits);
    expected.reverse();
    assert!(workspace.set_reranker(Arc::new(Reverse)));

    let (reranked, failure) = rerank_hits(&workspace, "retry upload", hits, texts, PRESET, &RerankControl::none());

    assert_eq!(failure, None);
    assert_eq!(ids(&reranked), expected);
    assert!(reranked.iter().all(|hit| hit.rerank_score.is_some()));
}

#[test]
fn no_reranker_keeps_the_fused_order_and_reports_the_skip() {
    let (workspace, hits, texts, _dir) = two_hits();
    let fused = ids(&hits);
    assert!(workspace.set_reranker(Arc::new(NoReranker)));

    let (kept, failure) = rerank_hits(&workspace, "retry upload", hits, texts, PRESET, &RerankControl::none());

    assert_eq!(ids(&kept), fused);
    assert!(kept.iter().all(|hit| hit.rerank_score.is_none()));
    assert!(failure.is_some_and(|reason| reason.contains("skipped")));
}

/// One token per byte.
#[derive(Debug)]
struct PerByte;

impl crate::engine::tokens::TokenEstimate for PerByte {
    fn estimate_bytes(&self, bytes: u64) -> u64 {
        bytes
    }
}

fn engine_with_seams() -> (crate::engine::Engine, tempfile::TempDir) {
    let home = tempfile::tempdir().expect("data home");
    let config = crate::config::engine::EngineConfig::new(crate::data_root::DataRoot::new(home.path()));
    let engine = crate::engine::Engine::builder()
        .config(config)
        .reranker(Arc::new(Reverse))
        .token_estimate(Arc::new(PerByte))
        .build()
        .expect("engine");
    (engine, home)
}

#[test]
fn an_engine_reranker_applies_to_a_workspace_opened_under_it() {
    let (engine, _home) = engine_with_seams();
    let (workspace, hits, texts, _dir) = two_hits();
    let mut expected = ids(&hits);
    expected.reverse();
    engine.equip(&workspace);

    let (reranked, failure) = rerank_hits(&workspace, "retry upload", hits, texts, PRESET, &RerankControl::none());

    assert_eq!(failure, None);
    assert_eq!(ids(&reranked), expected);
}

#[test]
fn an_engine_token_estimate_applies_to_a_workspace_opened_under_it() {
    let (engine, _home) = engine_with_seams();
    let (workspace, _hits, _texts, _dir) = two_hits();
    assert_eq!(
        workspace.token_estimate().estimate_bytes(100),
        25,
        "bytes / 4 until equipped"
    );
    engine.equip(&workspace);
    assert_eq!(workspace.token_estimate().estimate_bytes(100), 100);
}

/// Answers one valid index and one past the candidates.
#[derive(Debug)]
struct OutOfRange;

impl Reranker for OutOfRange {
    fn rerank(
        &self,
        _query: &str,
        docs: &[&str],
        _top: usize,
        _control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        Ok(vec![(docs.len() - 1, 0.9), (docs.len() + 5, 0.1)])
    }
}

#[test]
fn an_index_outside_the_candidates_keeps_the_fused_order_and_reports_the_reason() {
    let (workspace, hits, texts, _dir) = two_hits();
    let fused = ids(&hits);
    assert!(workspace.set_reranker(Arc::new(OutOfRange)));

    let (kept, failure) = rerank_hits(&workspace, "retry upload", hits, texts, PRESET, &RerankControl::none());

    assert_eq!(ids(&kept), fused);
    assert!(kept.iter().all(|hit| hit.rerank_score.is_none()));
    assert!(failure.is_some_and(|reason| reason.contains("returned index")));
}
