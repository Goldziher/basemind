//! Unit tests for [`WorkspacePool`](super::WorkspacePool). Included from `workspace_pool.rs` via a
//! `#[cfg(test)] #[path = "workspace_pool_tests.rs"] mod tests;` declaration, so `super` resolves to
//! the `workspace_pool` module. Every test seeds an isolated global cache first so writes land in a
//! tempdir, never the real XDG data home.

use std::time::Duration;

use std::path::PathBuf;

use super::*;

/// The git-history index for the fixtures, which care about the read stack and not about git
/// history: none.
fn no_history() -> impl FnOnce(&Path) -> Option<crate::comms::git_history_ops::HostedHistory> + Send + 'static {
    |_| None
}

/// Make `dir` a project root the workspace-root allow-list accepts (issue #62). `git init` rather
/// than dropping a `basemind.toml` marker: `.git/` is invisible to the scanner, so the exact
/// `scanned` / `updated` counts these fixtures assert stay what they were.
fn git_init(dir: &std::path::Path) {
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir)
        .status()
        .expect("run git init");
    assert!(status.success(), "git init succeeds in {dir:?}");
}

/// The canonical path of a fixture workspace root. The pool now stores the RESOLVED root — that is
/// the path it actually opens and scans — and on macOS a tempdir path is reached through a symlink
/// (`/var` → `/private/var`), so comparing an `accessed()` row against `TempDir::path` would compare
/// two spellings of one directory.
pub(super) fn canonical(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().canonicalize().expect("canonicalize fixture root")
}

/// A temp workspace holding two trivial Rust sources — enough for the scanner to index symbols.
pub(super) fn workspace_with_sources() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git_init(dir.path());
    std::fs::write(dir.path().join("alpha.rs"), "pub fn alpha() -> u32 { 1 }\n").expect("write alpha");
    std::fs::write(dir.path().join("beta.rs"), "pub fn beta() -> u32 { 2 }\n").expect("write beta");
    // A stamp inside the scanner's racy window is recorded as 0 and restamped by the next scan, which
    // counts as a change; an old stamp settles on the first pass.
    for name in ["alpha.rs", "beta.rs"] {
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(name))
            .and_then(|file| file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)))
            .expect("age source");
    }
    dir
}

#[test]
fn active_connection_guard_blocks_lru_eviction() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(1);
    let ws1 = workspace_with_sources();
    let ws2 = workspace_with_sources();

    pool.rescan(ws1.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws1");
    let guard = pool.begin_conn(ws1.path()).expect("begin conn ws1");

    // ~keep ws2 opens past the cap, but ws1 has a live connection, so it must NOT be evicted.
    pool.rescan(ws2.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws2");
    assert_eq!(pool.len(), 2, "an active connection holds ws1 hot past the cap");
    assert!(
        pool.accessed().iter().any(|w| w.root == canonical(&ws1)),
        "ws1 stays hot while a connection is served against it"
    );

    // ~keep Once the connection drains, ws1 is evictable again.
    drop(guard);
    let ws3 = workspace_with_sources();
    pool.rescan(ws3.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws3");
    assert!(
        pool.accessed().iter().all(|w| w.root != canonical(&ws1)),
        "ws1 is evictable once no connection holds it"
    );
}

#[test]
fn active_connection_guard_blocks_idle_sweep() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(4);
    let ws = workspace_with_sources();

    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan");
    let guard = pool.begin_conn(ws.path()).expect("begin conn");

    assert_eq!(
        pool.evict_idle(Duration::ZERO),
        0,
        "an active connection is never idle-swept, even at a zero idle threshold"
    );
    assert_eq!(pool.len(), 1);

    drop(guard);
    assert_eq!(
        pool.evict_idle(Duration::ZERO),
        1,
        "the workspace is idle-swept once its last connection drains"
    );
    assert_eq!(pool.len(), 0);
}
/// Build (or rebuild) `root`'s hosted read stack through `pool`, with no git-history index, as every
/// plain-workspace fixture uses. Returns once the stack's boot work (map warm, catch-up scan) has
/// settled: an answer read before that carries a lifecycle notice.
async fn hosted_stack(pool: &std::sync::Arc<WorkspacePool>, root: &std::path::Path) -> crate::mcp::ServedWorkspace {
    let shared = pool
        .get_or_build_serve_state(root, no_history())
        .await
        .expect("build hosted read stack");
    settled(&shared).await;
    shared
}

/// Returns once `shared`'s boot work (map warm, catch-up scan) has settled and released the stack.
async fn settled(shared: &crate::mcp::ServedWorkspace) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while shared.workspace.lifecycle() != crate::engine::workspace::Lifecycle::Ready {
        assert!(std::time::Instant::now() < deadline, "the hosted stack never settled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[path = "workspace_pool_catchup_tests.rs"]
mod catchup;

#[path = "workspace_pool_publish_tests.rs"]
mod publish;

/// A hosted stack reads the writer's index while a scan holds the writer store: its store borrows the
/// writer's index handle, so a reference read neither waits for the scan nor falls back to anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hosted_read_answers_from_the_index_while_a_scan_holds_the_writer() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let ws = workspace_with_sources();
    std::fs::write(ws.path().join("gamma.rs"), "fn gamma() -> u32 { alpha() }\n").expect("write gamma");
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan");
    let shared = hosted_stack(&pool, ws.path()).await;
    assert!(
        shared.workspace.store_read().read_index_view().is_some(),
        "the hosted store borrows the writer's index handle"
    );

    let entry = pool.get_or_open(ws.path()).expect("hot entry");
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let scan = std::thread::spawn(move || {
        let _held = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        held_tx.send(()).expect("report the lock held");
        let _ = release_rx.recv();
    });
    held_rx.recv().expect("the writer store is held");

    let server = crate::mcp::BasemindServer::from_shared(
        shared,
        std::sync::Arc::new(crate::mcp::admission::HeavyAdmission::default()),
        None,
    );
    let refs = crate::mcp::params::CodeRefsParams {
        name: Some("alpha".to_string()),
        relation: None,
        path: None,
        line: None,
        column: None,
        depth: None,
        match_mode: None,
        limit: None,
        cursor: None,
        max_tokens: None,
        encoding: Default::default(),
        resolution: None,
        changed: None,
    };
    let answered = tokio::time::timeout(Duration::from_secs(10), server.code_refs_call(refs)).await;
    release_tx.send(()).expect("release the writer store");
    scan.join().expect("the holder thread ends");
    let result = answered
        .expect("the read does not wait for the scan")
        .expect("code_refs answers");
    let body = serde_json::to_value(&result.structured_content).expect("structured content");
    assert_eq!(body["total"], 1, "the call site in gamma.rs: {body}");
}

/// Drop the one field two runs of the same query may legitimately disagree on: handler latency.
fn scrub_timings(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("elapsed_us");
            for nested in map.values_mut() {
                scrub_timings(nested);
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(scrub_timings),
        _ => {}
    }
}

/// A read answered through a hosted stack.
enum CodeQuery {
    /// A whole-corpus symbol scan: the read stack's L1 outline path.
    Symbols,
    /// A working-tree grep: a different consumer of the same stack, so the comparison is not one path.
    Grep,
}

/// Answer one code-tool call against a hosted stack, returning the response body with timings scrubbed.
/// Goes through a real per-connection [`crate::mcp::BasemindServer`], so what is compared is the
/// bytes a client would receive, not an internal projection of them.
async fn code_response(shared: &crate::mcp::ServedWorkspace, query: CodeQuery) -> String {
    use rmcp::model::ContentBlock;
    let server = crate::mcp::BasemindServer::from_shared(
        shared.clone(),
        std::sync::Arc::new(crate::mcp::admission::HeavyAdmission::default()),
        None,
    );
    let result = match query {
        CodeQuery::Symbols => {
            server
                .code_symbols_call(crate::mcp::params::CodeSymbolsParams {
                    name: "alpha".to_string(),
                    kind: None,
                    path: None,
                    language: None,
                    fuzzy: None,
                    limit: None,
                    cursor: None,
                    max_tokens: None,
                    changed: None,
                })
                .await
        }
        CodeQuery::Grep => {
            server
                .code_grep_call(crate::mcp::params::CodeGrepParams {
                    pattern: "pub fn".to_string(),
                    regex: None,
                    path: None,
                    language: None,
                    context: None,
                    limit: None,
                    cursor: None,
                    max_tokens: None,
                    changed: None,
                })
                .await
        }
    }
    .expect("code call");
    let text = result
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(block) => Some(block.text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let mut parsed: serde_json::Value = crate::wire::decode(&text).unwrap_or(serde_json::Value::Null);
    scrub_timings(&mut parsed);
    serde_json::to_string(&parsed).expect("re-serialize the scrubbed response")
}

/// Warm read stacks are capped SEPARATELY from — and far below — the store cap. A hot entry is a
/// `Store` handle; a warm read stack is an O(corpus) resident structure, and letting one grow per
/// hot entry is the daemon-specific multiplier behind issue #62. So opening more workspaces than the
/// stack cap must leave every store entry hot while the stacks stay at the cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn warm_read_stacks_are_capped_independently_of_hot_stores() {
    store::init_isolated_cache();
    let cap = crate::config::engine::current().pool.warm_read_stack_cap;
    // ~keep Derived from the real caps rather than hard-coded: open more workspaces than the stack
    // ~keep cap, and size the store pool so every one of them stays hot. (`DEFAULT_HOT_CAP` may be
    // ~keep lower than `cap + 2`, so it cannot be the pool size here.)
    let workspaces = cap + 2;
    let hot_cap = workspaces.max(DEFAULT_HOT_CAP);
    assert!(
        workspaces > cap && workspaces <= hot_cap,
        "the fixture must exceed the STACK cap yet stay inside the STORE cap, or it cannot show the two caps diverging"
    );

    let pool = std::sync::Arc::new(WorkspacePool::new(hot_cap));
    let roots: Vec<tempfile::TempDir> = (0..workspaces).map(|_| workspace_with_sources()).collect();
    let mut first_answer = String::new();
    for (i, root) in roots.iter().enumerate() {
        pool.rescan(root.path(), None, false, false, &ScanCancel::default())
            .expect("scan workspace");
        // ~keep Dropped immediately: a held `Arc` is not a live CONNECTION, and only a connection
        // ~keep (`begin_conn`) pins a stack against the cap.
        let shared = hosted_stack(&pool, root.path()).await;
        if i == 0 {
            first_answer = code_response(&shared, CodeQuery::Symbols).await;
        }
        drop(shared);
        assert!(
            pool.warm_read_stacks() <= cap,
            "the cap holds at every step, not just at the end"
        );
    }

    assert_eq!(pool.len(), workspaces, "every workspace stays hot as a store entry");
    assert_eq!(
        pool.warm_read_stacks(),
        cap,
        "read stacks are capped at {cap}, below the {hot_cap} store cap"
    );

    // ~keep The cap has to have BITTEN for any of this to mean anything: the least-recently-used
    // ~keep workspace must have lost its stack while keeping its store entry — and must still answer
    // ~keep identically once the next request rebuilds it.
    let evicted = roots.first().expect("at least one workspace");
    let rebuilt = hosted_stack(&pool, evicted.path()).await;
    assert_eq!(
        pool.warm_read_stacks(),
        cap,
        "rebuilding the LRU workspace's stack evicts another rather than exceeding the cap"
    );
    assert!(
        first_answer.contains("alpha"),
        "the query must actually match, or the comparison is vacuous: {first_answer}"
    );
    assert_eq!(
        code_response(&rebuilt, CodeQuery::Symbols).await,
        first_answer,
        "a stack the cap evicted answers byte-identically once rebuilt"
    );
}

/// The invariant the whole bounded read stack rests on: **dropping a warm stack changes latency,
/// never an answer.** The same queries are asked of a hosted stack, the stack is force-evicted while
/// its store entry stays hot, and the rebuilt stack is asked again — the response bodies must match
/// byte for byte, modulo the per-call timing every response carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuilt_read_stack_answers_byte_identically() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");

    let shared = hosted_stack(&pool, workspace.path()).await;
    let before_symbols = code_response(&shared, CodeQuery::Symbols).await;
    let before_grep = code_response(&shared, CodeQuery::Grep).await;
    drop(shared);
    assert!(
        before_symbols.contains("alpha"),
        "the query must actually match, or the comparison is vacuous: {before_symbols}"
    );

    assert_eq!(
        pool.evict_idle_read_stacks(Duration::ZERO),
        1,
        "a zero idle window sheds the warm read stack"
    );
    assert_eq!(pool.warm_read_stacks(), 0);
    assert_eq!(
        pool.len(),
        1,
        "the store entry — the half that is NOT cheaply rebuildable — survives the stack sweep"
    );

    let rebuilt = hosted_stack(&pool, workspace.path()).await;
    assert_eq!(pool.warm_read_stacks(), 1, "the next request rebuilds the stack");
    assert_eq!(code_response(&rebuilt, CodeQuery::Symbols).await, before_symbols);
    assert_eq!(code_response(&rebuilt, CodeQuery::Grep).await, before_grep);
}

/// A live connection pins a warm stack against BOTH shedding paths, exactly as it pins the store
/// entry. Dropping a stack out from under an in-flight session would leave that session's `Arc`
/// resident AND let the next connection build a second stack for the same workspace — strictly worse
/// than keeping the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_active_connection_pins_its_warm_read_stack() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");
    drop(hosted_stack(&pool, workspace.path()).await);

    let guard = pool.begin_conn(workspace.path()).expect("begin conn");
    assert_eq!(
        pool.evict_idle_read_stacks(Duration::ZERO),
        0,
        "a served workspace keeps its read stack at any idle threshold"
    );
    assert_eq!(pool.warm_read_stacks(), 1);

    drop(guard);
    assert_eq!(
        pool.evict_idle_read_stacks(Duration::ZERO),
        1,
        "the stack is shed once the last connection drains"
    );
}

/// The idle clocks run from a workspace's last use, and a session uses it until it ends: a long
/// session that drains must not leave its stack and store entry looking as old as its connect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drained_session_restarts_the_idle_clock() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");
    drop(hosted_stack(&pool, workspace.path()).await);

    let guard = pool.begin_conn(workspace.path()).expect("begin conn");
    let session = Duration::from_millis(300);
    std::thread::sleep(session);
    drop(guard);

    assert_eq!(
        pool.evict_idle_read_stacks(session / 2),
        0,
        "the stack was used until the session ended"
    );
    assert_eq!(
        pool.evict_idle(session / 2),
        0,
        "the store entry was used until the session ended"
    );
    assert_eq!(pool.len(), 1);
}

/// A status sidecar naming `reason` as the component fallback the last scan recorded.
fn sidecar_with_component(reason: &str) -> StatusSidecar {
    StatusSidecar {
        schema_ver: basemind_engine::store::STATUS_SIDECAR_SCHEMA_VER,
        file_count: 1,
        blob_count: 1,
        scanned_unix: 0,
        resolve_complete: true,
        partial: false,
        partial_reason: None,
        progress_done: None,
        progress_total: None,
        resolution_degraded: Some(crate::intel::degraded::DegradedResolution::component(reason)),
    }
}

#[test]
fn a_rescan_owes_an_install_only_when_the_sidecar_and_the_config_say_so() {
    let reason = "component `resolver-python` is not installed for this scan; install it with \
                  `basemind component install resolver-python`";
    let status = sidecar_with_component(reason);
    let mut config = ConfigV1::with_defaults();
    assert_eq!(
        install_owed(Some(&status), &config).as_deref(),
        Some("resolver-python"),
        "the fallback names the component and the workspace allows an auto install"
    );
    assert_eq!(install_owed(None, &config), None, "an unscanned workspace owes none");
    let clean = StatusSidecar {
        resolution_degraded: None,
        ..status.clone()
    };
    assert_eq!(install_owed(Some(&clean), &config), None, "no component fell back");
    config.components.install = ComponentInstall::Never;
    assert_eq!(install_owed(Some(&status), &config), None, "never installs");
    config.components.install = ComponentInstall::Auto;
    config.components.disable = vec!["resolver-python".to_owned()];
    assert_eq!(
        install_owed(Some(&status), &config),
        None,
        "a disabled component is never run"
    );
}

#[test]
fn a_component_without_an_install_command_in_its_reason_owes_none() {
    use crate::components::host::component_in_reason;
    assert_eq!(component_in_reason("resolver-python is unavailable"), None);
    assert_eq!(
        component_in_reason("run `basemind component install resolver-python` first").as_deref(),
        Some("resolver-python")
    );
}

#[test]
fn the_re_resolve_scope_is_the_installed_components_languages() {
    let root = Path::new("/repo");
    let (python, rust) = (RelPath::new("pkg/mod.py"), RelPath::new("src/lib.rs"));
    let files = [(python, "python"), (rust, "rust")];
    let scope =
        |languages: &[&str]| language_paths(root, files.iter().map(|(path, language)| (path, *language)), languages);
    assert_eq!(scope(&["python"]), [PathBuf::from("/repo/pkg/mod.py")]);
    assert!(
        scope(&[]).is_empty(),
        "a component with no language scope re-resolves nothing"
    );
}

/// A component the daemon owes outlives the sidecar a later scoped pass overwrites, and only a
/// successful install or a config that stops allowing it clears the obligation.
#[test]
fn a_component_obligation_outlives_the_sidecar_until_an_install_settles_it() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let workspace = workspace_with_sources();
    let target = WorkspaceTarget::at(workspace.path());
    let config = ConfigV1::with_defaults();
    let reason = "component `resolver-python` is not installed; install it with \
                  `basemind component install resolver-python`";
    let status = sidecar_with_component(reason);

    // The pass that fell back records it.
    assert_eq!(
        pool.owed_component(&target, Some(&status), &config).as_deref(),
        Some("resolver-python")
    );
    // A later scoped pass of another language overwrites the sidecar without resolving Python: the
    // daemon must still owe the install.
    assert_eq!(
        pool.owed_component(&target, None, &config).as_deref(),
        Some("resolver-python"),
        "the obligation survives a sidecar that no longer names it"
    );
    // A failed install settles nothing, so the next scan retries it.
    assert_eq!(
        pool.owed_component(&target, None, &config).as_deref(),
        Some("resolver-python")
    );
    // A successful install clears it; nothing is owed until a pass falls back again.
    pool.settle_owed(target.key());
    assert_eq!(pool.owed_component(&target, None, &config), None);

    // A config edit that stops allowing the install drops the obligation too.
    let _ = pool.owed_component(&target, Some(&status), &config);
    let mut refused = ConfigV1::with_defaults();
    refused.components.install = ComponentInstall::Never;
    assert_eq!(pool.owed_component(&target, None, &refused), None);
    assert_eq!(
        pool.owed_component(&target, None, &config),
        None,
        "a dropped obligation is not resurrected by the previous config"
    );
}

#[test]
fn a_hosted_rescan_reaches_the_component_install_hook() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    assert_eq!(pool.install_checks(), 0);

    let (stats, cancelled) = pool
        .hosted_rescan(workspace.path(), None, true, false, false)
        .expect("a hosted rescan");
    assert!(!cancelled);
    assert_eq!(stats.scanned, 2);
    assert_eq!(
        pool.install_checks(),
        1,
        "a hosted scan takes the same after-scan path as a socket rescan"
    );
}

/// A hosted session's rescan stops on its own call's token: the call was cancelled (the client, or
/// the relay in front of it, gave up), so the pass ends as a cancelled one, the pool's drain token,
/// which every other scan shares, stays untripped, and the install hook a finished pass reaches is
/// not reached.
#[test]
fn a_hosted_rescan_stops_on_its_calls_own_token() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    let call = pool.scan_cancel().child();
    call.cancel();

    let (_, cancelled) = pool
        .hosted_rescan_until(workspace.path(), None, true, false, false, &call)
        .expect("a cancelled pass is an answer, not an error");

    assert!(cancelled, "the call's token stops the pass");
    assert!(!pool.scan_cancel().is_cancelled(), "only this call was cancelled");
    assert_eq!(pool.install_checks(), 0, "a cancelled pass reaches no after-scan work");
    let (stats, cancelled) = pool
        .hosted_rescan(workspace.path(), None, true, false, false)
        .expect("the next call scans");
    assert!(!cancelled);
    assert_eq!(stats.scanned, 2);
}

/// A refresh writes the import graph under a hosted session's feet: it advances the generation the
/// stack's cached caches and cursors are keyed by, so the session rebuilds them instead of serving
/// the edges of the engine that fell back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_advances_the_hosted_stacks_generation() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");
    let shared = hosted_stack(&pool, workspace.path()).await;
    let generation = |shared: &crate::mcp::ServedWorkspace| {
        shared
            .workspace
            .index_generation
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = generation(&shared);

    let root = canonical(&workspace);
    let (stats, cancelled) = pool
        .refresh_resolution(
            crate::workspace_target::WorkspaceTarget::at(&root),
            &[root.join("alpha.rs")],
            &ScanCancel::default(),
        )
        .expect("refresh resolution");
    assert!(!cancelled);
    assert_eq!(stats.updated, 0, "the refresh re-extracts nothing");
    assert_eq!(
        generation(&shared),
        before + 1,
        "the warm stack's caches are keyed by this generation"
    );
}

#[cfg(feature = "comms")]
#[path = "workspace_pool_agent_tests.rs"]
mod agent_tests;
#[cfg(feature = "comms")]
#[path = "workspace_pool_stack_tests.rs"]
mod stack_tests;

#[cfg(feature = "comms")]
#[path = "workspace_pool_outline_tests.rs"]
mod outline_tests;

#[path = "workspace_pool_identity_tests.rs"]
mod identity_tests;
