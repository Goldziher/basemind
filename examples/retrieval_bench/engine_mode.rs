//! The engine's own store as the benchmark's subject (ADR-0065, #854): scan a real repository and
//! rank the semantic lane, once with this build's LanceDB store and once with the `semantic`
//! helper's.
//!
//! Unlike the arms A/B/C, which measure stores over the synthetic corpus, this asks the question
//! the ADR's acceptance needs: does the helper rank the same rows the same way, and at what p50.
//! The store is chosen the way a deployment chooses it — `BASEMIND_COMPONENT_VECTOR_STORE=1` with a
//! `semantic` component installed — so a comparison is two runs over one repository and one query
//! file, and the run reports which store answered.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use basemind::api::{DataRoot, Engine, EngineConfig, Workspace, WorkspaceSpec};
use basemind::engine::types::search::CodeSearchParams;
use basemind::scanner::EmbedMode;
use basemind::store_layout::DATA_HOME_ENV;
use basemind::vector_seam::{VectorHostRequest, host_backend};
use basemind::workspace_id::GroupId;
use serde_json::{Value, json};

/// The engine over the data home `BASEMIND_DATA_HOME` names, like the binary resolves it, so a run
/// never indexes into the machine's default home by accident. Unset means the platform default.
fn engine() -> Result<Engine> {
    let mut config = EngineConfig::default();
    if let Some(home) = std::env::var_os(DATA_HOME_ENV).filter(|value| !value.is_empty()) {
        let home = std::path::absolute(&home).unwrap_or_else(|_| home.clone().into());
        config.data_root = DataRoot::new(home);
    }
    Engine::new(config).map_err(|error| anyhow::anyhow!("engine: {error}"))
}

/// Run one scan and one timed pass over the queries in `queries`.
pub fn run(repo: &Path, queries: &Path, hits: usize) -> Result<()> {
    let asked: Vec<String> = std::fs::read_to_string(queries)
        .with_context(|| format!("read {}", queries.display()))?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect();
    if asked.is_empty() {
        bail!(
            "{} holds no queries (one per line, `#` for a comment)",
            queries.display()
        );
    }

    // The seams the binary installs: the vector factory answers only for a workspace whose
    // `[components]` allows the helper and whose environment asks for it.
    basemind::components::wire::install();
    let engine = engine()?;
    let workspace = Workspace::open(&engine, WorkspaceSpec::path(repo))
        .with_context(|| format!("open {} as a workspace", repo.display()))?;
    let group = GroupId::from_root(repo);
    let backend = if host_backend(&VectorHostRequest {
        root: repo,
        group: &group,
    })
    .is_some()
    {
        "component"
    } else {
        "bundled"
    };

    let started = Instant::now();
    let report = workspace
        .rescan(None, EmbedMode::Inline, false)
        .map_err(|error| anyhow::anyhow!("scan: {error}"))?;
    println!(
        "{}",
        json!({"kind": "scan", "backend": backend, "seconds": started.elapsed().as_secs_f64(),
               "scanned": report.stats.scanned, "updated": report.stats.updated,
               "docs_indexed": report.stats.docs_indexed})
    );

    let mut latencies: Vec<f64> = Vec::with_capacity(asked.len());
    for query in &asked {
        let params: CodeSearchParams = serde_json::from_value(json!({
            "query": query, "lane": "semantic", "limit": hits,
        }))
        .expect("the semantic lane's parameters");
        let started = Instant::now();
        let answer = workspace
            .code_search(params, &|| false)
            .map_err(|error| anyhow::anyhow!("code_search({query}): {error}"))?;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1e3;
        latencies.push(elapsed_ms);
        let ranked: Vec<Value> = answer
            .ranking
            .hits
            .iter()
            .enumerate()
            .map(|(rank, hit)| {
                json!({"rank": rank + 1, "chunk": hit.chunk_id, "path": hit.path,
                       "line": hit.line_start, "distance": hit.distance})
            })
            .collect();
        println!(
            "{}",
            json!({"kind": "query", "backend": backend, "query": query, "ms": elapsed_ms,
                   "lanes_ran": answer.ranking.lanes_ran,
                   "lanes_unavailable": answer.ranking.lanes_unavailable,
                   "hits": ranked})
        );
    }

    latencies.sort_by(f64::total_cmp);
    println!(
        "{}",
        json!({"kind": "summary", "backend": backend, "queries": latencies.len(),
               "p50_ms": percentile(&latencies, 50.0), "p95_ms": percentile(&latencies, 95.0)})
    );
    Ok(())
}

/// Nearest-rank percentile of a sorted list.
fn percentile(sorted: &[f64], percent: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (percent / 100.0 * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}
