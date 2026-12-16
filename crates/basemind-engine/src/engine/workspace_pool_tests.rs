//! Unit tests for the engine's [`WorkspacePool`](super::WorkspacePool). Included from
//! `workspace_pool.rs` via a `#[cfg(test)] #[path = "workspace_pool_tests.rs"] mod tests;`
//! declaration, so `super` resolves to the `workspace_pool` module. Every test seeds an isolated
//! global cache first so writes land in a tempdir, never the real XDG data home.

use std::time::Duration;

use super::*;

/// The git-history index for the fixtures, which care about the pool and not about git history: none.
fn git_init(dir: &std::path::Path) {
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir)
        .status()
        .expect("run git init");
    assert!(status.success(), "git init succeeds in {dir:?}");
}

/// The canonical path of a fixture workspace root. The pool stores the RESOLVED root — that is the
/// path it actually opens and scans — and on macOS a tempdir path is reached through a symlink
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
fn hosted_rescan_honors_the_pools_shared_drain_token() {
    // Regression (issue #44 follow-up): a hosted session's scan must run under the host's shared
    // drain token, NOT a throwaway `ScanCancel::default()`. Tripping it — as `begin_drain` does on
    // `comms stop` / SIGTERM — must short-circuit a hosted rescan instead of pinning the runtime
    // through a full, possibly embedding, scan pass. ~keep
    store::init_isolated_cache();

    // Baseline: an un-drained pool runs the hosted scan normally.
    let live = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    let (stats, cancelled) = live
        .hosted_rescan(ws.path(), None, false, false, false)
        .expect("hosted scan");
    assert!(!cancelled);
    assert_eq!(stats.scanned, 2, "an un-drained hosted rescan scans both sources");

    // Drained: tripping the pool's shared token short-circuits hosted_rescan before it scans anything.
    let drained = WorkspacePool::new(DEFAULT_HOT_CAP);
    drained.scan_cancel().cancel();
    let ws2 = workspace_with_sources();
    let (stats, cancelled) = drained
        .hosted_rescan(ws2.path(), None, false, false, false)
        .expect("drained hosted scan");
    assert!(cancelled, "a drained hosted rescan reports the cancellation");
    assert_eq!(
        stats.scanned, 0,
        "a drained pool must not run a hosted scan — the shared token wins"
    );
}

#[test]
fn rescan_indexes_sources_and_is_idempotent() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();

    let first = pool
        .rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("first scan")
        .0;
    assert_eq!(first.scanned, 2, "both sources considered");
    assert_eq!(first.updated, 2, "both sources newly indexed");

    let second = pool
        .rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("second scan")
        .0;
    assert_eq!(second.scanned, 2, "both sources still considered");
    assert_eq!(second.updated, 0, "nothing changed on the second pass");
    assert_eq!(second.skipped_unchanged, 2, "both sources skipped as unchanged");
}

#[test]
fn the_pools_writer_lock_names_the_daemon_not_a_cli_rescan() {
    // A CLI `scan` refused while the daemon holds the workspace prints the holder this sidecar
    // names; it used to say "`basemind rescan` (pid <daemon>)", a process that never ran.
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan");
    let basemind_dir = store::workspace_cache_dir(&canonical(&ws));
    match store::probe_writer_lock(&basemind_dir) {
        store::WriterProbe::Held { holder: Some(meta) } => {
            assert_eq!(meta.command, "basemind comms daemon");
            assert_eq!(meta.pid, std::process::id());
        }
        other => panic!("the pool holds the writer lock with a named holder, got {other:?}"),
    }
}

#[test]
fn lru_eviction_keeps_only_the_most_recent_within_the_cap() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(1);
    let ws1 = workspace_with_sources();
    let ws2 = workspace_with_sources();

    pool.rescan(ws1.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws1");
    assert_eq!(pool.len(), 1);

    pool.rescan(ws2.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws2");
    assert_eq!(pool.len(), 1, "cap of 1 holds a single hot workspace");

    let hot = pool.accessed();
    assert_eq!(hot.len(), 1);
    assert_eq!(
        hot[0].root,
        canonical(&ws2),
        "the most-recently-used workspace survived"
    );
}

#[test]
fn evicted_workspace_lazily_reopens_with_its_committed_index_intact() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(1);
    let ws1 = workspace_with_sources();
    let ws2 = workspace_with_sources();

    pool.rescan(ws1.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws1");
    let hot_files = pool
        .with_workspace(ws1.path(), |store| store.index.files.len())
        .expect("read ws1 while hot");
    assert_eq!(hot_files, 2, "ws1's two sources are indexed while it is hot");

    pool.rescan(ws2.path(), None, false, false, &ScanCancel::default())
        .expect("scan ws2");
    assert_eq!(pool.len(), 1, "cap of 1 holds a single hot workspace");
    assert!(
        pool.accessed().iter().all(|w| w.root != canonical(&ws1)),
        "ws1 must have been evicted from the hot set"
    );

    let recovered = pool
        .with_workspace(ws1.path(), |store| {
            (
                store.index.files.len(),
                store.lookup("alpha.rs").is_some(),
                store.lookup("beta.rs").is_some(),
            )
        })
        .expect("reopen evicted ws1");
    assert_eq!(
        recovered,
        (2, true, true),
        "the reopened workspace recovers its indexed files from disk without a rescan"
    );
}

#[test]
fn accessed_reports_the_hot_set() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan");

    let hot = pool.accessed();
    assert_eq!(hot.len(), 1);
    assert_eq!(hot[0].root, canonical(&ws));
    assert_eq!(hot[0].key, store::workspace_key(ws.path()));
}

/// Two caller-supplied ids at one root are two hot workspaces: the pool keys its map by the id, so
/// each opens its own cache directory and takes its own lock. Before the pool carried an identity,
/// both requests landed on the root-derived entry and shared one directory.
#[test]
fn two_workspace_ids_at_one_root_use_disjoint_cache_dirs_and_locks() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    let first = WorkspaceTarget::with_ids(ws.path(), Some("id-one"), Some("group-one")).expect("first target");
    let second = WorkspaceTarget::with_ids(ws.path(), Some("id-two"), Some("group-two")).expect("second target");

    pool.rescan(&first, None, false, false, &ScanCancel::default())
        .expect("scan the first id");
    pool.rescan(&second, None, false, false, &ScanCancel::default())
        .expect("scan the second id; the first id's lock is not in its way");

    let dirs = [&first, &second].map(|target| store::workspace_cache_dir_of(&target.identity.workspace));
    assert_ne!(dirs[0], dirs[1], "each id names its own cache directory");
    assert_eq!(dirs[0].file_name().and_then(|n| n.to_str()), Some("id-one"));
    assert_eq!(dirs[1].file_name().and_then(|n| n.to_str()), Some("id-two"));
    for dir in &dirs {
        assert!(
            matches!(store::probe_writer_lock(dir), store::WriterProbe::Held { .. }),
            "{} holds the daemon's writer lock",
            dir.display()
        );
    }

    let hot = pool.accessed();
    assert_eq!(hot.len(), 2, "two ids at one root are two entries");
    let keys: Vec<&str> = hot.iter().map(|row| row.key.as_str()).collect();
    assert!(
        keys.contains(&"id-one") && keys.contains(&"id-two"),
        "the hot map is keyed by the workspace id: {keys:?}"
    );
    assert_eq!(
        pool.with_workspace(&first, |s| s.identity.workspace.as_str().to_owned())
            .expect("first store"),
        "id-one"
    );
    assert_eq!(
        pool.with_workspace(&second, |s| s.identity.workspace.as_str().to_owned())
            .expect("second store"),
        "id-two"
    );
}

/// Regression guard for bug #32: the daemon (the sole fjall writer) must be able to run the
/// [`EmbedMode::Inline`] vector-fill pass, not only the fast [`EmbedMode::Deferred`] code-map pass.
///
/// The `embed` argument threads to the embed mode. The fast pass writes a chunk-only sidecar
/// (`embedding_dim: 0`) and, being unchanged, a second Deferred pass skips it. An `embed == true`
/// pass over the SAME content must re-process the file to fill vectors — exactly the invariant
/// `code_search_smoke::deferred_chunk_only_sidecar_is_reprocessed_by_an_inline_embed_pass` pins at
/// the `scan` layer, here proven through the daemon's pool. Before the fix `rescan` was hard-wired to
/// `Deferred`, so the third pass changed nothing and this assertion failed — the daemon could never
/// embed, leaving `search_code` / `search_documents` empty forever. Embedder-independent: it asserts
/// the file is re-processed, not that a vector was produced (the embedder may be offline in CI).
#[cfg(feature = "code-search")]
#[test]
fn embed_pass_reprocesses_the_chunk_only_sidecar_the_deferred_pass_left() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("basemind.toml"),
        "\"$schema\" = \"v1\"\n[code_search]\nembed = true\n",
    )
    .expect("write config");
    std::fs::write(dir.path().join("lib.rs"), "pub fn embed_marker() -> u32 { 42 }\n").expect("write source");

    let deferred = pool
        .rescan(dir.path(), None, false, false, &ScanCancel::default())
        .expect("deferred scan")
        .0;
    assert!(
        deferred.updated >= 1,
        "the source is newly indexed by the deferred pass"
    );

    let deferred_again = pool
        .rescan(dir.path(), None, false, false, &ScanCancel::default())
        .expect("deferred rescan")
        .0;
    assert_eq!(deferred_again.updated, 0, "a second deferred pass changes nothing");

    let embed = pool
        .rescan(dir.path(), None, false, true, &ScanCancel::default())
        .expect("inline embed scan")
        .0;
    assert!(
        embed.updated >= 1,
        "the embed pass must re-process the chunk-only source to fill vectors (got updated={}, \
         the idempotent deferred pass got {})",
        embed.updated,
        deferred_again.updated
    );
}

/// Bug #32, the document tier: a `Deferred` scan tracks a document that owes its vectors, but as not
/// embedded and not attempted, so nothing lands in LanceDB. The `embed` (Inline) pass persists the
/// `DocEntry` that says the embedding was attempted, the marker that the document is reachable via
/// `search_documents`. Embedder-independent: the `DocEntry` is written purely on the strength of the
/// embed mode, not on a vector being produced. A build extracts the document in-core only with
/// `intelligence`; without it that takes the `documents` component.
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn embed_pass_indexes_a_document_the_deferred_pass_tracks_as_owing_vectors() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let dir = tempfile::tempdir().expect("tempdir");
    git_init(dir.path());
    // `*.svg` is a default `[documents] exclude`; the pool reads basemind.toml, so clear it there.
    std::fs::write(
        dir.path().join("basemind.toml"),
        "\"$schema\" = \"v1\"\n[documents]\nexclude = []\n",
    )
    .expect("write config");
    std::fs::write(
        dir.path().join("notes.svg"),
        br#"<svg xmlns="http://www.w3.org/2000/svg"><text>photosynthesis chloroplast glucose oxygen</text></svg>"#,
    )
    .expect("write document");

    let deferred = pool
        .rescan(dir.path(), None, false, false, &ScanCancel::default())
        .expect("deferred scan")
        .0;
    assert!(
        deferred.docs_indexed >= 1,
        "the .svg file must route to the document tier (docs_indexed={})",
        deferred.docs_indexed
    );
    let after_deferred = pool
        .with_workspace(dir.path(), |store| store.lookup_doc("notes.svg").cloned())
        .expect("read after deferred")
        .expect("the deferred pass tracks a document that owes its vectors");
    assert!(
        !after_deferred.embedded && !after_deferred.embed_attempted,
        "the deferred pass must not mark the document embedded: {after_deferred:?}"
    );

    pool.rescan(dir.path(), None, false, true, &ScanCancel::default())
        .expect("inline embed scan");
    let tracked_after_inline = pool
        .with_workspace(dir.path(), |store| store.lookup_doc("notes.svg").is_some())
        .expect("read after inline");
    assert!(
        tracked_after_inline,
        "the inline embed pass must index the document so search_documents can reach it"
    );
}

#[test]
fn evict_idle_zero_drops_every_entry() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan");
    assert_eq!(pool.len(), 1);

    let dropped = pool.evict_idle(Duration::ZERO);
    assert_eq!(dropped, 1, "a zero idle window evicts everything");
    assert_eq!(pool.len(), 0);
}

#[test]
fn evict_vanished_roots_drops_only_entries_whose_root_is_gone() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let kept = workspace_with_sources();
    let removed = workspace_with_sources();
    for ws in [&kept, &removed] {
        pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
            .expect("scan");
    }
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.evict_vanished_roots(), 0, "every root still exists");

    let removed_path = removed.path().to_path_buf();
    drop(removed);
    assert!(
        !removed_path.exists(),
        "the root must be gone for this test to prove anything"
    );

    assert_eq!(pool.evict_vanished_roots(), 1, "only the removed root's entry goes");
    assert_eq!(pool.len(), 1);
    assert!(
        pool.entries()[0].root.exists(),
        "the surviving entry is the one with a root"
    );
}

/// Full rescans that pile up behind an identical in-flight full scan coalesce: both requests
/// capture the full-scan generation before blocking on the store lock, the winner walks the tree,
/// and the loser is served the winner's stats. A NON-coalesced second pass would have reported
/// `updated == 0, skipped_unchanged == 2` — both reporting `updated == 2` proves one walk ran.
/// This is the issue-#44 pile-up: N sessions each requesting a full rescan of the same monorepo.
#[test]
fn queued_identical_full_rescans_coalesce() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();

    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);

    std::thread::scope(|scope| {
        let a = scope.spawn(|| pool.rescan(ws.path(), None, true, false, &ScanCancel::default()));
        let b = scope.spawn(|| pool.rescan(ws.path(), None, true, false, &ScanCancel::default()));
        std::thread::sleep(Duration::from_millis(200));
        drop(guard);

        let (stats_a, cancelled_a) = a.join().expect("thread a").expect("rescan a");
        let (stats_b, cancelled_b) = b.join().expect("thread b").expect("rescan b");
        assert!(!cancelled_a && !cancelled_b);
        assert_eq!(stats_a.updated, 2, "one request performed the real walk");
        assert_eq!(
            stats_b.updated, 2,
            "the queued request was served the winner's stats, not a redundant re-walk"
        );
        assert_eq!(stats_a.skipped_unchanged, 0);
        assert_eq!(stats_b.skipped_unchanged, 0);
    });
}

/// Sequential full rescans must NOT coalesce: the second request captures the already-advanced
/// generation, so it walks the tree itself and correctly reports everything unchanged.
#[test]
fn sequential_full_rescans_do_not_coalesce() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();

    let first = pool
        .rescan(ws.path(), None, true, false, &ScanCancel::default())
        .expect("first full scan")
        .0;
    assert_eq!(first.updated, 2);

    let second = pool
        .rescan(ws.path(), None, true, false, &ScanCancel::default())
        .expect("second full scan")
        .0;
    assert_eq!(second.updated, 0, "a sequential rescan really re-walks");
    assert_eq!(second.skipped_unchanged, 2);
}

/// A request whose drain token is already tripped must fail fast as a cancelled pass — never
/// start its own tree walk. This covers the request that queued on the store mutex behind a
/// pass the drain cancelled: the cancelled pass never advances `full_scan_gen`, so generation
/// coalescing cannot catch it, and only this re-check stops a re-walk storm.
#[test]
fn a_tripped_cancel_token_fails_fast_without_walking() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();

    let tripped = ScanCancel::default();
    tripped.cancel();
    let (stats, cancelled) = pool
        .rescan(ws.path(), None, true, false, &tripped)
        .expect("a tripped token is a cancelled pass, not an error");
    assert!(cancelled, "the pass reports itself cancelled");
    assert_eq!(stats.scanned, 0, "no files were walked");

    let (stats, cancelled) = pool
        .rescan(ws.path(), None, true, false, &ScanCancel::default())
        .expect("a fresh token scans normally");
    assert!(!cancelled);
    assert_eq!(stats.scanned, 2, "the cancelled pass left no coalescing residue");
}

/// The pool is documented as *the* daemon choke point for issue #62 — relay, HTTP, the hosted read
/// stack and every forwarded rescan funnel through `get_or_open` — yet every existing test of that
/// refusal drives a front-end. Deleting the guard block, or moving it below `Store::open_with_holder`,
/// would leave all of them green. This pins both properties the choke point has to have: the
/// refusal itself, and that it lands BEFORE anything touches the disk.
#[test]
fn a_non_project_root_is_refused_without_minting_a_workspace_cache_dir() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(4);
    let plain = tempfile::tempdir().expect("tempdir");
    let root = plain.path().canonicalize().expect("canonicalize");
    std::fs::write(root.join("alpha.rs"), "pub fn alpha() {}\n").expect("write source");

    let error = pool
        .rescan(&root, None, false, false, &ScanCancel::default())
        .expect_err("a plain directory is not a project");
    match error {
        WorkspacePoolError::RootRefused { root: refused, message } => {
            assert_eq!(refused, root);
            assert!(
                message.contains("basemind init"),
                "the guidance is carried through: {message}"
            );
        }
        other => panic!("expected RootRefused, got {other:?}"),
    }
    assert!(
        !store::workspace_cache_dir(&root).exists(),
        "the refusal must precede the store open — a cache dir here means the guard moved below it"
    );
    assert_eq!(pool.len(), 0, "a refused root is never inserted into the pool");
}

/// `hello.root` reaches `get_or_open` raw off the wire, so a client can spell the filesystem root as
/// an ordinary-looking path. `std::path` normalizes neither `..` nor symlinks, so a purely syntactic
/// guard let `/..` through and the daemon opened `/` read-write. The refusal is unconditional, which
/// is why this needs no env fiddling — `tests/root_guard_smoke.rs` drives the same spellings with
/// `BASEMIND_ALLOW_ANY_ROOT=1` out-of-process, where setting the variable is actually sound.
#[test]
fn a_path_that_resolves_to_the_filesystem_root_is_refused() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(4);

    for spelling in ["/..", "/usr/..", "/tmp/../.."] {
        match pool.rescan(
            std::path::Path::new(spelling),
            None,
            false,
            false,
            &ScanCancel::default(),
        ) {
            Err(WorkspacePoolError::RootRefused { message, .. }) => assert!(
                message.contains("filesystem/volume root"),
                "{spelling} must be refused AS the filesystem root: {message}"
            ),
            other => panic!("{spelling} must be refused, got {other:?}"),
        }
    }
}

#[test]
fn a_changed_basemind_toml_replaces_the_cached_config_and_a_broken_one_keeps_it() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    let toml = ws.path().join("basemind.toml");

    std::fs::write(&toml, "\"$schema\" = \"v1\"\n[watch]\ndebounce_ms = 111\n").expect("write toml");
    let entry = pool.get_or_open(ws.path()).expect("open");
    assert_eq!(entry.config().watch.debounce_ms, 111);

    std::fs::write(&toml, "\"$schema\" = \"v1\"\n[watch]\ndebounce_ms = 2222\n").expect("rewrite toml");
    let entry = pool.get_or_open(ws.path()).expect("reopen");
    assert_eq!(entry.config().watch.debounce_ms, 2222, "the rewritten file is live");

    std::fs::write(&toml, "this is = not valid [toml").expect("break toml");
    let entry = pool.get_or_open(ws.path()).expect("reopen with a broken file");
    assert_eq!(
        entry.config().watch.debounce_ms,
        2222,
        "a file that does not load keeps the last good config"
    );
    assert_eq!(pool.len(), 1, "the entry (and its store) was reused, not rebuilt");
}

#[test]
fn pool_config_is_clamped_whatever_the_repo_asks_for() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    std::fs::write(
        ws.path().join("basemind.toml"),
        "\"$schema\" = \"v1\"\n[scan]\nmax_candidates = 0\n[resources]\nmax_footprint_mb = \"off\"\nmax_map_cache_mb = 0\n",
    )
    .expect("write toml");
    let config = pool.get_or_open(ws.path()).expect("open").config();
    use crate::config::daemon::{DEFAULT_MAX_CANDIDATES, DEFAULT_MAX_FOOTPRINT_MB, DEFAULT_MAX_MAP_CACHE_MB};
    assert_eq!(
        config.resources.max_footprint_mb,
        crate::config::MaxFootprint::Mebibytes(DEFAULT_MAX_FOOTPRINT_MB)
    );
    assert!((1..=DEFAULT_MAX_MAP_CACHE_MB).contains(&config.resources.max_map_cache_mb));
    assert!((1..=DEFAULT_MAX_CANDIDATES).contains(&config.scan.max_candidates));
}

#[test]
fn in_flight_operation_blocks_lru_eviction_and_idle_sweep() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(1);
    let ws1 = workspace_with_sources();
    let ws2 = workspace_with_sources();

    let entry = pool.get_or_open(ws1.path()).expect("open ws1");
    let busy = entry.begin_busy();
    assert_eq!(
        pool.evict_idle(Duration::ZERO),
        0,
        "a scanning entry is never idle-swept"
    );

    // ~keep Opening ws2 past the cap must not evict the scanning ws1: its `Arc` (and index lock) would
    // ~keep outlive the map entry and the next open of ws1 would fail on the lock.
    pool.get_or_open(ws2.path()).expect("open ws2");
    assert_eq!(pool.len(), 2, "the busy entry is kept past the cap");

    drop(busy);
    drop(entry);
    assert_eq!(
        pool.evict_idle(Duration::ZERO),
        2,
        "both entries are sweepable once idle"
    );
}

/// A workspace id is hot under one root only: a request carrying the same ids for another root must
/// be refused, never served the open entry — its scan reads `entry.root`, so serving it would index
/// another repository while reporting the requested path.
#[test]
fn the_same_workspace_id_under_a_different_root_is_refused() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let first = workspace_with_sources();
    let second = workspace_with_sources();
    let open = WorkspaceTarget::with_ids(first.path(), Some("shared-ws"), Some("group-one")).expect("first target");
    pool.rescan(&open, None, false, false, &ScanCancel::default())
        .expect("scan the first root");

    let other = WorkspaceTarget::with_ids(second.path(), Some("shared-ws"), Some("group-one")).expect("second target");
    match pool.rescan(&other, None, false, false, &ScanCancel::default()) {
        Err(WorkspacePoolError::RootConflict {
            workspace,
            open_root,
            requested_root,
        }) => {
            assert_eq!(workspace, "shared-ws");
            assert_eq!(open_root, canonical(&first));
            assert_eq!(requested_root, canonical(&second));
        }
        other => panic!("expected RootConflict, got {other:?}"),
    }
    assert_eq!(pool.len(), 1, "the refused request opened no second entry");
    assert_eq!(
        pool.with_workspace(&open, |store| store.identity.group.as_str().to_owned())
            .expect("the hot entry is unchanged"),
        "group-one"
    );
}

/// The refresh after a component install re-resolves the named files it is given, with no
/// re-extraction and no tree walk: it drops the facts the previous engine cached and recomputes them.
#[test]
fn refresh_resolution_recomputes_a_named_files_facts() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    // The pool stores the canonical root and the scanner strips exactly that prefix from its paths.
    let root = canonical(&ws);
    let target = WorkspaceTarget::at(&root);
    pool.hosted_rescan(&target, None, false, false, false).expect("scan");
    assert_eq!(pool.len(), 1);

    let entry = pool.entry(target.key()).expect("the scanned workspace is hot");
    let rref = {
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        let file = store
            .index
            .files
            .get(&crate::path::RelPath::new("alpha.rs"))
            .expect("alpha.rs indexed");
        // The facts the previous engine left: a real blob the resolve cache still accepts (every
        // key field matches), marked so a pass that did not drop it is visible.
        let mut stale = store
            .read_resolved_by_hex(&file.hash_hex)
            .expect("read the facts")
            .expect("alpha.rs has facts");
        stale.imports.push(crate::intel::model::ImportEdge {
            local: "stale".to_owned(),
            specifier: "./stale".to_owned(),
            imported: None,
            is_type: false,
            local_start: 0,
            module_only: false,
        });
        store
            .write_resolved_hex(&file.hash_hex, &stale)
            .expect("write the stale facts");
        store.blob_path_rref_hex(&file.hash_hex)
    };

    let names = [root.join("alpha.rs")];
    let (stats, cancelled) = pool
        .refresh_resolution(&target, &names, &ScanCancel::default())
        .expect("refresh resolution");
    assert!(!cancelled);
    assert_eq!(stats.updated, 0, "the refresh re-extracts nothing");
    assert!(rref.exists(), "the refresh computed the facts of the named file");
    let recomputed = {
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        let file = store
            .index
            .files
            .get(&crate::path::RelPath::new("alpha.rs"))
            .expect("alpha.rs indexed");
        store
            .read_resolved_by_hex(&file.hash_hex)
            .expect("read the facts")
            .expect("the facts are back")
    };
    assert!(
        recomputed.imports.iter().all(|edge| edge.local != "stale"),
        "the pass dropped the cached facts and recomputed them, not served them again"
    );

    // Only the named file: the sibling's facts are untouched, so the scope is the paths given.
    let beta = {
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        let file = store
            .index
            .files
            .get(&crate::path::RelPath::new("beta.rs"))
            .expect("beta.rs indexed");
        store.blob_path_rref_hex(&file.hash_hex)
    };
    assert!(beta.exists(), "an unnamed file keeps its facts");
}

/// A refresh whose cached facts cannot be dropped fails rather than scanning over them, and leaves
/// the workspace usable: the pass it would have run would read the facts it was meant to replace.
#[test]
fn a_refresh_that_cannot_drop_the_cached_facts_fails_without_scanning() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    // A body no other test writes: the blob store is content-addressed and shared by the whole test
    // binary, so a fixture every test holds would let a parallel test recreate the blob between the
    // remove and the block. ~keep
    let unique = format!(
        "pub fn unique_{}() -> u32 {{ 7 }}\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    );
    std::fs::write(ws.path().join("unique.rs"), &unique).expect("write unique.rs");
    let root = canonical(&ws);
    let target = WorkspaceTarget::at(&root);
    pool.hosted_rescan(&target, None, false, false, false).expect("scan");
    let entry = pool.entry(target.key()).expect("the scanned workspace is hot");
    let rref = {
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        let file = store
            .index
            .files
            .get(&crate::path::RelPath::new("unique.rs"))
            .expect("unique.rs indexed");
        store.blob_path_rref_hex(&file.hash_hex)
    };
    let facts = std::fs::read(&rref).expect("the facts were written");
    std::fs::remove_file(&rref).expect("drop the facts");
    // A directory in the blob's place cannot be removed by the drop, whatever the platform.
    std::fs::create_dir(&rref).expect("block the facts path");

    let names = [root.join("unique.rs")];
    assert!(
        pool.refresh_resolution(&target, &names, &ScanCancel::default())
            .is_err(),
        "a blob that cannot be dropped fails the refresh instead of reporting a no-op"
    );
    assert!(
        pool.entry(target.key()).is_some(),
        "the error leaves the workspace hot and usable"
    );

    std::fs::remove_dir(&rref).expect("unblock the facts path");
    std::fs::write(&rref, facts).expect("restore the stale facts");
    let (stats, cancelled) = pool
        .refresh_resolution(&target, &names, &ScanCancel::default())
        .expect("a refresh once the path is free again");
    assert!(!cancelled);
    assert_eq!(stats.updated, 0, "the refresh re-extracts nothing");
    assert!(rref.exists(), "and it recomputed the facts");
}
