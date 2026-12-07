//! End-to-end smoke test for the semantic code-search tier (`code semantic` + `code chunk`).
//!
//! Gated on `feature = "code-search"`. Drives the real `basemind` binary: scan a tiny fixture
//! (which chunks + embeds source), then `code semantic` and `code chunk` over the CLI — the same
//! tool code an MCP client dispatches.
//!
//! The embedding model downloads on first use. When it is unavailable (offline CI, cold grammar),
//! the scan still succeeds but produces no vectors, so `code semantic` yields no hits or errors —
//! the test then fails unless `BASEMIND_TEST_ALLOW_NO_EMBEDDER` allows the skip
//! (`basemind::testing::unavailable`).
//!
//! These invocations were left on the removed `basemind query …` group by the nine-domain
//! consolidation. Because the whole file is `code-search`-gated and that feature is in no default
//! test run, the breakage stayed invisible: two tests failed the moment the feature was switched on
//! and a third "passed" only by taking its offline-SKIP branch on an unrecognized-subcommand error.
//! Same shape as the stale `find_implementations` call sites formerly in `tests/harden.rs`. ~keep
#![cfg(feature = "code-search")]

use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_basemind")
}

/// Mark a tempdir as a project so the workspace-root guard (issue #62) admits it.
///
/// These tests drive the real binary, so `basemind scan` gates on the guard: a bare tempdir is
/// neither a git repository nor a directory holding `basemind.toml`, and is refused. The sibling
/// tests below already carry a `basemind.toml` for their own config, which is why only the two
/// that did not were refused. An empty marker leaves every default in place, so the chunker and
/// embedder behave exactly as they did before the guard existed.
fn mark_project(root: &std::path::Path) {
    std::fs::write(root.join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("write project marker");
}

/// The fixture: one documented function + a struct, so the chunker emits at least one symbol
/// chunk whose doc + signature make it a strong semantic match for the query below.
const FIXTURE: &str = "/// Parse a configuration file's text into a typed Config value.\n\
pub fn parse_config(text: &str) -> Config {\n\
\x20   let _ = text;\n\
\x20   Config { name: String::new() }\n\
}\n\
\n\
pub struct Config {\n\
\x20   pub name: String,\n\
}\n";

#[test]
fn search_code_finds_chunk_then_get_chunk_fetches_body() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    mark_project(root);
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");

    let scan = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn scan");
    assert!(
        scan.status.success(),
        "basemind scan failed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    let out = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "semantic", "parse a configuration file into a struct"])
        .output()
        .expect("spawn search-code");
    if !out.status.success() {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_EMBEDDER",
            &format!(
                "search-code errored (embedder unavailable?): {}",
                String::from_utf8_lossy(&out.stderr)
            ),
        );
        return;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value = match serde_json::from_str(&stdout) {
        Ok(v) => v,
        Err(e) => {
            basemind::testing::unavailable(
                "BASEMIND_TEST_ALLOW_NO_EMBEDDER",
                &format!("search-code produced non-JSON output ({e}): {stdout}"),
            );
            return;
        }
    };
    let hits = value.get("hits").and_then(|h| h.as_array());
    let Some(hits) = hits else {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_EMBEDDER",
            &format!("search-code response has no `hits` array: {value}"),
        );
        return;
    };
    if hits.is_empty() {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_EMBEDDER",
            "search-code found nothing (grammar cold or embedder offline?)",
        );
        return;
    }

    let top = &hits[0];
    assert_eq!(
        top.get("path").and_then(|p| p.as_str()),
        Some("lib.rs"),
        "top hit must point at the only indexed file: {top}"
    );
    let chunk_id = top
        .get("chunk_id")
        .and_then(|c| c.as_str())
        .expect("hit carries a chunk_id pointer");
    assert!(
        chunk_id.contains(':'),
        "chunk_id is content-addressed `<hash>:<ordinal>`: {chunk_id}"
    );

    let gc = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "chunk", "lib.rs", "--chunk-id", chunk_id])
        .output()
        .expect("spawn get-chunk");
    assert!(
        gc.status.success(),
        "get-chunk failed: {}",
        String::from_utf8_lossy(&gc.stderr)
    );
    let gv: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&gc.stdout)).expect("get-chunk emits JSON");
    let text = gv.get("text").and_then(|t| t.as_str()).unwrap_or("");
    assert!(!text.is_empty(), "get_chunk must return a non-empty body: {gv}");
    assert_eq!(
        gv.get("chunk_id").and_then(|c| c.as_str()),
        Some(chunk_id),
        "get_chunk echoes the requested chunk_id"
    );
}

/// Regression test for the stale-sidecar / re-chunk guard.
///
/// Before the fix, an `Unchanged` early-return in the scanner skipped chunking when the
/// `.chunk.msgpack` sidecar was absent but the content hash was unchanged (e.g. code-search was
/// enabled after a prior scan). The fix forces a re-chunk when `should_chunk` is on and the
/// sidecar is missing, even when the file content is identical to the stored blob.
#[test]
fn stale_sidecar_rechunked_when_content_unchanged() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    mark_project(root);
    let fixture = format!("{FIXTURE}\n// stale-sidecar-rechunk-marker\n");
    std::fs::write(root.join("lib.rs"), &fixture).expect("write fixture");
    let stem = content_stem(fixture.as_bytes());

    let scan1 = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn first scan");
    assert!(
        scan1.status.success(),
        "first scan failed: {}",
        String::from_utf8_lossy(&scan1.stderr)
    );

    let sidecar = find_chunk_sidecar(&stem);
    let Some(sidecar) = sidecar else {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_EMBEDDER",
            "no .chunk.msgpack sidecar after the first scan (chunker disabled or model unavailable?)",
        );
        return;
    };
    assert!(
        sidecar.exists(),
        "sidecar must exist after first scan: {}",
        sidecar.display()
    );

    std::fs::remove_file(&sidecar).expect("remove sidecar");
    assert!(!sidecar.exists(), "sidecar must be gone after manual deletion");

    let scan2 = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn second scan");
    assert!(
        scan2.status.success(),
        "second scan failed: {}",
        String::from_utf8_lossy(&scan2.stderr)
    );

    assert!(
        sidecar.exists(),
        "re-scan must regenerate the .chunk.msgpack sidecar after it was deleted \
         (the stale-sidecar guard should force re-chunking despite unchanged content hash): \
         sidecar={}",
        sidecar.display()
    );
}

/// Regression guard for the Deferred→Inline embedding upgrade.
///
/// The daemon rescans with [`EmbedMode::Deferred`], which writes the code map + BM25 keyword lane +
/// a chunk-only (`embedding_dim: 0`) sidecar but no vectors. A later [`EmbedMode::Inline`] pass over
/// the SAME content must NOT short-circuit on the unchanged check — it has to re-process the file to
/// fill vectors. A mode-blind check would treat the chunk-only sidecar as "already indexed", skip
/// `chunk_and_embed`, and leave `search_code` serving zero vectors forever. Two invariants are pinned
/// here without depending on the embedder (which may be offline): (1) a second Deferred pass IS
/// idempotent; (2) an embed-eligible Inline pass re-processes the chunk-only file rather than
/// skipping it.
#[test]
fn deferred_chunk_only_sidecar_is_reprocessed_by_an_inline_embed_pass() {
    use basemind::config::ConfigV1;
    use basemind::scanner::{EmbedMode, ScanSource, scan};
    use basemind::store::{Store, VIEW_WORKING};

    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let fixture = format!("{FIXTURE}\n// deferred-inline-embed-marker\n");
    std::fs::write(root.join("lib.rs"), &fixture).expect("write fixture");
    let stem = content_stem(fixture.as_bytes());

    let mut cfg = ConfigV1::with_defaults();
    cfg.code_search.embed = true;

    let mut store = Store::open(root, VIEW_WORKING).expect("open store");

    let s1 = scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::retrieval_wiring::backend(),
    )
    .expect("deferred scan");
    assert_eq!(
        s1.stats.updated, 1,
        "the one source file is newly indexed by the deferred pass"
    );
    let blob = store
        .read_chunks_by_hex(&stem)
        .expect("read chunk sidecar")
        .expect("deferred pass persists a chunk-only sidecar");
    assert!(!blob.chunks.is_empty(), "the fixture yields at least one chunk");
    assert_eq!(
        blob.embedding_dim, 0,
        "the deferred pass writes chunks only — no vectors yet"
    );

    let s1b = scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::retrieval_wiring::backend(),
    )
    .expect("deferred rescan");
    assert_eq!(s1b.stats.updated, 0, "a second deferred pass changes nothing");
    assert_eq!(
        s1b.stats.skipped_unchanged, 1,
        "the file is skipped as unchanged on the second deferred pass"
    );

    let s2 = scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("inline scan");
    assert_eq!(
        s2.stats.skipped_unchanged, 0,
        "the inline embed pass must re-process a chunk-only file, not skip it as unchanged"
    );
    assert_eq!(
        s2.stats.updated, 1,
        "the inline pass re-processes the file to fill vectors"
    );

    let after = store
        .read_chunks_by_hex(&stem)
        .expect("read chunk sidecar")
        .expect("chunk sidecar still present");
    if after.embedding_dim > 0 {
        assert_eq!(
            after.embeddings.len(),
            after.chunks.len(),
            "every chunk gets a vector once embedded"
        );
    }
}

/// End-to-end test for the BM25 keyword lane (`search_code --mode keyword`).
///
/// Unlike the semantic lane, keyword search needs no embedder — postings are pure Fjall + sidecar —
/// so with `[code_search] embed = false` this test is fully deterministic and asserts strictly (no
/// cold-model skip). The query term `config` appears in the fixture's `parse_config` / `Config`, so
/// BM25 must rank the fixture's chunk first.
#[test]
fn search_code_keyword_mode_ranks_by_bm25() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");
    std::fs::write(
        root.join("basemind.toml"),
        "\"$schema\" = \"v1\"\n\n[code_search]\nembed = false\n",
    )
    .expect("write config");

    let scan = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn scan");
    assert!(
        scan.status.success(),
        "basemind scan failed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    let out = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "semantic", "--lane", "keyword", "config parser"])
        .output()
        .expect("spawn keyword search-code");
    assert!(
        out.status.success(),
        "keyword search-code failed (should not need an embedder): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("keyword search-code emits JSON");
    let hits = value
        .get("hits")
        .and_then(|h| h.as_array())
        .expect("keyword response carries a hits array");
    assert!(
        !hits.is_empty(),
        "keyword search must find the `config`-bearing chunk (embed-free, deterministic): {value}"
    );

    let top = &hits[0];
    assert_eq!(
        top.get("path").and_then(|p| p.as_str()),
        Some("lib.rs"),
        "top keyword hit must point at the only indexed file: {top}"
    );
    let score = top
        .get("score")
        .and_then(serde_json::Value::as_f64)
        .expect("keyword hit carries a BM25 score");
    assert!(
        score > 0.0,
        "a matching keyword hit must have a positive BM25 score: {top}"
    );
    assert!(
        top.get("distance").is_none(),
        "keyword hit must not carry a vector distance: {top}"
    );

    let chunk_id = top
        .get("chunk_id")
        .and_then(|c| c.as_str())
        .expect("keyword hit carries a chunk_id pointer");
    let gc = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "chunk", "lib.rs", "--chunk-id", chunk_id])
        .output()
        .expect("spawn get-chunk");
    assert!(
        gc.status.success(),
        "get-chunk failed: {}",
        String::from_utf8_lossy(&gc.stderr)
    );
    let gv: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&gc.stdout)).expect("get-chunk emits JSON");
    assert!(
        gv.get("text").and_then(|t| t.as_str()).is_some_and(|t| !t.is_empty()),
        "get_chunk must return a non-empty body for the keyword hit: {gv}"
    );
}

/// End-to-end test for the hybrid lane's exact-symbol contribution (`mode=hybrid`, the default).
///
/// With `embed=false` there is no vector lane, so hybrid fuses keyword + exact deterministically. An
/// identifier-shaped query (`parse_config`) fires the exact lane, which resolves the symbol to its
/// owning chunk; the exact lane's 2x RRF weight must float that chunk to the top. No embedder needed.
#[test]
fn search_code_hybrid_ranks_exact_symbol_first() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");
    std::fs::write(
        root.join("basemind.toml"),
        "\"$schema\" = \"v1\"\n\n[code_search]\nembed = false\n",
    )
    .expect("write config");

    let scan = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn scan");
    assert!(
        scan.status.success(),
        "basemind scan failed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    let out = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "semantic", "parse_config"])
        .output()
        .expect("spawn hybrid search-code");
    assert!(
        out.status.success(),
        "default (hybrid) search-code failed without an embedder: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("hybrid search-code emits JSON");
    let hits = value
        .get("hits")
        .and_then(|h| h.as_array())
        .expect("hybrid response carries a hits array");
    assert!(
        !hits.is_empty(),
        "hybrid search must find the parse_config chunk: {value}"
    );

    let top = &hits[0];
    assert_eq!(
        top.get("symbol").and_then(|s| s.as_str()),
        Some("parse_config"),
        "the exact symbol lane must float parse_config's defining chunk to rank #1: {top}"
    );
    assert!(
        top.get("score")
            .and_then(serde_json::Value::as_f64)
            .is_some_and(|s| s > 0.0),
        "hybrid hit must carry a positive fused RRF score: {top}"
    );
    let lanes: Vec<&str> = top
        .get("matched_lanes")
        .and_then(|v| v.as_array())
        .expect("hybrid hit carries matched_lanes")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        lanes.contains(&"exact"),
        "the exact lane must be credited in matched_lanes for an identifier query: {top}"
    );
    assert_eq!(
        top.get("exact_rank").and_then(serde_json::Value::as_u64),
        Some(1),
        "the defining chunk must be exact-lane rank #1: {top}"
    );
    assert!(
        top.get("vector_rank").is_none(),
        "no vector lane under embed=false, so vector_rank must be absent: {top}"
    );

    // The caller asked for a hybrid search and got a lexical one. That used to be silent: the
    // response must name the lanes that ran and say why the vector lane did not.
    let ran: Vec<&str> = value["lanes_ran"]
        .as_array()
        .expect("lanes_ran is always reported")
        .iter()
        .filter_map(|lane| lane.as_str())
        .collect();
    assert_eq!(ran, ["keyword", "exact"], "{value}");
    let unavailable = value["lanes_unavailable"]
        .as_array()
        .expect("an unavailable lane is reported");
    assert_eq!(unavailable.len(), 1, "{value}");
    assert_eq!(unavailable[0]["lane"], "vector", "{value}");
    assert!(
        unavailable[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("embed = true") && reason.contains("index_rescan")),
        "the reason names the fix: {value}"
    );
    assert!(top.get("line").is_some() && top.get("end_line").is_some(), "{top}");
}

/// A READER session — one holding no `IndexDb`, because another process owns fjall's exclusive
/// directory lock — must not answer `lane="keyword"` with an empty hit list.
///
/// This is the shape of every daemon-backed session in production: the daemon is the sole fjall
/// writer, so `serve` and the CLI open the store index-less. Both BM25 postings and the exact
/// symbol-name lane live only in fjall, so before the read-forward both silently returned nothing —
/// microseconds, exit 0, `hits: []` — which is indistinguishable from "this repo has no match", and
/// `[code_search] enabled` defaults to true while the config promises the keyword lane works without
/// embeddings. Asserting the ERROR rather than the emptiness is the whole point: an empty success is
/// the defect, so a fix that merely annotated it would still pass a hits-based assertion. ~keep
///
/// Runs without `comms`, so the reader has no daemon to forward to and no daemon is spawned — the
/// degraded path is reached deterministically and in-process.
#[test]
#[cfg_attr(
    all(feature = "comms", any(unix, windows)),
    ignore = "needs a build with no daemon to forward to; the comms build reaches the daemon instead"
)]
fn keyword_lane_on_a_reader_session_errors_instead_of_reporting_no_matches() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");
    std::fs::write(
        root.join("basemind.toml"),
        "\"$schema\" = \"v1\"\n\n[code_search]\nembed = false\n",
    )
    .expect("write config");

    let scan = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn scan");
    assert!(
        scan.status.success(),
        "basemind scan failed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    // Baseline: as a WRITER (no competing lock) the lane works. Without this the test could pass
    // because the fixture never indexed, rather than because the reader path errored. ~keep
    let warm = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "semantic", "--lane", "keyword", "config parser"])
        .output()
        .expect("spawn writer-session keyword search");
    assert!(
        warm.status.success(),
        "writer-session keyword search must succeed: {}",
        String::from_utf8_lossy(&warm.stderr)
    );
    let warm_value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&warm.stdout)).expect("writer response is JSON");
    assert!(
        warm_value
            .get("hits")
            .and_then(|h| h.as_array())
            .is_some_and(|h| !h.is_empty()),
        "writer-session keyword search must find the fixture chunk, else this test proves nothing: {warm_value}"
    );

    // Take fjall's exclusive lock, exactly as the daemon does, so the CLI below opens index-less.
    let held = basemind::store::Store::open(root, basemind::store::VIEW_WORKING).expect("hold the index lock");

    let reader = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .args(["--json", "code", "semantic", "--lane", "keyword", "config parser"])
        .output()
        .expect("spawn reader-session keyword search");

    drop(held);

    let stdout = String::from_utf8_lossy(&reader.stdout);
    if reader.status.success() {
        let value: serde_json::Value = serde_json::from_str(&stdout).unwrap_or(serde_json::Value::Null);
        let hits = value.get("hits").and_then(|h| h.as_array()).map(Vec::len);
        panic!(
            "reader-session keyword search returned SUCCESS with {hits:?} hits — an index-less \
             session cannot have searched the BM25 postings, so this is the silent-empty defect: \
             {value}"
        );
    }
    let stderr = String::from_utf8_lossy(&reader.stderr);
    assert!(
        stderr.contains("index") || stdout.contains("index"),
        "the failure must say the index was unreachable, not just fail: stderr={stderr} stdout={stdout}"
    );
}

fn git(root: &std::path::Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// `code search --changed` over a branch that diverged from `trunk`: a bare revision is the branch
/// since its merge base, so a config function `trunk` gained after the branch left it is out of the
/// scope, while `trunk..HEAD`, tree to tree, counts it. The keyword lane needs no embedder.
#[test]
fn search_code_changed_keeps_the_hits_of_the_branch_since_its_merge_base() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    // Neither `trunk` nor `feature`, so a configured `init.defaultBranch` cannot collide with them.
    git(root, &["init", "-q", "-b", "fixture-base"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");
    std::fs::write(
        root.join("basemind.toml"),
        "\"$schema\" = \"v1\"\n\n[code_search]\nembed = false\n",
    )
    .expect("write config");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);
    git(root, &["branch", "trunk"]);
    git(root, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(
        root.join("mine.rs"),
        "/// Merge a config override into the base config.\npub fn merge_config(base: u32) -> u32 {\n    base\n}\n",
    )
    .expect("write mine.rs");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "feature"]);
    git(root, &["checkout", "-q", "trunk"]);
    std::fs::write(
        root.join("upstream.rs"),
        "/// Validate a config before use.\npub fn validate_config(n: u32) -> bool {\n    n > 0\n}\n",
    )
    .expect("write upstream.rs");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "upstream"]);
    git(root, &["checkout", "-q", "feature"]);

    let scan = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env(
            "BASEMIND_COMMS_DIR",
            std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
        )
        .current_dir(root)
        .arg("scan")
        .output()
        .expect("spawn scan");
    assert!(
        scan.status.success(),
        "basemind scan failed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    let search = |lane: &str, changed: &str| -> serde_json::Value {
        let out = Command::new(bin())
            .env("BASEMIND_NO_AUTOSPAWN", "1")
            .env(
                "BASEMIND_COMMS_DIR",
                std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
            )
            .current_dir(root)
            .args([
                "--json",
                "code",
                "search",
                "--lane",
                lane,
                "config",
                "--changed",
                changed,
            ])
            .output()
            .expect("spawn code search");
        assert!(
            out.status.success(),
            "code search --changed {changed} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("code search emits JSON")
    };
    // The default lane ranks as deep as a scoped search over-fetches; it once panicked on that depth.
    let hybrid = search("hybrid", "trunk");
    assert_eq!(hybrid["scope_files"], 1, "{hybrid}");
    assert!(
        hybrid["hits"]
            .as_array()
            .expect("a hits array")
            .iter()
            .all(|hit| hit["path"] == "mine.rs"),
        "{hybrid}"
    );
    for (changed, scope_files) in [("trunk", 1), ("trunk...HEAD", 1), ("trunk..HEAD", 2)] {
        let value = search("keyword", changed);
        let paths: Vec<&str> = value["hits"]
            .as_array()
            .expect("a hits array")
            .iter()
            .map(|hit| hit["path"].as_str().expect("a path"))
            .collect();
        assert!(
            !paths.is_empty(),
            "{changed}: the branch's own config chunk is found: {value}"
        );
        assert!(paths.iter().all(|path| *path == "mine.rs"), "{changed}: {value}");
        assert_eq!(value["scope_files"], scope_files, "{changed}: {value}");
    }
}

/// Find the `.chunk.msgpack` sidecar for `stem` in the machine-global blob store. The blob store
/// is content-addressed and shared across workspaces, so we look up THIS test's own stem rather
/// than "the first sidecar anywhere" (which could belong to a sibling test's identical content).
/// A blob lives in a bucket named for the first two hex digits of its hash; the flat name an older
/// release wrote is accepted too. Returns `None` when the sidecar does not exist (chunking off).
fn find_chunk_sidecar(stem: &str) -> Option<std::path::PathBuf> {
    let name = format!("{stem}.chunk.msgpack");
    let blobs = basemind::store::global_blobs_dir();
    [blobs.join(&stem[..2]).join(&name), blobs.join(&name)]
        .into_iter()
        .find(|path| path.exists())
}

/// Content hash (hex stem) of `bytes` — the key under which the blob store addresses this file's
/// sidecars. Lets a test locate exactly its own `.chunk.msgpack` in the shared global store.
fn content_stem(bytes: &[u8]) -> String {
    basemind::hashing::hex(&basemind::hashing::hash_bytes(bytes))
}

/// A blank query names nothing, so `code search` refuses it as the caller's argument (exit 2)
/// instead of answering an empty page a caller would read as "nothing matches".
#[test]
fn search_code_refuses_a_blank_query() {
    basemind::store::init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    mark_project(root);
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write fixture");
    for query in ["", "   "] {
        let out = Command::new(bin())
            .env("BASEMIND_NO_AUTOSPAWN", "1")
            .env(
                "BASEMIND_COMMS_DIR",
                std::env::temp_dir().join(format!("bm-cs-{}", std::process::id())),
            )
            .current_dir(root)
            .args(["code", "search", query])
            .output()
            .expect("spawn code search");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{query:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("is empty"),
            "{query:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
