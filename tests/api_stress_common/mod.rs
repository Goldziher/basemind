//! Shared fixtures of the `api_stress_*` integration tests: a small synthetic corpus, one-call scan
//! helpers over the public scanner API, a content fingerprint of a scanned store and a panic-catching
//! wrapper. The helpers use the engine's public API only.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use basemind::api::{
    CallControl, Config, ConfigSource, DataRoot, EmbedMode, Engine, EngineConfig, EngineError, Request, Response,
    ScanCancel, ScanError, ScanReport, ScanSource, Store, VIEW_WORKING, Workspace, WorkspaceSpec,
};

/// Number of `.rs` files of the standard corpus.
pub const CORPUS_FILES: usize = 24;

/// Route every test of the binary at one throwaway data home.
pub fn init() {
    basemind::store::init_isolated_cache();
}

/// A scan config with embedding off, so no test downloads a model.
pub fn scan_config() -> Config {
    let mut config = basemind::config::default_for_root(Path::new("."));
    config.documents.embed = false;
    config.code_search.embed = false;
    config
}

/// Run `git` in `dir`, with an identity so a commit works under any host configuration.
pub fn git(dir: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// An initialised repository with no commit.
pub fn git_init(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

/// Commit everything under `dir`.
pub fn git_commit_all(dir: &Path) {
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "corpus"]);
}

/// The text of corpus file `index`, in its first or second version.
pub fn corpus_text(index: usize, second_version: bool) -> String {
    let extra = if second_version {
        format!("pub fn extra_v2_{index}() {{}}\n")
    } else {
        String::new()
    };
    format!("pub fn f{index}() {{ g{index}(); }}\npub fn g{index}() {{}}\npub struct S{index};\n{extra}")
}

/// Write `files` Rust files `m0.rs` .. into `dir`.
pub fn write_corpus(dir: &Path, files: usize) {
    for index in 0..files {
        std::fs::write(dir.join(format!("m{index}.rs")), corpus_text(index, false)).expect("write a corpus file");
    }
}

/// Make the corpus under `dir` unique to `salt`. Blobs are content addressed and shared by every test
/// of the process, so a test that damages cache files must not share them with the others.
pub fn salt_corpus(dir: &Path, files: usize, salt: &str) {
    for index in 0..files {
        let path = dir.join(format!("m{index}.rs"));
        let mut text = std::fs::read_to_string(&path).expect("read a corpus file");
        text.push_str(&format!("// salt {salt}\n"));
        std::fs::write(&path, text).expect("salt a corpus file");
    }
}

/// Rewrite `m0.rs` with its second version.
pub fn write_second_version(dir: &Path) {
    std::fs::write(dir.join("m0.rs"), corpus_text(0, true)).expect("rewrite m0.rs");
}

/// One working-tree scan of `root` under `cancel`.
pub fn scan_with(root: &Path, cancel: &ScanCancel) -> Result<ScanReport, ScanError> {
    let mut store = Store::open(root, VIEW_WORKING)?;
    basemind::scanner::scan_with_cancel(
        root,
        &mut store,
        &scan_config(),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        cancel,
        basemind::retrieval_wiring::backend(),
    )
}

/// A named rescan of the corpus files `m0.rs` .. : the repair path for a damaged cache entry, since a
/// full scan answers an unchanged file from its entry without reading its blobs.
pub fn rescan_named(root: &Path, files: usize) -> Result<ScanReport, ScanError> {
    let mut store = Store::open(root, VIEW_WORKING)?;
    let paths: Vec<std::path::PathBuf> = (0..files).map(|index| root.join(format!("m{index}.rs"))).collect();
    basemind::scanner::scan_named_paths_with_observer(
        root,
        &mut store,
        &scan_config(),
        &paths,
        EmbedMode::Inline,
        &ScanCancel::new(),
        &mut basemind::scanner::NullObserver,
        basemind::retrieval_wiring::backend(),
    )
}

/// One uncancelled working-tree scan of `root`.
pub fn scan_once(root: &Path) -> Result<ScanReport, ScanError> {
    scan_with(root, &ScanCancel::new())
}

/// A scan that must succeed.
pub fn scan_ok(root: &Path) -> ScanReport {
    scan_once(root).unwrap_or_else(|error| panic!("scan of {} failed: {error}", root.display()))
}

/// Whether `error` is another writer holding the index: the caller retries.
pub fn is_contention(error: &ScanError) -> bool {
    matches!(error, ScanError::Store(inner) if inner.is_lock_contention())
}

/// Files this report's pass saw: re-extracted plus found unchanged.
pub fn files_seen(report: &ScanReport) -> usize {
    report.stats.updated + report.stats.skipped_unchanged
}

/// What an index answers about the standard corpus: which files it lists and which symbol queries
/// find. Two indexes of equal content have equal fingerprints whatever root they were scanned at.
pub fn fingerprint(root: &Path, files: usize) -> Vec<String> {
    let store = Store::open(root, VIEW_WORKING).expect("open the store to fingerprint it");
    let mut out = Vec::new();
    for index in 0..files {
        let name = format!("m{index}.rs");
        out.push(format!("{name} indexed={}", store.lookup(name.as_str()).is_some()));
    }
    for needle in ["f", "g", "S", "extra_v2", "no_such_symbol"] {
        let hits = basemind::query::search_symbols(&store, needle, None).expect("search symbols");
        let mut rows: Vec<String> = hits
            .iter()
            .map(|hit| format!("{}:{}", hit.path.to_str_lossy(), hit.symbol.name))
            .collect();
        rows.sort();
        out.push(format!("{needle}: {rows:?}"));
    }
    out
}

/// The engine of this process's isolated data home.
pub fn process_engine() -> Engine {
    init();
    Engine::new(EngineConfig::clone(&basemind::config::engine::current())).expect("an engine on the process home")
}

/// The data home of this process, for tests that compare homes.
pub fn process_home() -> DataRoot {
    init();
    DataRoot::current()
}

/// A workspace spec over `root` with embedding off; `boot_scan` runs the first scan on open.
pub fn spec(root: &Path, boot_scan: bool) -> WorkspaceSpec {
    WorkspaceSpec::path(root)
        .config(ConfigSource::Explicit(Arc::new(scan_config())))
        .run_boot_scan(boot_scan)
}

/// Open a workspace over `root`.
pub fn open_workspace(engine: &Engine, root: &Path, boot_scan: bool) -> Result<Workspace, EngineError> {
    Workspace::open(engine, spec(root, boot_scan))
}

/// Run one request given as wire JSON. A request that does not parse is the caller's `Err(None)`.
pub fn call_json(ws: &Workspace, wire: &serde_json::Value) -> Result<Result<Response, EngineError>, serde_json::Error> {
    let request: Request = serde_json::from_value(wire.clone())?;
    Ok(ws.call(request, &CallControl::none()))
}

/// Run `body`, turning a panic into an `Err` carrying its message.
pub fn caught<T>(body: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a non-string panic payload".to_owned())
    })
}

/// Run `body`, failing the test with `label` when it panics.
pub fn no_panic<T>(label: &str, body: impl FnOnce() -> T) -> T {
    caught(body).unwrap_or_else(|message| panic!("{label} panicked: {message}"))
}

/// A deterministic xorshift64 stream, for fixed-seed "random" choices.
pub struct Seeded(pub u64);

impl Seeded {
    /// The next value of the stream.
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}
