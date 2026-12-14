use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ahash::AHashMap;

use super::*;
use crate::path::RelPath;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use crate::scanner_checkout::CheckoutIndex;
use crate::store::VIEW_WORKING;

/// Each body opens with a line naming this module, so the content-addressed blobs of the process
/// are never served from another test's identical file.
const FILES: [(&str, &str); 3] = [
    ("src/a.rs", "// scanner-seed\npub fn alpha() -> u32 { 1 }\n"),
    ("src/b.rs", "// scanner-seed\npub fn beta() -> u32 { 2 }\n"),
    ("src/c.rs", "// scanner-seed\npub fn gamma() -> u32 { 3 }\n"),
];

fn config(code_search: bool, seed: bool) -> Config {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.code_search.enabled = code_search;
    config.code_search.embed = false;
    config.scan.seed_worktree_map = seed;
    config
}

fn git(root: &Path, args: &[&str]) {
    let output = crate::testing::git_command()
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn age(path: &Path) {
    let when = SystemTime::now() - Duration::from_secs(3600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(when)
        .expect("set mtime");
}

/// An indexed checkout and three linked worktrees of its commit, whose files are an hour old and
/// whose staging indexes are refreshed, so no entry is racily clean.
struct Worktrees {
    _dir: tempfile::TempDir,
    main: PathBuf,
    linked: [PathBuf; 3],
}

fn worktrees() -> Worktrees {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let base = crate::testing::canonical_path(dir.path());
    let main = base.join("main");
    std::fs::create_dir_all(&main).expect("mkdir");
    std::fs::write(main.join("basemind.toml"), "[scan]\n").expect("marker");
    for (rel, body) in FILES {
        let path = main.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write");
        age(&path);
    }
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "base"]);
    let linked = ["one", "two", "three"].map(|name| {
        let root = base.join(name);
        git(
            &main,
            &["worktree", "add", "-q", root.to_str().expect("utf8"), "-b", name],
        );
        for (rel, _) in FILES {
            age(&root.join(rel));
        }
        git(&root, &["update-index", "--really-refresh"]);
        root
    });
    Worktrees {
        _dir: dir,
        main,
        linked,
    }
}

fn run(root: &Path, store: &mut Store, config: &Config) -> ScanReport {
    scan(
        root,
        store,
        config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        Retrieval::none(),
    )
    .expect("scan")
}

fn indexed(root: &Path, config: &Config) -> (Store, ScanReport) {
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    let report = run(root, &mut store, config);
    (store, report)
}

fn opened_source_files(root: &Path) -> Vec<String> {
    let mut opened: Vec<String> = crate::scanner_file::OPENED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .filter(|rel| FILES.iter().any(|(name, _)| name == rel))
        .collect();
    opened.sort();
    opened
}

/// The fields of an entry that describe the content, not the stamp this worktree gave it.
fn content_of(entry: &FileEntry) -> FileEntry {
    FileEntry {
        mtime: 0,
        ..entry.clone()
    }
}

fn assert_same_entries(left: &Store, right: &Store) {
    for (rel, _) in FILES {
        let (a, b) = (left.lookup(rel).expect("indexed"), right.lookup(rel).expect("indexed"));
        assert_eq!(content_of(a), content_of(b), "{rel}");
    }
}

#[test]
fn a_worktree_of_an_indexed_tree_is_indexed_without_reading_its_files() {
    for code_search in [false, true] {
        let trees = worktrees();
        let [control, seeded, _] = &trees.linked;
        indexed(&trees.main, &config(code_search, false));

        let (control_store, control_report) = indexed(control, &config(code_search, false));
        let (seeded_store, seeded_report) = indexed(seeded, &config(code_search, true));

        assert_eq!(
            opened_source_files(control),
            FILES.map(|(rel, _)| rel.to_string()),
            "without the seed every file is read (code_search={code_search})"
        );
        assert_eq!(
            opened_source_files(seeded),
            Vec::<String>::new(),
            "with the seed no file is read (code_search={code_search})"
        );
        assert_same_entries(&control_store, &seeded_store);
        let (a, b) = (control_report.stats, seeded_report.stats);
        assert_eq!(
            (
                a.updated,
                a.reused_extraction,
                a.skipped_unchanged,
                a.read_failed,
                a.extract_failed
            ),
            (
                b.updated,
                b.reused_extraction,
                b.skipped_unchanged,
                b.read_failed,
                b.extract_failed
            ),
            "the scan reports the same outcome (code_search={code_search})"
        );
    }
}

#[test]
fn a_seeded_view_is_unchanged_on_its_next_scan() {
    let trees = worktrees();
    let [_, seeded, _] = &trees.linked;
    indexed(&trees.main, &config(true, false));
    let (mut store, _) = indexed(seeded, &config(true, true));

    let report = run(seeded, &mut store, &config(true, true));

    assert_eq!(report.stats.updated, 0);
    assert!(report.stats.skipped_unchanged >= FILES.len());
}

#[test]
fn a_tree_that_differs_from_the_donors_is_read_in_full_and_indexed_correctly() {
    let trees = worktrees();
    let [_, seeded, _] = &trees.linked;
    let (main_store, _) = indexed(&trees.main, &config(true, false));
    std::fs::write(
        seeded.join("src/a.rs"),
        "// scanner-seed\npub fn alpha() -> u32 { 9 }\n",
    )
    .expect("edit");
    git(seeded, &["add", "src/a.rs"]);
    git(seeded, &["commit", "-q", "-m", "edit a"]);

    let (store, _) = indexed(seeded, &config(true, true));

    assert_eq!(
        opened_source_files(seeded),
        FILES.map(|(rel, _)| rel.to_string()),
        "a different tree has no donor, so every file is read"
    );
    assert_ne!(
        store.lookup("src/a.rs").expect("indexed").hash_hex,
        main_store.lookup("src/a.rs").expect("indexed").hash_hex
    );
    for rel in ["src/b.rs", "src/c.rs"] {
        assert_eq!(
            content_of(store.lookup(rel).expect("indexed")),
            content_of(main_store.lookup(rel).expect("indexed")),
            "{rel}"
        );
    }
}

#[test]
fn a_torn_donor_map_leaves_the_scan_as_it_is_without_a_seed() {
    let trees = worktrees();
    let [control, seeded, _] = &trees.linked;
    let (main_store, _) = indexed(&trees.main, &config(true, false));
    let view = main_store.basemind_dir.join(crate::store::VIEWS_DIR).join(VIEW_WORKING);
    drop(main_store);
    let map = view.join(crate::store::INDEX_FILE);
    let whole = std::fs::read(&map).expect("donor map");
    std::fs::write(&map, &whole[..whole.len() / 2]).expect("tear the map");

    let (seeded_store, _) = indexed(seeded, &config(true, true));
    let (control_store, _) = indexed(control, &config(true, false));

    assert_eq!(opened_source_files(seeded), FILES.map(|(rel, _)| rel.to_string()));
    assert_same_entries(&control_store, &seeded_store);
}

#[test]
fn a_dirty_work_tree_is_not_seeded() {
    let trees = worktrees();
    let [_, seeded, _] = &trees.linked;
    indexed(&trees.main, &config(true, false));
    std::fs::write(seeded.join("notes.txt"), "untracked\n").expect("write");

    indexed(seeded, &config(true, true));

    assert_eq!(opened_source_files(seeded), FILES.map(|(rel, _)| rel.to_string()));
}

#[test]
fn a_view_that_already_holds_entries_is_never_seeded() {
    let trees = worktrees();
    let [_, seeded, _] = &trees.linked;
    indexed(&trees.main, &config(true, false));
    let mut store = Store::open(seeded, VIEW_WORKING).expect("open");
    assert!(
        crate::store_seed::donor_files(&store, seeded, &config(true, true)).is_some(),
        "an empty view of the same tree finds the donor"
    );
    store.upsert(
        "src/a.rs",
        FileEntry {
            hash_hex: "00".repeat(32),
            language: "rust".to_string(),
            size_bytes: 1,
            mtime: 1,
            extract_epoch: crate::extract::EXTRACT_EPOCH,
            content_key: None,
            lines: 1,
            git_oid: None,
            chunk_stamp: None,
        },
    );

    assert!(crate::store_seed::donor_files(&store, seeded, &config(true, true)).is_none());
}

/// Everything `vouched_entry` needs for one indexed file of a checkout, with the donor entry the
/// scan would have recorded for it.
struct Evidence {
    _trees: Worktrees,
    root: PathBuf,
    filters: Filters,
    store: Store,
    entry: FileEntry,
}

fn evidence() -> Evidence {
    let trees = worktrees();
    let (donor, _) = indexed(&trees.main, &config(false, false));
    let entry = donor.lookup("src/a.rs").expect("indexed").clone();
    let root = trees.linked[0].clone();
    let mut filters = Filters::build(&config(false, true), Vec::new(), Retrieval::none()).expect("filters");
    filters.checkout = CheckoutIndex::load(&root);
    assert!(filters.checkout.is_some(), "the linked worktree has a staging index");
    let store = Store::open(&root, VIEW_WORKING).expect("open");
    let mut evidence = Evidence {
        _trees: trees,
        root,
        filters,
        store,
        entry,
    };
    evidence.donate();
    evidence
}

impl Evidence {
    fn donate(&mut self) {
        let mut map = AHashMap::new();
        map.insert(RelPath::from("src/a.rs"), self.entry.clone());
        self.filters.seed = Some(map);
    }

    fn lang(&self) -> crate::lang::LangId {
        self.filters.detect_lang("src/a.rs").lang().expect("rust")
    }

    fn vouched(&self) -> bool {
        vouched_entry(&self.root, "src/a.rs", &self.filters, &self.store, self.lang()).is_some()
    }

    fn with_entry(mut self, change: impl FnOnce(&mut FileEntry)) -> Self {
        change(&mut self.entry);
        self.donate();
        self
    }
}

#[test]
fn a_file_the_checkout_index_vouches_for_is_taken_from_the_donor() {
    assert!(evidence().vouched());
}

#[test]
fn a_donor_entry_that_does_not_describe_the_file_is_not_taken() {
    let cases: Vec<(&str, Evidence)> = vec![
        (
            "another blob id",
            evidence().with_entry(|e| e.git_oid = Some("1".repeat(40))),
        ),
        ("no blob id", evidence().with_entry(|e| e.git_oid = None)),
        ("another size", evidence().with_entry(|e| e.size_bytes += 1)),
        (
            "another language",
            evidence().with_entry(|e| e.language = "python".to_string()),
        ),
        (
            "an older extract epoch",
            evidence().with_entry(|e| e.extract_epoch = crate::extract::EXTRACT_EPOCH - 1),
        ),
        ("no content rows", evidence().with_entry(|e| e.content_key = None)),
        ("no line count", evidence().with_entry(|e| e.lines = 0)),
    ];
    for (name, evidence) in cases {
        assert!(!evidence.vouched(), "{name} must not be taken");
    }
}

#[test]
fn a_file_the_checkout_index_does_not_vouch_for_is_not_taken() {
    let edited = evidence();
    std::fs::write(
        edited.root.join("src/a.rs"),
        "// scanner-seed\npub fn alpha() -> u32 { 7 }\n",
    )
    .expect("edit");
    assert!(!edited.vouched(), "an edited file");

    let mut unindexed = evidence();
    unindexed.filters.checkout = None;
    assert!(!unindexed.vouched(), "no staging index");
}

#[test]
fn a_view_that_names_the_path_already_takes_nothing_from_the_donor() {
    let mut named = evidence();
    let own = named.entry.clone();
    named.store.upsert("src/a.rs", own);
    assert!(!named.vouched());
}

#[cfg(unix)]
#[test]
fn a_link_is_not_vouched_for_by_the_file_it_points_at() {
    let linked = evidence();
    let target = linked.root.join("src/b.rs");
    let path = linked.root.join("src/a.rs");
    std::fs::remove_file(&path).expect("remove");
    std::os::unix::fs::symlink(&target, &path).expect("link");
    assert!(!linked.vouched());
}

#[test]
fn a_donor_whose_blobs_are_gone_is_not_taken() {
    let torn = evidence().with_entry(|e| e.hash_hex = "00".repeat(32));
    assert!(torn.vouched(), "only the blobs are missing");
    let mut batch = WorkerIndexBatch::new(&torn.store, None);
    let lang = torn.lang();
    let result = seeded_file(
        &torn.root,
        "src/a.rs",
        &torn.filters,
        &torn.store,
        &config(false, true),
        lang,
        EmbedMode::Inline,
        &mut batch,
    );
    assert!(result.is_none());
}
