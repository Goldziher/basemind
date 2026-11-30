//! A revision's blobs are read from git objects: absent paths, renames, binary and oversized blobs.

use std::path::Path;
use std::sync::Arc;

use super::{RevReadError, RevSource};
use crate::path::RelPath;

/// Run `git args` in `root` with the host's configuration out of the way.
pub(crate) fn git(root: &Path, args: &[&str]) {
    let output = crate::testing::git_command()
        .args(args)
        .current_dir(root)
        .output()
        .unwrap_or_else(|error| panic!("run git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Write `files` under `root` and commit them with `message`.
pub(crate) fn commit(root: &Path, files: &[(&str, &[u8])], message: &str) {
    for (rel, bytes) in files {
        let file = root.join(rel);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, bytes).expect("write");
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

/// A fresh repository in a directory of its own, with no commit.
pub(crate) fn empty_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    dir
}

fn source_at(root: &Path, rev: &str, max_bytes: u64) -> RevSource {
    let repo = crate::git::Repo::discover(root).expect("repo");
    let sha = repo.resolve_rev(rev).expect("rev");
    RevSource::new(Arc::new(repo), sha, max_bytes)
}

const BINARY: &[u8] = &[0, 159, 146, 150, b'\n', 0xff];

/// Each case reads one path of a two-commit history (`a.txt` and `bin.dat` at the first commit,
/// `a.txt` renamed to `b.txt` at the second), at one revision, under one size limit.
#[test]
fn a_blob_is_read_at_its_revision_and_refused_when_absent_or_too_large() {
    let dir = empty_repo();
    let root = dir.path();
    commit(root, &[("a.txt", b"hello\n"), ("bin.dat", BINARY)], "first");
    git(root, &["mv", "a.txt", "b.txt"]);
    commit(root, &[], "rename");

    type Case = (&'static str, &'static str, u64, Result<Vec<u8>, RevReadError>);
    let cases: [Case; 8] = [
        ("HEAD~1", "a.txt", 1024, Ok(b"hello\n".to_vec())),
        ("HEAD", "a.txt", 1024, Err(RevReadError::Absent)),
        ("HEAD", "b.txt", 1024, Ok(b"hello\n".to_vec())),
        ("HEAD~1", "b.txt", 1024, Err(RevReadError::Absent)),
        ("HEAD", "bin.dat", 1024, Ok(BINARY.to_vec())),
        ("HEAD", "bin.dat", BINARY.len() as u64, Ok(BINARY.to_vec())),
        ("HEAD", "bin.dat", BINARY.len() as u64 - 1, Err(RevReadError::TooLarge)),
        ("HEAD", "missing/dir/x.txt", 1024, Err(RevReadError::Absent)),
    ];
    for (rev, path, max_bytes, expected) in cases {
        let source = source_at(root, rev, max_bytes);
        assert_eq!(
            source.read(&RelPath::from(path)),
            expected,
            "{path} at {rev} (max {max_bytes})"
        );
    }
}

#[test]
fn a_refusal_names_the_revision_the_path_and_the_next_call() {
    let dir = empty_repo();
    let root = dir.path();
    commit(root, &[("a.txt", b"hello\n")], "first");
    git(root, &["mv", "a.txt", "b.txt"]);
    commit(root, &[], "rename");
    let source = source_at(root, "HEAD", 1024);
    let short = source.short().to_string();

    let absent = source
        .load("code_read", &RelPath::from("a.txt"))
        .expect_err("renamed away")
        .to_string();
    assert!(absent.contains("`a.txt` is not in revision "), "{absent}");
    assert!(absent.contains(&short), "{absent}");
    assert!(absent.contains("find_files"), "{absent}");

    let small = source_at(root, "HEAD", 2);
    let too_large = small
        .load("code_grep", &RelPath::from("b.txt"))
        .expect_err("over the limit")
        .to_string();
    assert!(
        too_large.contains("`b.txt`") && too_large.contains("scan.max_file_bytes"),
        "{too_large}"
    );
}
