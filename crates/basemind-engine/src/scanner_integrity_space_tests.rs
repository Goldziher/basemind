//! The free-space check a full scan runs once its candidates are known, against a faked free figure.

use super::tests::one_file_repo;
use crate::config::ConfigV1;
use crate::disk_space::{self, BLOBS_PER_SOURCE, DEFAULT_HEADROOM_MB, INDEX_PER_SOURCE, INDEX_REWRITE};
use crate::scanner::{EmbedMode, ScanError, ScanReport, ScanSource, scan};
use crate::store::{Store, VIEW_STAGED, VIEW_WORKING, init_isolated_cache, view_name_for_rev};

/// What [`one_file_repo`] writes to `alpha.rs`.
const ALPHA: &[u8] = b"pub fn alpha() -> u32 { 1 }\n";
const BETA: &[u8] = b"pub fn beta() -> u32 { 2 }\n";
const GAMMA: &[u8] = b"pub fn gamma() -> u32 { 3 }\n";
/// Room for the index the refused passes wrote before a later pass is let through.
const SLACK: u64 = 64 << 20;

fn scan_with_free(root: &std::path::Path, store: &mut Store, free: u64) -> Result<ScanReport, ScanError> {
    scan_source_with_free(root, store, ScanSource::WorkingTree, free)
}

fn scan_source_with_free(
    root: &std::path::Path,
    store: &mut Store,
    source: ScanSource,
    free: u64,
) -> Result<ScanReport, ScanError> {
    disk_space::fake_free_bytes(Some(free));
    let outcome = scan(
        root,
        store,
        &ConfigV1::with_defaults(),
        source,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    );
    disk_space::fake_free_bytes(None);
    outcome
}

fn git(root: &std::path::Path, args: &[&str]) {
    let status = crate::testing::git_command()
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn refusal(outcome: Result<ScanReport, ScanError>) -> disk_space::InsufficientSpace {
    match outcome {
        Err(ScanError::InsufficientSpace(refusal)) => refusal,
        other => panic!("expected a free-space refusal, got {other:?}"),
    }
}

fn len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("fixture size")
}

/// A first scan starts from an empty index, so an estimate of the index alone let it through with
/// little more than the headroom free. It is now charged for the source it extracts: the free figure
/// that covers the index and the headroom, and everything but one byte of the rest, is refused
/// before any file is extracted, and a figure that covers it all scans.
#[test]
fn a_first_scan_that_cannot_fit_its_source_is_refused_and_one_that_fits_runs() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    std::fs::write(root.join("beta.rs"), BETA).expect("write");
    std::fs::write(root.join("data.bin"), [0u8; 4096]).expect("a file no grammar claims");
    let mut store = Store::open(root, VIEW_WORKING).expect("open");

    let first = refusal(scan_with_free(root, &mut store, 0));
    let source = len(ALPHA) + len(BETA);
    assert_eq!(first.free_bytes, 0);
    assert_eq!(
        first.estimate.source_bytes, source,
        "only the files with a grammar count"
    );
    assert!(!first.estimate.vectors, "the default config embeds no code");
    assert_eq!(first.estimate.headroom_bytes, DEFAULT_HEADROOM_MB << 20);
    assert_eq!(first.estimate.blob_growth(), BLOBS_PER_SOURCE.of(source));
    assert_eq!(
        first.estimate.index_growth(),
        INDEX_REWRITE.of(first.estimate.index_bytes) + INDEX_PER_SOURCE.of(source)
    );
    assert_eq!(first.required_bytes, first.estimate.required_bytes());
    assert!(store.index.files.is_empty(), "a refused scan indexes nothing");

    let short = first.required_bytes - 1;
    let index_only = INDEX_REWRITE.of(first.estimate.index_bytes) + first.estimate.headroom_bytes;
    assert!(
        short >= index_only,
        "the index-only estimate would have let this scan through"
    );
    let second = refusal(scan_with_free(root, &mut store, short));
    assert_eq!(second.free_bytes, short);
    assert_eq!(second.estimate.source_bytes, source);
    assert!(store.index.files.is_empty(), "a refused scan indexes nothing");

    scan_with_free(root, &mut store, second.required_bytes + SLACK).expect("a scan with room runs");
    assert!(store.lookup("alpha.rs").is_some());
    assert!(store.lookup("beta.rs").is_some());
}

/// A rescan is charged for the index it rewrites and for the files no file map lists yet, not for
/// the files it already indexed.
#[test]
fn a_rescan_is_charged_only_for_the_files_the_file_map_does_not_list() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    scan_with_free(root, &mut store, u64::MAX).expect("first scan");

    let rescan = refusal(scan_with_free(root, &mut store, 0));
    assert_eq!(rescan.estimate.source_bytes, 0);
    assert!(rescan.estimate.index_bytes > 0, "the first scan wrote an index");
    assert_eq!(
        rescan.estimate.index_growth(),
        INDEX_REWRITE.of(rescan.estimate.index_bytes)
    );

    std::fs::write(root.join("gamma.rs"), GAMMA).expect("write");
    let grown = refusal(scan_with_free(root, &mut store, 0));
    assert_eq!(grown.estimate.source_bytes, len(GAMMA));
}

/// A staged or rev scan extracts blobs from git, so it is charged their sizes, not the working
/// tree's: a committed file deleted from the working tree still costs its blob, and one rewritten
/// there costs the committed bytes, not the larger file on disk.
#[test]
fn a_git_backed_scan_is_charged_its_blob_sizes_not_the_working_tree() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    std::fs::write(root.join("beta.rs"), BETA).expect("write");
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "init"]);
    std::fs::remove_file(root.join("beta.rs")).expect("remove beta from the working tree");
    std::fs::write(root.join("alpha.rs"), [ALPHA, GAMMA].concat()).expect("grow alpha on disk");
    let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));
    let head = repo.resolve_rev("HEAD").expect("head");

    let sources = [
        (VIEW_STAGED.to_string(), ScanSource::Staged(repo.clone())),
        (
            view_name_for_rev(&head[..7]),
            ScanSource::Rev {
                repo: repo.clone(),
                sha: head.clone(),
            },
        ),
    ];
    for (view, source) in sources {
        let mut store = Store::open(root, &view).expect("open view");
        let refused = refusal(scan_source_with_free(root, &mut store, source, 0));
        assert_eq!(
            refused.estimate.source_bytes,
            len(ALPHA) + len(BETA),
            "{view} is charged the committed blobs"
        );
    }
}

/// A conflicted path has an index entry per stage. A staged scan extracts the stage
/// [`crate::git::Repo::read_blob_staged`] reads, so it is charged that stage's blob, not the larger
/// one of another stage.
#[test]
fn a_conflicted_path_is_charged_the_stage_a_staged_scan_reads() {
    let dir = one_file_repo();
    let root = dir.path();
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("x.rs"), BETA).expect("write the base");
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    git(root, &["checkout", "-qb", "side"]);
    std::fs::write(root.join("x.rs"), GAMMA).expect("write theirs");
    git(root, &["commit", "-qam", "theirs"]);
    git(root, &["checkout", "-q", "-"]);
    let ours = [ALPHA, GAMMA, BETA].concat();
    std::fs::write(root.join("x.rs"), &ours).expect("write ours");
    git(root, &["commit", "-qam", "ours"]);
    let merge = crate::testing::git_command()
        .args(["merge", "-q", "side", "-m", "merge"])
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .output()
        .expect("git in PATH");
    assert!(
        !merge.status.success(),
        "both sides changed x.rs, so the merge conflicts"
    );
    let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));

    let read = repo.read_blob_staged("x.rs").expect("read").expect("x.rs is staged");
    assert_eq!(read, BETA, "a staged read takes the merge base");
    assert_eq!(repo.staged_blob_sizes(["x.rs"]).expect("sizes"), [len(BETA)]);
    assert_eq!(
        repo.staged_blob_sizes(["alpha.rs"]).expect("sizes"),
        [len(ALPHA)],
        "stage 0"
    );
}

/// A refused scan must leave the per-view index of an older release where it was: the refusal came
/// after the writer open, which used to delete it, so the user was left with no index under either
/// release (issue #438). It goes once a scan passes the check.
#[test]
fn a_refused_scan_keeps_the_legacy_per_view_index_and_a_passing_one_reaps_it() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    let view_dir = crate::data_root::DataRoot::current()
        .workspace_cache_dir(root)
        .join(crate::store::VIEWS_DIR)
        .join(VIEW_WORKING);
    std::fs::create_dir_all(&view_dir).expect("view dir");
    drop(crate::index::IndexDb::open(&view_dir).expect("write a per-view index"));
    let legacy = view_dir.join(crate::index::INDEX_DIR);
    assert!(legacy.is_dir());

    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    refusal(scan_with_free(root, &mut store, 0));
    assert!(legacy.is_dir(), "a refusal leaves the old release's index in place");

    scan_with_free(root, &mut store, u64::MAX).expect("a volume with room scans");
    assert!(!legacy.exists(), "the scan that passed the check reaps the old index");
}
