use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::call_control::CallControl;
use crate::config::Config;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

const FILES: [(&str, &str); 3] = [
    ("src/a.rs", "pub fn alpha() -> u32 { 1 }\n"),
    ("src/b.rs", "pub fn beta() -> u32 { 2 }\n"),
    ("src/c.rs", "pub fn gamma() -> u32 { 3 }\n"),
];

fn control() -> CallControl {
    CallControl::new()
}

fn config() -> Config {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.code_search.enabled = false;
    config
}

fn marked_root() -> tempfile::TempDir {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("basemind.toml"), "[scan]\n").expect("marker");
    dir
}

fn scan_source(root: &Path, source: ScanSource, config: &Config) -> Store {
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    scan(root, &mut store, config, source, EmbedMode::Inline, Retrieval::none()).expect("scan");
    store
}

/// The file map of `store` for `FILES`: path, content hash, size and language.
fn file_map(store: &Store) -> Vec<(String, String, u64, String)> {
    FILES
        .iter()
        .map(|(rel, _)| {
            let entry = store.lookup(rel).unwrap_or_else(|| panic!("{rel} is indexed"));
            (
                (*rel).to_string(),
                entry.hash_hex.clone(),
                entry.size_bytes,
                entry.language.clone(),
            )
        })
        .collect()
}

fn checked_out() -> Vec<(String, String, u64, String)> {
    let dir = marked_root();
    for (rel, body) in FILES {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    file_map(&scan_source(dir.path(), ScanSource::WorkingTree, &config()))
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

#[test]
fn a_memory_tree_lists_and_reads_its_files() {
    let tree = MemTreeSource::new(FILES);
    let mut listed = tree.list(&control()).expect("list");
    listed.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.path.to_str_lossy().into_owned())
            .collect::<Vec<_>>(),
        vec!["src/a.rs", "src/b.rs", "src/c.rs"]
    );
    assert_eq!(listed[0].size, FILES[0].1.len() as u64);
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), u64::MAX, &control())
            .expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
    assert_eq!(
        tree.read(&RelPath::from("missing.rs"), u64::MAX, &control())
            .expect("read"),
        None
    );
}

#[test]
fn a_memory_tree_refuses_a_file_over_the_allowed_size_without_copying_it() {
    let tree = MemTreeSource::new(FILES);
    let size = FILES[0].1.len() as u64;
    assert!(matches!(
        tree.read(&RelPath::from("src/a.rs"), size - 1, &control()),
        Err(SourceError::TooLarge { size: found }) if found == size
    ));
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), size, &control()).expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
}

#[test]
fn a_list_and_a_read_stop_when_the_call_is_cancelled() {
    let cancel = CallControl::new().with_cancel(crate::scanner::ScanCancel::new());
    let tree = MemTreeSource::new(FILES);
    cancel.cancel_token().cancel();
    assert!(matches!(tree.list(&cancel), Err(SourceError::Cancelled)));
    assert!(matches!(
        tree.read(&RelPath::from("src/a.rs"), u64::MAX, &cancel),
        Err(SourceError::Cancelled)
    ));
}

#[test]
fn a_memory_tree_scan_matches_the_working_tree_scan_and_ignores_the_disk() {
    let expected = checked_out();
    let root = marked_root();
    // A file of the same name on disk with other bytes must not be what the scan reads.
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/a.rs"), "pub fn on_disk_only() {}\n").unwrap();
    let store = scan_source(
        root.path(),
        ScanSource::Custom(Arc::new(MemTreeSource::new(FILES))),
        &config(),
    );
    assert_eq!(file_map(&store), expected);
    assert!(
        store
            .lookup("src/a.rs")
            .is_some_and(|entry| entry.size_bytes == FILES[0].1.len() as u64)
    );
}

/// A source with no root writes no status sidecar and leaves no scan breadcrumb: there is no
/// directory for either to describe.
#[test]
fn a_scan_over_a_rootless_tree_writes_no_directory_evidence() {
    let root = marked_root();
    let store = scan_source(
        root.path(),
        ScanSource::Custom(Arc::new(MemTreeSource::new(FILES))),
        &config(),
    );
    assert!(store.lookup("src/a.rs").is_some(), "the files are indexed");
    assert!(!store.basemind_dir.join("status.json").exists(), "no sidecar");
    assert!(
        !crate::scan_evidence::inflight_path(&store.basemind_dir).exists(),
        "no breadcrumb"
    );
}

#[test]
fn a_bare_repository_commit_scans_like_the_checked_out_tree() {
    let expected = checked_out();
    let scratch = tempfile::tempdir().expect("tempdir");
    let normal = crate::testing::canonical_path(scratch.path()).join("normal");
    std::fs::create_dir_all(&normal).unwrap();
    git(&normal, &["init", "-q", "-b", "main"]);
    git(&normal, &["config", "commit.gpgsign", "false"]);
    for (rel, body) in FILES {
        let path = normal.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(&normal, &["add", "."]);
    git(&normal, &["commit", "-qm", "init"]);
    let bare = crate::testing::canonical_path(scratch.path()).join("mirror.git");
    git(
        scratch.path(),
        &[
            "clone",
            "-q",
            "--bare",
            normal.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );

    let repo = Arc::new(crate::git::Repo::open_bare(&bare).expect("bare"));
    let tree = GitTreeSource::new(repo, "HEAD").expect("tree");
    assert_eq!(tree.sha().len(), 40);
    assert!(tree.root().is_none(), "a bare commit has no directory");
    let size = FILES[0].1.len() as u64;
    assert!(matches!(
        tree.read(&RelPath::from("src/a.rs"), size - 1, &control()),
        Err(SourceError::TooLarge { size: found }) if found == size
    ));
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), size, &control()).expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
    assert_eq!(
        tree.read(&RelPath::from("missing.rs"), 0, &control()).expect("read"),
        None
    );
    let root = marked_root();
    let store = scan_source(root.path(), ScanSource::Custom(Arc::new(tree)), &config());
    assert_eq!(file_map(&store), expected);
}

/// The same tree through a checkout, the git index, a commit and memory produces one file map.
#[test]
fn a_working_tree_index_commit_and_memory_tree_agree() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let repo_root = crate::testing::canonical_path(scratch.path()).join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();
    git(&repo_root, &["init", "-q", "-b", "main"]);
    git(&repo_root, &["config", "commit.gpgsign", "false"]);
    for (rel, body) in FILES {
        let path = repo_root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(&repo_root, &["add", "."]);
    git(&repo_root, &["commit", "-qm", "init"]);

    let work = file_map(&scan_source(
        &repo_root,
        ScanSource::Custom(Arc::new(WorkTreeSource::new(&repo_root))),
        &config(),
    ));

    let repo = Arc::new(crate::git::Repo::discover(&repo_root).expect("repo"));
    let staged = file_map(&scan_source(
        &repo_root,
        ScanSource::Custom(Arc::new(StagedTree::new(repo.clone()))),
        &config(),
    ));
    let committed = file_map(&scan_source(
        &repo_root,
        ScanSource::Custom(Arc::new(GitTreeSource::new(repo, "HEAD").expect("tree"))),
        &config(),
    ));
    let memory_root = marked_root();
    let memory = file_map(&scan_source(
        memory_root.path(),
        ScanSource::Custom(Arc::new(MemTreeSource::new(FILES))),
        &config(),
    ));

    assert_eq!(work, committed, "the checkout and the commit agree");
    assert_eq!(staged, committed, "the index and the commit agree");
    assert_eq!(memory, committed, "memory and the commit agree");
}

#[test]
fn a_file_over_the_size_cap_is_skipped_not_indexed() {
    let root = marked_root();
    let mut config = config();
    config.scan.max_file_bytes = 16;
    let tree = MemTreeSource::new([("small.rs", "fn a() {}\n"), ("big.rs", "fn big_function_name() {}\n")]);
    let store = scan_source(root.path(), ScanSource::Custom(Arc::new(tree)), &config);
    assert!(store.lookup("small.rs").is_some());
    assert!(store.lookup("big.rs").is_none());
}

/// A working tree reads only what its root contains: an absolute path, a `..` climb and an empty
/// path are refused before `read_working_tree`, whose extra-root exemption would otherwise open any
/// absolute file. The bytes of a sibling outside the root must never come back.
#[test]
fn a_working_tree_read_is_confined_to_its_root() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let root = scratch.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("inside.rs"), "fn inside() {}\n").unwrap();
    std::fs::write(scratch.path().join("secret.rs"), "fn secret() {}\n").unwrap();
    let outside = scratch.path().join("secret.rs");
    let outside = outside.to_str().expect("utf8");

    let tree = WorkTreeSource::new(&root);
    assert_eq!(
        tree.read(&RelPath::from("inside.rs"), u64::MAX, &control())
            .expect("read"),
        Some(b"fn inside() {}\n".to_vec())
    );
    for refused in ["/etc/passwd", "../secret.rs", "", outside] {
        assert_eq!(
            tree.read(&RelPath::from(refused), u64::MAX, &control())
                .unwrap_or_else(|error| panic!("{refused:?}: {error}")),
            None,
            "{refused:?} is outside the tree"
        );
    }
}

/// A source tree that counts how often a scan lists and reads it.
struct CountingTree {
    inner: MemTreeSource,
    lists: AtomicUsize,
    reads: Mutex<Vec<String>>,
}

impl CountingTree {
    fn new<P: Into<RelPath>, B: Into<Vec<u8>>>(files: impl IntoIterator<Item = (P, B)>) -> Self {
        Self {
            inner: MemTreeSource::new(files),
            lists: AtomicUsize::new(0),
            reads: Mutex::new(Vec::new()),
        }
    }

    fn lists(&self) -> usize {
        self.lists.load(Ordering::SeqCst)
    }

    fn reads(&self) -> Vec<String> {
        self.reads.lock().expect("reads").clone()
    }
}

impl SourceTree for CountingTree {
    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list(control)
    }

    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError> {
        self.reads.lock().expect("reads").push(rel.to_str_lossy().into_owned());
        self.inner.read(rel, max, control)
    }
}

/// A tree-backed scan lists its tree once: the candidate walk takes the listing and the space
/// check sizes from it, so a `--rev`/`--staged` scan does not walk the tree twice.
#[test]
fn a_tree_backed_scan_lists_its_tree_once() {
    let root = marked_root();
    let tree = Arc::new(CountingTree::new(FILES));
    let store = scan_source(root.path(), ScanSource::Custom(tree.clone()), &config());
    assert_eq!(tree.lists(), 1, "the tree is listed once per scan");
    assert_eq!(file_map(&store).len(), FILES.len());
}

/// A custom tree yielding an absolute or `..` entry cannot get it indexed or read: the boundary
/// filters those paths before they become candidates, which is what keeps `IndexedFiles::indexed_path`
/// from trusting an absolute key as a `scan.extra_roots` file.
#[test]
fn a_custom_tree_cannot_index_a_path_outside_its_scope() {
    let root = marked_root();
    let outside = tempfile::tempdir().expect("tempdir");
    let secret = outside.path().join("secret.rs");
    std::fs::write(&secret, "fn secret() {}\n").unwrap();
    let absolute_str = secret.to_str().expect("utf8");
    let absolute = RelPath::from(absolute_str);
    let parent = RelPath::from("../secret.rs");
    let tree = Arc::new(CountingTree::new([
        ("src/a.rs", FILES[0].1.as_bytes().to_vec()),
        (absolute_str, b"fn secret() {}\n".to_vec()),
        ("../secret.rs", b"fn secret() {}\n".to_vec()),
    ]));

    let store = scan_source(root.path(), ScanSource::Custom(tree.clone()), &config());
    assert!(store.lookup("src/a.rs").is_some());
    assert!(store.lookup(&absolute).is_none(), "an absolute entry is skipped");
    assert!(store.lookup(&parent).is_none(), "a `..` entry is skipped");
    assert_eq!(tree.reads(), vec!["src/a.rs".to_string()], "neither is read");
}

#[test]
fn a_wide_revision_list_stops_at_its_deadline() {
    use std::time::{Duration, Instant};

    let scratch = tempfile::tempdir().expect("tempdir");
    let root = scratch.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    let files = 8_000;
    for index in 0..files {
        std::fs::write(root.join(format!("file-{index:04}.txt")), "body\n").unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "wide tree"]);
    let repo = Arc::new(Repo::discover(root).expect("repo"));
    assert_eq!(repo.list_paths_rev("HEAD").expect("fixture inventory").len(), files);
    let source = GitTreeSource::new(repo, "HEAD").expect("source");
    let deadline = Instant::now() + Duration::from_millis(12);
    let control = CallControl::new().with_deadline(deadline);
    let result = source.list(&control);
    match result {
        Err(SourceError::Cancelled) => assert!(control.is_stopped()),
        Ok(list) => {
            assert_eq!(list.len(), files);
            assert!(Instant::now() < deadline, "the inventory finished after its deadline");
        }
        Err(error) => panic!("inventory failed unexpectedly: {error}"),
    }
    let listed = source.list(&CallControl::new()).expect("list without a deadline");
    assert!(
        listed
            .iter()
            .zip(0..files)
            .all(|(entry, index)| { entry.path == RelPath::from(format!("file-{index:04}.txt")) && entry.size == 5 })
    );
    assert_eq!(listed.len(), files);
}

#[cfg(unix)]
#[test]
fn a_revision_inventory_keeps_breadth_first_blob_and_symlink_order() {
    use std::os::unix::fs::symlink;

    let scratch = tempfile::tempdir().expect("tempdir");
    let root = scratch.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(root.join("nested/run.sh"), "exit 0\n").unwrap();
    std::fs::write(root.join("plain.txt"), "plain\n").unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        std::fs::write(root.join(OsStr::from_bytes(b"non-utf8-\xff")), "ignored\n").unwrap();
    }
    symlink("plain.txt", root.join("link")).unwrap();
    git(root, &["add", "."]);
    git(root, &["update-index", "--chmod=+x", "nested/run.sh"]);
    git(root, &["commit", "-qm", "mixed tree"]);
    let repo = Arc::new(Repo::discover(root).expect("repo"));
    let id = repo.resolve_rev("HEAD").expect("first commit");
    git(
        root,
        &["update-index", "--add", "--cacheinfo", &format!("160000,{id},gitlink")],
    );
    git(root, &["commit", "-qm", "add gitlink"]);
    let source = GitTreeSource::new(repo.clone(), "HEAD").expect("source");
    let expected = vec!["link", "plain.txt", "nested/run.sh"];
    assert_eq!(repo.list_paths_rev(source.sha()).unwrap(), expected);
    let listed = source.list(&control()).expect("list");
    assert_eq!(
        listed
            .into_iter()
            .map(|entry| (entry.path, entry.size))
            .collect::<Vec<_>>(),
        vec![
            (RelPath::from("link"), 9),
            (RelPath::from("plain.txt"), 6),
            (RelPath::from("nested/run.sh"), 7)
        ]
    );
}

#[test]
fn a_revision_inventory_refuses_a_malformed_tree_component() {
    use std::{io::Write, process::Stdio};

    let scratch = tempfile::tempdir().expect("tempdir");
    let root = scratch.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("valid.txt"), "contents").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "valid"]);
    let repo = Arc::new(Repo::discover(root).expect("repo"));
    let blob = gix::ObjectId::from_hex(repo.resolve_rev("HEAD:valid.txt").unwrap().as_bytes()).unwrap();
    let mut child = crate::testing::git_command()
        .current_dir(root)
        .args(["hash-object", "--literally", "-t", "tree", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("write malformed tree");
    let mut raw = b"100644 missing/leaf.txt\0".to_vec();
    raw.extend_from_slice(blob.as_bytes());
    child.stdin.take().unwrap().write_all(&raw).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let tree = String::from_utf8(output.stdout).unwrap();
    let source = GitTreeSource::new(repo, tree.trim()).unwrap();
    assert!(matches!(source.list(&control()), Err(SourceError::Other(_))));
}
