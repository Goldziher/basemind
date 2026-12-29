//! The retrieval lanes of `code_search`.
//!
//! [`retrieve`] dispatches by `lane`: `hybrid` (default) fuses the vector, keyword, and exact-symbol
//! lanes via RRF ([`hybrid_hits`]); `semantic` ([`semantic_hits`]) is vector KNN over the LanceDB
//! `code_chunks` table; `keyword` ([`keyword_hits`]) is native BM25 over the Fjall index. An
//! optional cross-encoder [`rerank_hits`] pass reorders the result. The fetch half,
//! `basemind code chunk`, reads the file's content-addressed `.chunk` sidecar and returns one
//! chunk's body, no LanceDB round-trip (`ops::code_search`).

#![cfg(feature = "code-search")]

use ahash::AHashSet;

use super::filters::Filters;
use super::rev_source::read_query_index;
use super::scope::ChangeScope;
use super::types::refs::{CodeRefsParams, CodeRefsResult};
use super::types::search::{CodeSearchHit, CodeSearchRanking, HitEvidence, LaneUnavailable};
use super::{EngineError, Workspace};
use crate::path::RelPath;
use crate::rerank_seam::RerankControl;
use crate::search::bm25::{bm25_search, bm25_search_within};
use crate::search::exact::exact_lane_chunk_ids;
use crate::search::graph_signals::CallerCounts;
use crate::search::hydrate::ChunkHydrator;
use crate::search::lanes::{Degraded, LaneCause, LaneOutcome};
use crate::search::near::NearScope;
use crate::search::rrf::{
    DEFAULT_RRF_K, FusionLane, LANE_EXACT, LANE_KEYWORD, LANE_VECTOR, WEIGHT_EXACT, WEIGHT_KEYWORD, WEIGHT_VECTOR,
    rrf_fuse_detailed,
};
use crate::search::signals::{self, SignalContribution};
use crate::store::Store;

/// Hydrated hits between two checks of the caller's cancellation.
const HYDRATE_CANCEL_EVERY: usize = 16;

/// [`EngineError::Cancelled`] once `cancelled` says so.
fn stop_if(cancelled: &dyn Fn() -> bool) -> Result<(), EngineError> {
    if cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}

/// Candidates each lane ranks when a `path` or `language` filter is set: the filter keeps the hits
/// it passes among them.
const FILTERED_LANE_DEPTH: usize = 1_000;

/// The contents a `changed` scope's files hold, which the lanes rank within instead of ranking the
/// repository and dropping what falls outside the scope.
struct ScopeContents {
    /// Content hashes in hex, for the keyword and exact lanes.
    set: AHashSet<String>,
    /// The same, sorted, for the vector lane's pre-filter, which asks for them in
    /// [`crate::lance_rows::CODE_LIVE_PREFILTER`]-sized chunks ([`knn_within`]).
    hashes: Vec<String>,
}

impl ScopeContents {
    /// The contents of `scope`'s files that `ws`'s index holds.
    fn of(ws: &Workspace, scope: &ChangeScope) -> Self {
        let store = ws.store_read();
        let set: AHashSet<String> = scope
            .paths()
            .iter()
            .filter_map(|path| store.lookup(path.as_bytes()).map(|entry| entry.hash_hex.clone()))
            .collect();
        let mut hashes: Vec<String> = set.iter().cloned().collect();
        hashes.sort_unstable();
        Self { set, hashes }
    }
}

/// The ranking of `query` over `lane` (default `hybrid`), at most `limit` hits after hydration, each
/// in a file `filters` passes. With a `scope`, the lanes rank within its files' contents, so the
/// answer is the unscoped ranking restricted to the scope; the vector lane asks the store for the
/// scope's contents in [`crate::lance_rows::CODE_LIVE_PREFILTER`]-sized chunks, so a scope of any size
/// is ranked within and no depth is overfetched. With a `near` target, the query vector is pulled
/// toward the target's and hits in its file and direct importers are boosted after every other
/// lane. Stops with [`EngineError::Cancelled`] once `cancelled` says so, checked between the lanes,
/// every [`HYDRATE_CANCEL_EVERY`] hydrated hits and before the rerank: it runs on a blocking thread
/// that abandoning the call does not stop.
#[allow(clippy::too_many_arguments)] // scope and near are independent cuts of one query
pub(super) fn retrieve(
    ws: &Workspace,
    query: String,
    lane: Option<&str>,
    limit: usize,
    filters: &Filters<'_>,
    scope: Option<&ChangeScope>,
    near: Option<&NearScope>,
    cancelled: &dyn Fn() -> bool,
) -> Result<CodeSearchRanking, EngineError> {
    stop_if(cancelled)?;
    let rr = &ws.config.code_search.reranker;
    let (rerank_enabled, rerank_top_k) = (rr.enabled, rr.top_k);
    let fetch_n = if rerank_enabled { limit.max(rerank_top_k) } else { limit };
    let depth = if filters.is_empty() {
        fetch_n
    } else {
        FILTERED_LANE_DEPTH.max(fetch_n)
    };
    let contents = scope.map(|scope| ScopeContents::of(ws, scope));

    let mode = lane.map(str::trim).unwrap_or("hybrid");
    let (seeds, report): (Vec<CodeSearchHit>, LaneReport) = if mode.is_empty() || mode.eq_ignore_ascii_case("hybrid") {
        hybrid_hits(ws, &query, depth, contents.as_ref(), near, cancelled)?
    } else if mode.eq_ignore_ascii_case("semantic") {
        if !ws.config.code_search.embed {
            return Err(embeddings_off_refusal());
        }
        (
            semantic_hits(ws, &query, depth, contents.as_ref(), near, SEMANTIC_MEANWHILE)?,
            LaneReport::ran_only("vector"),
        )
    } else if mode.eq_ignore_ascii_case("keyword") {
        (
            keyword_hits(ws, &query, depth, contents.as_ref())?,
            LaneReport::ran_only("keyword"),
        )
    } else {
        return Err(EngineError::unavailable(format!(
            "`code_search`: unknown lane {mode:?}; expected \"hybrid\", \"semantic\", or \"keyword\""
        )));
    };

    let keep_text = if rerank_enabled {
        rerank_top_k.clamp(1, RERANK_CANDIDATES)
    } else {
        0
    };
    stop_if(cancelled)?;
    let hydrated = hydrate_hits(&ws.store_read(), seeds, fetch_n, keep_text, filters, scope, cancelled)?;

    // The reranker reorders the head of the ranking and drops nothing; a reranker that cannot run
    // leaves the fused order and says why, as a lane that did not run.
    let mut report = report;
    let hits = if rerank_enabled {
        stop_if(cancelled)?;
        let (hits, failure) = rerank_hits(
            ws,
            &query,
            hydrated.hits,
            hydrated.texts,
            &rr.preset,
            &RerankControl::new(cancelled),
        );
        if let Some(reason) = failure {
            report.unavailable.push(LaneUnavailable {
                lane: "rerank".to_string(),
                reason,
            });
        }
        hits
    } else {
        hydrated.hits
    };
    let sr = &ws.config.code_search.signal_rerank;
    let hits = if sr.enabled {
        let counts = caller_counts(ws, &hits);
        signal_rerank(
            hits,
            sr.debug,
            &crate::config::PathRoles::from_scan(&ws.config.scan),
            &counts,
        )
    } else {
        hits
    };
    let hits = match near {
        Some(near) => near_rerank(hits, near),
        None => hits,
    };
    Ok(CodeSearchRanking {
        query: crate::quote::excerpt(&query),
        truncated_reason: (hydrated.omitted > 0).then(|| "stale_chunks".to_string()),
        omitted: hydrated.omitted,
        hits,
        lanes_ran: report.ran.into_iter().map(str::to_string).collect(),
        lanes_unavailable: report.unavailable,
    })
}

/// `hits` with the chunks of one symbol that overlap in a file merged into one hit: the chunks of a
/// long function overlap by a few lines and each ranks on its own. The merged hit is the best-ranked
/// chunk (first in `hits`) with the union of the lines and bytes the chunks cover, at its rank.
pub(super) fn merge_overlapping(hits: Vec<CodeSearchHit>) -> Vec<CodeSearchHit> {
    let mut merged: Vec<CodeSearchHit> = Vec::with_capacity(hits.len());
    for hit in hits {
        let Some(first) = merged.iter().position(|kept| overlaps(kept, &hit)) else {
            merged.push(hit);
            continue;
        };
        absorb(&mut merged[first], hit);
        // The union may now reach later kept hits (a chunk bridging two earlier ones): fold them in
        // too, so the kept hits never overlap. The kept hits did not overlap one another, so every
        // hit the union reaches ranks after `first`, the earliest-ranked, which stays the hit.
        while let Some(offset) = merged[first + 1..]
            .iter()
            .position(|kept| overlaps(kept, &merged[first]))
        {
            let bridged = merged.remove(first + 1 + offset);
            absorb(&mut merged[first], bridged);
        }
    }
    merged
}

/// Whether two chunks are of one symbol of one file and share lines.
fn overlaps(a: &CodeSearchHit, b: &CodeSearchHit) -> bool {
    a.path == b.path
        && a.symbol == b.symbol
        && a.kind == b.kind
        && b.line_start <= a.line_end
        && a.line_start <= b.line_end
}

/// Widen `kept` to the lines and bytes `hit` covers and take the paths `hit` is also at.
fn absorb(kept: &mut CodeSearchHit, hit: CodeSearchHit) {
    kept.line_start = kept.line_start.min(hit.line_start);
    kept.line_end = kept.line_end.max(hit.line_end);
    kept.byte_start = kept.byte_start.min(hit.byte_start);
    kept.byte_end = kept.byte_end.max(hit.byte_end);
    for path in hit.also_at {
        if !kept.also_at.contains(&path) {
            kept.also_at.push(path);
        }
    }
}

/// Why a hybrid search ran without its vector lane when `[code_search] embed` is off.
const EMBEDDINGS_OFF: &str = "embeddings are off: set `[code_search] embed = true` and run `index_rescan`";

/// The refusal of a semantic-only search while `[code_search] embed` is off: there is no vector lane
/// to fall back on, and an empty list would claim it was searched.
fn embeddings_off_refusal() -> EngineError {
    EngineError::unavailable(format!(
        "`code_search` lane \"semantic\": {EMBEDDINGS_OFF}. No search ran; this is not an empty result set. \
         {}",
        SEMANTIC_MEANWHILE.unwrap_or_default()
    ))
}

/// Whether `ranking` may be kept for the pages and repeats that follow: a degraded or empty answer
/// is the one most likely to differ a moment later. A vector lane the configuration turned off is
/// not degraded: turning it on takes an `index_rescan`, which drops the kept rankings.
pub(super) fn is_cacheable(ranking: &CodeSearchRanking) -> bool {
    !ranking.hits.is_empty()
        && ranking
            .lanes_unavailable
            .iter()
            .all(|unavailable| unavailable.lane == "vector" && unavailable.reason == EMBEDDINGS_OFF)
}

/// Hybrid lane: run the vector, keyword, and exact lanes best-effort and fuse their rankings via RRF
/// on the shared `chunk_id` key. Each lane is independent — a lane that is unavailable (no embedder,
/// read-only index) or that a non-identifier query doesn't trigger simply contributes nothing; the
/// query never fails on a single lane. The returned hits carry the fused RRF score in `score`.
fn hybrid_hits(
    ws: &Workspace,
    query: &str,
    limit: usize,
    scope: Option<&ScopeContents>,
    near: Option<&NearScope>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<CodeSearchHit>, LaneReport), EngineError> {
    // A scoped search ranks deeper than 200, so the cap must not fall below `limit`.
    let fuse_limit = limit.saturating_mul(4).min(200).max(limit);

    let mut report = LaneReport::default();

    // `vector_ran` is tracked separately from `vector_ids.is_empty()`: a lane that ran and matched
    // nothing is a real answer, a lane that failed is not, and collapsing the two is how a failed
    // vector lane used to be reported as a complete result. With `embed` off the lane is not
    // degraded — it was never asked to run. ~keep
    let mut vector_ran = false;
    let vector_ids: Vec<String> = if ws.config.code_search.embed {
        match semantic_hits(ws, query, fuse_limit, scope, near, None) {
            Ok(hits) => {
                vector_ran = true;
                report.ran.push("vector");
                hits.into_iter().map(|h| h.chunk_id).collect()
            }
            Err(error) => {
                tracing::debug!(%error, "hybrid: vector lane unavailable — fusing keyword + exact only");
                report.degrade(&["vector"], format!("the vector lane failed ({error})"));
                Vec::new()
            }
        }
    } else {
        // Not a failure, but the caller asked for a hybrid search and is getting a lexical one: a
        // result that silently lacks the vector lane reads as "nothing similar exists".
        report.unavailable.push(LaneUnavailable {
            lane: "vector".to_string(),
            reason: EMBEDDINGS_OFF.to_string(),
        });
        Vec::new()
    };

    stop_if(cancelled)?;
    let lanes = fjall_lanes(ws, query, fuse_limit, true, scope.map(|scope| &scope.set), cancelled)?;
    match &lanes.degraded {
        Some(degraded) => report.degrade(&["keyword", "exact"], degraded.reason.clone()),
        None => report.ran.extend(["keyword", "exact"]),
    }

    // A degraded-lane notice attached to an EMPTY hit list is still a success response, and a
    // caller reads it as "no matches" — the very defect this forward removes. Partial results are
    // only honest when some lane actually ran. ~keep
    if let Some(degraded) = lanes.degraded.as_ref().filter(|_| !vector_ran) {
        let reason = report.reason.clone().unwrap_or_default();
        return Err(lane_refusal(
            degraded.cause,
            format!(
                "`code_search`: no lane could run — {reason}. Nothing was searched; this is not an empty result set."
            ),
        ));
    }
    let keyword_ids: Vec<String> = lanes.keyword.iter().map(|(id, _)| id.clone()).collect();
    let exact_ids = lanes.exact;

    let fused = rrf_fuse_detailed(
        &[
            FusionLane::new(LANE_EXACT, &exact_ids, WEIGHT_EXACT),
            FusionLane::new(LANE_VECTOR, &vector_ids, WEIGHT_VECTOR),
            FusionLane::new(LANE_KEYWORD, &keyword_ids, WEIGHT_KEYWORD),
        ],
        DEFAULT_RRF_K,
    );

    // Every fused id is kept, not `limit` of them: hydration drops ids no file holds any more and
    // fills the page from the ones after them.
    let mut hits = Vec::with_capacity(fused.len());
    for fh in fused {
        let mut hit = seed(fh.chunk_id);
        hit.score = Some(fh.score);
        hit.matched_lanes = fh.lane_ranks.iter().map(|(name, _)| name.to_string()).collect();
        for (name, rank) in &fh.lane_ranks {
            match *name {
                LANE_EXACT => hit.exact_rank = Some(*rank),
                LANE_VECTOR => hit.vector_rank = Some(*rank),
                LANE_KEYWORD => hit.keyword_rank = Some(*rank),
                _ => {}
            }
        }
        hits.push(hit);
    }
    Ok((hits, report))
}

/// Which lanes did not run, and why — reported on the response so a caller can tell a partial
/// result from a complete one. Empty means every lane the config asked for ran.
#[derive(Default)]
struct LaneReport {
    /// Lanes that produced a ranking (possibly empty) for this query.
    ran: Vec<&'static str>,
    /// Lanes that did not run, each with its own reason.
    unavailable: Vec<LaneUnavailable>,
    reason: Option<String>,
}

impl LaneReport {
    /// The report of a single-lane query, whose one lane either ran or failed the call.
    fn ran_only(lane: &'static str) -> Self {
        Self {
            ran: vec![lane],
            ..Self::default()
        }
    }

    /// Record `lanes` as degraded. Reasons accumulate, because more than one lane can fail for
    /// different causes in the same query and collapsing them would hide one.
    fn degrade(&mut self, lanes: &[&'static str], reason: String) {
        self.unavailable.extend(lanes.iter().map(|lane| LaneUnavailable {
            lane: (*lane).to_string(),
            reason: reason.clone(),
        }));
        self.reason = Some(match self.reason.take() {
            Some(existing) => format!("{existing}; {reason}"),
            None => reason,
        });
    }
}

/// The error for lanes that did not run, on a call that has no other lane to answer with: busy while
/// another process holds the index, unavailable until a rescan rebuilds it.
fn lane_refusal(cause: LaneCause, message: String) -> EngineError {
    match cause {
        LaneCause::Held => EngineError::Busy(message),
        LaneCause::RescanOwed => EngineError::Unavailable(message),
    }
}

/// Run the keyword (BM25) + exact (symbol-name) lanes over this session's index. Stops with
/// [`EngineError::Cancelled`] between the two once `cancelled` says so.
///
/// Both lanes read fjall, whose directory lock is exclusive, so a session that holds no index (a CLI
/// command or a second `serve` beside a writer, with no daemon) cannot run them: the outcome names
/// why and the fix ([`Degraded::unreachable`]). A daemon-hosted session borrows the pool writer's
/// index handle, so it runs them like a writer. ~keep
fn fjall_lanes(
    ws: &Workspace,
    query: &str,
    limit: usize,
    want_exact: bool,
    within: Option<&AHashSet<String>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<LaneOutcome, EngineError> {
    let rescan_owed = {
        let store = ws.store_read();
        if let Some(db) = read_query_index(&store, "code_search")? {
            let ranked = match within {
                Some(allow) => bm25_search_within(&*db, query, limit, allow),
                None => bm25_search(&*db, query, limit),
            };
            let keyword = ranked.into_iter().map(|hit| (hit.chunk_id, hit.score)).collect();
            let exact = if want_exact {
                stop_if(cancelled)?;
                // A scoped search keeps only the definitions in the scope, so the symbol scan runs as
                // deep as a filtered search ranks: the cap must not fill with definitions elsewhere.
                let scan = if within.is_some() {
                    limit.max(FILTERED_LANE_DEPTH)
                } else {
                    limit
                };
                exact_lane_chunk_ids(&store, &*db, query, scan, within)
            } else {
                Vec::new()
            };
            return Ok(LaneOutcome {
                keyword,
                exact,
                degraded: None,
            });
        }
        store.rescan_owed()
    };
    Ok(Degraded::unreachable(rescan_owed).into())
}

/// What a semantic-only `code_search` can do while the vector store is unavailable.
const SEMANTIC_MEANWHILE: Option<&str> = Some(
    "Meanwhile `lane: \"keyword\"` searches without it, and `lane: \"hybrid\"` runs the keyword and exact \
     lanes and names the vector lane in `lanes_unavailable`.",
);

/// Semantic lane: embed the query and run vector KNN over the LanceDB `code_chunks` table, restricted
/// to the contents this view's file map names (the table is the repository group's). Each hit
/// carries an L2 `distance` (lower = closer) and no BM25 `score`. A change scope is named to the
/// store in [`crate::lance_rows::CODE_LIVE_PREFILTER`]-sized chunks and the per-chunk rankings merged,
/// so a scope of any size is ranked within. `near` pulls the query vector toward the target's
/// signature and doc; a target that cannot be embedded leaves the query vector alone. A vector
/// store that is unavailable is refused, ending with `meanwhile`.
fn semantic_hits(
    ws: &Workspace,
    query: &str,
    limit: usize,
    scope: Option<&ScopeContents>,
    near: Option<&NearScope>,
    meanwhile: Option<&str>,
) -> Result<Vec<CodeSearchHit>, EngineError> {
    let embedding = query_embedding(ws, query, near)?;
    backend_hits(ws, embedding, limit, scope, meanwhile)
}

/// The query's vector, pulled [`crate::search::near::TARGET_WEIGHT`] of the way toward `near`'s
/// text when one is given and can be embedded; a target that cannot be embedded leaves it alone.
fn query_embedding(ws: &Workspace, query: &str, near: Option<&NearScope>) -> Result<Vec<f32>, EngineError> {
    let query = ws.embed_query(query)?;
    let Some(near) = near else {
        return Ok(query);
    };
    let Ok(target) = ws.embed_target(&near.text) else {
        tracing::debug!("near: target text could not be embedded; ranking on the query vector alone");
        return Ok(query);
    };
    Ok(crate::search::near::combined(query, &target))
}

/// The contents a vector query names to the store: a change scope's own, else the view's live
/// contents when the view fits [`crate::lance_rows::CODE_LIVE_PREFILTER`]. `None` leaves the query
/// unnamed, and the caller's hydration then drops a hit no live file holds.
fn vector_live<'a>(
    scope: Option<&'a ScopeContents>,
    view_contents: Option<Vec<String>>,
) -> Option<std::borrow::Cow<'a, [String]>> {
    match scope {
        Some(scope) => Some(std::borrow::Cow::Borrowed(scope.hashes.as_slice())),
        None => view_contents.map(std::borrow::Cow::Owned),
    }
}

/// KNN over `contents` in [`crate::lance_rows::CODE_LIVE_PREFILTER`]-sized chunks, merged best-first and
/// cut to `limit`: the union of each chunk's top `limit` holds the true top `limit` of the whole
/// set, so a scope larger than one vector query can name still ranks within itself.
///
/// Each merge sorts, deduplicates by chunk id and truncates to `limit`, so the window stays at most
/// two pages however many chunks the scope spans instead of retaining every chunk's page. The
/// backend's own lane cuts the same way ([`backend_hits`]); the tests drive this one directly.
#[cfg_attr(not(test), allow(dead_code, reason = "the lane under test drives it directly"))]
fn knn_within(
    contents: &[String],
    limit: usize,
    mut search: impl FnMut(&[String], usize) -> Result<Vec<crate::lance_rows::CodeChunkHit>, EngineError>,
) -> Result<Vec<crate::lance_rows::CodeChunkHit>, EngineError> {
    if contents.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut hits: Vec<crate::lance_rows::CodeChunkHit> = Vec::new();
    for chunk in contents.chunks(crate::lance_rows::CODE_LIVE_PREFILTER) {
        hits.extend(search(chunk, limit)?);
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        // A store that returns a row twice must not take two page slots; chunk contents are
        // disjoint, so an id repeats only across a repeated response.
        hits.dedup_by(|a, b| a.chunk_id == b.chunk_id);
        hits.truncate(limit);
    }
    Ok(hits)
}

/// Pointer seeds for the vector lane's rows. A row's own path and metadata are not used: the chunk
/// and its live paths are resolved by `hydrate_hits`, like every other lane's.
fn semantic_seeds(hits: Vec<crate::vector_backend::VectorHit>) -> Vec<CodeSearchHit> {
    hits.into_iter()
        .map(|hit| {
            let mut seed = seed(hit.key.0);
            // The backend's score is higher-is-better; the local lane's L2 distance is its
            // negation.
            seed.distance = Some(-hit.score);
            seed
        })
        .collect()
}

/// The vector lane through the workspace's [`crate::vector_backend::VectorBackend`]: the rows are
/// keyed by chunk id, so the hydration that follows is the local store's. The live-content
/// pre-filter is the filter's parents, named below [`crate::lance_rows::CODE_LIVE_PREFILTER`] and left
/// to hydration above it, exactly as the local lane does.
fn backend_hits(
    ws: &Workspace,
    embedding: Vec<f32>,
    limit: usize,
    scope: Option<&ScopeContents>,
    meanwhile: Option<&str>,
) -> Result<Vec<CodeSearchHit>, EngineError> {
    let refused = |error: crate::scan_retrieval::RetrievalError| {
        let mut message = format!("`code_search`: the vector backend failed ({error})");
        if let Some(meanwhile) = meanwhile {
            message.push(' ');
            message.push_str(meanwhile);
        }
        EngineError::unavailable(message)
    };
    let backend = ws.vector_backend()?;
    let ns = ws.vector_namespace()?;
    let view_contents = scope
        .is_none()
        .then(|| {
            ws.store_read()
                .live_content_hashes(crate::lance_rows::CODE_LIVE_PREFILTER)
        })
        .flatten();
    let Some(live) = vector_live(scope, view_contents) else {
        let hits = backend
            .nearest(
                &ns,
                crate::vector_backend::Collection::Code,
                &embedding,
                &crate::vector_backend::Filter::default(),
                limit,
            )
            .map_err(refused)?;
        return Ok(semantic_seeds(hits));
    };
    // A scope larger than one vector query can name is ranked in [`crate::lance_rows::CODE_LIVE_PREFILTER`]
    // sized chunks and merged best-first, exactly as the local lane does.
    let mut hits: Vec<crate::vector_backend::VectorHit> = Vec::new();
    for chunk in live.chunks(crate::lance_rows::CODE_LIVE_PREFILTER) {
        let filter = crate::vector_backend::Filter {
            parents: Some(chunk.iter().cloned().map(crate::vector_backend::RowKey).collect()),
            ..crate::vector_backend::Filter::default()
        };
        hits.extend(
            backend
                .nearest(&ns, crate::vector_backend::Collection::Code, &embedding, &filter, limit)
                .map_err(refused)?,
        );
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
        hits.dedup_by(|a, b| a.key == b.key);
        hits.truncate(limit);
    }
    Ok(semantic_seeds(hits))
}

/// Keyword lane: native BM25 over the Fjall index, hydrating each ranked `chunk_id` into a pointer.
/// Each hit carries a BM25 `score` (higher = better) and no `distance`. Refused, never an empty vec,
/// when this session cannot read the index.
fn keyword_hits(
    ws: &Workspace,
    query: &str,
    limit: usize,
    scope: Option<&ScopeContents>,
) -> Result<Vec<CodeSearchHit>, EngineError> {
    let lanes = fjall_lanes(ws, query, limit, false, scope.map(|scope| &scope.set), &|| false)?;
    // `lane: "keyword"` has no other lane to fall back on, so a degraded read is a hard error. There
    // is no honest partial here — an empty list would claim the BM25 index was searched. ~keep
    if let Some(Degraded { reason, cause }) = lanes.degraded {
        return Err(lane_refusal(
            cause,
            format!(
                "`code_search` lane \"keyword\": the BM25 index cannot be read here: {reason}. No search ran; this \
             is not an empty result set."
            ),
        ));
    }
    let mut hits = Vec::with_capacity(lanes.keyword.len());
    for (rank, (chunk_id, score)) in lanes.keyword.into_iter().enumerate() {
        let mut ch = seed(chunk_id);
        ch.score = Some(score);
        // Provenance has to be set here too, or a keyword-only hit comes back claiming no lane
        // matched it. ~keep
        ch.matched_lanes = vec![LANE_KEYWORD.to_string()];
        ch.keyword_rank = u32::try_from(rank + 1).ok();
        hits.push(ch);
    }
    Ok(hits)
}

/// A ranked chunk id with nothing resolved yet; [`hydrate_hits`] fills in the rest.
fn seed(chunk_id: String) -> CodeSearchHit {
    CodeSearchHit {
        path: String::new(),
        also_at: Vec::new(),
        chunk_id,
        symbol: String::new(),
        kind: String::new(),
        lang: String::new(),
        line_start: 0,
        line_end: 0,
        byte_start: 0,
        byte_end: 0,
        distance: None,
        score: None,
        rerank_score: None,
        matched_lanes: Vec::new(),
        keyword_rank: None,
        vector_rank: None,
        exact_rank: None,
        signals: None,
        evidence: None,
        snippet: None,
    }
}

/// The first `limit` resolvable hits of a ranking, the bodies of the first `keep_text` of them for
/// the reranker, and how many ranked chunks were dropped.
struct Hydrated {
    hits: Vec<CodeSearchHit>,
    texts: Vec<String>,
    omitted: usize,
}

/// Resolve ranked seeds into hits, in rank order: the chunk's metadata comes from its sidecar
/// (decoded once per content hash), `path` and `also_at` from the view's file map now, keeping the
/// paths `filters` passes and, with a `scope`, only those in its files. A chunk no indexed file holds
/// is dropped and counted; one held only by files the filters or the scope leave out is dropped
/// silently; an id ranked twice (one vector row per copy of a file) keeps its first rank.
/// Stops with [`EngineError::Cancelled`] once `cancelled` says so, checked every
/// [`HYDRATE_CANCEL_EVERY`] seeds.
fn hydrate_hits(
    store: &Store,
    seeds: Vec<CodeSearchHit>,
    limit: usize,
    keep_text: usize,
    filters: &Filters<'_>,
    scope: Option<&ChangeScope>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Hydrated, EngineError> {
    let mut hydrator = ChunkHydrator::new(store);
    hydrator.resolve_paths(seeds.iter().map(|s| s.chunk_id.as_str()));
    let mut seen: AHashSet<String> = AHashSet::with_capacity(seeds.len());
    let mut out = Hydrated {
        hits: Vec::with_capacity(seeds.len().min(limit)),
        texts: Vec::new(),
        omitted: 0,
    };
    for (at, mut hit) in seeds.into_iter().enumerate() {
        if out.hits.len() >= limit {
            break;
        }
        if at % HYDRATE_CANCEL_EVERY == 0 {
            stop_if(cancelled)?;
        }
        if seen.contains(hit.chunk_id.as_str()) {
            continue;
        }
        let live = hydrator.paths(&hit.chunk_id);
        if live.is_empty() {
            out.omitted += 1;
            continue;
        }
        let mut kept = live.iter().filter(|path| {
            super::changed::admits(scope, &RelPath::from(path.as_str()))
                && (filters.is_empty()
                    || store
                        .lookup(path.as_bytes())
                        .is_some_and(|entry| filters.passes(path.as_bytes(), &entry.language)))
        });
        let Some(path) = kept.next() else {
            continue;
        };
        let (path, also_at): (String, Vec<String>) = (path.clone(), kept.cloned().collect());
        let Some(chunk) = hydrator.chunk(&hit.chunk_id) else {
            out.omitted += 1;
            continue;
        };
        hit.path = path;
        hit.also_at = also_at;
        hit.symbol = chunk.symbol.clone().unwrap_or_default();
        hit.kind = chunk.kind.clone().unwrap_or_default();
        hit.lang.clone_from(&chunk.lang);
        hit.line_start = chunk.line_start;
        hit.line_end = chunk.line_end;
        hit.byte_start = chunk.byte_start;
        hit.byte_end = chunk.byte_end;
        if out.hits.len() < keep_text {
            out.texts.push(chunk.text.clone());
        }
        seen.insert(hit.chunk_id.clone());
        out.hits.push(hit);
    }
    Ok(out)
}

/// Leading hits whose call sites the in-degree signal counts: each costs one pinned `code_refs` query.
const GRAPH_SIGNAL_HITS: usize = 20;

/// Call sites read per counted hit; a definition called more often than this counts as this many.
const GRAPH_SIGNAL_SITES: u32 = 100;

/// The call sites of each of `hits`, counted by resolution, for the in-degree signal. Only a leading
/// definition hit is counted; any other hit, and a hit whose callers cannot be read (an index with no
/// resolution facts for its language), counts as called by nothing, so the signal leaves it where
/// the other signals put it.
fn caller_counts(ws: &Workspace, hits: &[CodeSearchHit]) -> Vec<CallerCounts> {
    hits.iter()
        .enumerate()
        .map(|(rank, hit)| {
            let counted =
                rank < GRAPH_SIGNAL_HITS && !hit.symbol.is_empty() && signals::definition_bias(&hit.kind) > 0.0;
            if counted {
                callers_of(ws, hit).unwrap_or_default()
            } else {
                CallerCounts::default()
            }
        })
        .collect()
}

/// The call sites `code_refs` pins to the definition `hit` holds, counted by how each resolved.
fn callers_of(ws: &Workspace, hit: &CodeSearchHit) -> Option<CallerCounts> {
    let params: CodeRefsParams = serde_json::from_value(serde_json::json!({
        "name": hit.symbol,
        "relation": "callers",
        "path": hit.path,
        "line": hit.line_start,
        "limit": GRAPH_SIGNAL_SITES,
    }))
    .ok()?;
    let CodeRefsResult::Callers(answer) = ws.code_refs(params).ok()? else {
        return None;
    };
    let mut counts = CallerCounts::default();
    for site in &answer.hits {
        counts.add(site.resolution.as_str());
    }
    Some(counts)
}

/// `hits` reordered by the pure signals of [`crate::search::signals`], nothing dropped; each hit
/// carries its contribution when `debug`. `counts` holds each hit's call sites, in `hits` order; a
/// hit past its end is counted as called by nothing.
fn signal_rerank(
    hits: Vec<CodeSearchHit>,
    debug: bool,
    roles: &crate::config::PathRoles,
    counts: &[CallerCounts],
) -> Vec<CodeSearchHit> {
    let contributions: Vec<SignalContribution> = hits
        .iter()
        .enumerate()
        .map(|(index, hit)| {
            SignalContribution::of(&hit.path, &hit.kind, roles)
                .with_callers(counts.get(index).copied().unwrap_or_default())
        })
        .collect();
    let totals: Vec<f32> = contributions.iter().map(SignalContribution::total).collect();
    let mut slots: Vec<Option<CodeSearchHit>> = hits.into_iter().map(Some).collect();
    signals::reordered(&totals)
        .into_iter()
        .filter_map(|index| {
            let mut hit = slots[index].take()?;
            hit.signals = debug.then_some(contributions[index]);
            Some(hit)
        })
        .collect()
}

/// `hits` reordered by the `near` boost of [`NearScope`], nothing dropped: a hit in the target's
/// file moves [`crate::search::near::SAME_FILE_BOOST`] positions up, one in a direct importer
/// [`crate::search::near::IMPORTER_BOOST`], and each carries the boost it earned as `evidence`.
fn near_rerank(hits: Vec<CodeSearchHit>, near: &NearScope) -> Vec<CodeSearchHit> {
    let boosts: Vec<f32> = hits.iter().map(|hit| near.boost_of(&hit.path)).collect();
    if boosts.iter().all(|boost| *boost == 0.0) {
        return hits;
    }
    let mut slots: Vec<Option<CodeSearchHit>> = hits.into_iter().map(Some).collect();
    signals::reordered(&boosts)
        .into_iter()
        .filter_map(|index| {
            let mut hit = slots[index].take()?;
            hit.evidence = near
                .evidence_for(&hit.path)
                .map(|near| HitEvidence { near: Some(near) });
            Some(hit)
        })
        .collect()
}

/// Most fused hits the reranker scores; the rest keep their fused order after them.
const RERANK_CANDIDATES: usize = 50;

/// Reorder the first hits, one per body in `texts` (at most [`RERANK_CANDIDATES`]), by the
/// cross-encoder, the rest following in fused order. Nothing is dropped. A failure, or an answer naming
/// an index outside the candidates, returns the hits as they came, with the reason.
fn rerank_hits(
    ws: &Workspace,
    query: &str,
    mut hits: Vec<CodeSearchHit>,
    texts: Vec<String>,
    preset: &str,
    control: &RerankControl<'_>,
) -> (Vec<CodeSearchHit>, Option<String>) {
    if hits.is_empty() || texts.is_empty() {
        return (hits, None);
    }
    let candidates = texts.len().min(hits.len());
    let bodies: Vec<&str> = texts.iter().map(String::as_str).collect();
    let reranker = ws.reranker_for(preset);
    let scored = match reranker.rerank(query, &bodies[..candidates], candidates, control) {
        Ok(scored) => scored,
        Err(error) => return (hits, Some(error.to_string())),
    };
    if let Some(&(bad, _)) = scored.iter().find(|&&(index, _)| index >= candidates) {
        return (
            hits,
            Some(format!("the reranker returned index {bad} of {candidates} candidates")),
        );
    }
    let mut head: Vec<Option<CodeSearchHit>> = hits.drain(..candidates).map(Some).collect();
    let mut reordered = Vec::with_capacity(candidates);
    for &(index, score) in &scored {
        if let Some(mut hit) = head.get_mut(index).and_then(Option::take) {
            hit.rerank_score = Some(score);
            reordered.push(hit);
        }
    }
    reordered.extend(head.into_iter().flatten());
    reordered.append(&mut hits);
    (reordered, None)
}

#[cfg(test)]
#[path = "code_search_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "code_search_scope_tests.rs"]
mod scope_tests;

#[cfg(test)]
#[path = "code_search_rerank_tests.rs"]
mod rerank_tests;

#[cfg(test)]
#[path = "code_search_near_tests.rs"]
mod near_tests;
