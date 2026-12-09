use std::path::{Path, PathBuf};

use super::*;
use crate::index_provenance::Provenance;
use crate::path::RelPath;
use crate::store::{FileEntry, WorkspaceMarker};

const TREE: &str = "1111111111111111111111111111111111111111";
const OTHER_TREE: &str = "2222222222222222222222222222222222222222";
const GROUP: &str = "group-a";

fn builder() -> Builder {
    let config = crate::config::default_for_root(Path::new("."));
    Builder::current(&config)
}

fn revision(tree: Option<&str>, dirty: bool) -> Revision {
    Revision {
        commit: Some("c".repeat(40)),
        tree: tree.map(str::to_string),
        dirty,
    }
}

fn entry() -> FileEntry {
    FileEntry {
        hash_hex: "ab".repeat(32),
        language: "rust".to_string(),
        size_bytes: 3,
        mtime: 1,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        content_key: None,
        lines: 1,
        git_oid: None,
        chunk_stamp: None,
    }
}

fn map(revision: Option<Revision>, builder: Builder) -> Index {
    let mut index = Index::empty();
    index.files.insert(RelPath::from("a.rs"), entry());
    index.provenance = Some(Provenance::after_scan(None, revision, builder, 1));
    index
}

fn matching() -> Index {
    map(Some(revision(Some(TREE), false)), builder())
}

#[test]
fn a_clean_revision_is_keyed_by_its_tree() {
    assert_eq!(key_of(Some(&revision(Some(TREE), false))), Ok(TREE));
}

#[test]
fn a_commit_without_a_tree_is_not_keyed_by_its_commit() {
    assert_eq!(key_of(Some(&revision(None, false))), Err(KeyMiss::NoTree));
}

#[test]
fn a_dirty_work_tree_has_no_key_even_with_a_tree() {
    assert_eq!(key_of(Some(&revision(Some(TREE), true))), Err(KeyMiss::Dirty));
}

#[test]
fn no_revision_has_no_key() {
    assert_eq!(key_of(None), Err(KeyMiss::NoRevision));
}

#[test]
fn a_map_of_the_same_tree_and_build_is_a_donor() {
    assert!(donor_matches(&matching(), TREE, &builder()));
}

fn with_builder(change: impl FnOnce(&mut Builder)) -> Index {
    let mut other = builder();
    change(&mut other);
    map(Some(revision(Some(TREE), false)), other)
}

fn with_index(change: impl FnOnce(&mut Index)) -> Index {
    let mut index = matching();
    change(&mut index);
    index
}

#[test]
fn a_map_that_differs_in_any_way_is_not_a_donor() {
    let cases: Vec<(&str, Index)> = vec![
        ("another tree", map(Some(revision(Some(OTHER_TREE), false)), builder())),
        ("dirty work tree", map(Some(revision(Some(TREE), true)), builder())),
        ("no tree recorded", map(Some(revision(None, false)), builder())),
        ("no revision recorded", map(None, builder())),
        ("another format", with_builder(|b| b.format += 1)),
        ("another extract epoch", with_builder(|b| b.extract_epoch += 1)),
        ("another code digest", with_builder(|b| b.code_digest.push('x'))),
        ("another document digest", with_builder(|b| b.doc_digest.push('x'))),
        ("no provenance", with_index(|index| index.provenance = None)),
        ("a rebuild pending", with_index(|index| index.rebuild_pending = true)),
        ("no files", with_index(|index| index.files.clear())),
    ];
    for (name, index) in cases {
        assert!(!donor_matches(&index, TREE, &builder()), "{name} must not donate");
    }
}

#[test]
fn another_version_of_the_same_format_still_donates() {
    let index = with_builder(|b| b.version = "0.0.1-other".to_string());
    assert!(donor_matches(&index, TREE, &builder()));
}

fn write_workspace(workspaces: &Path, name: &str, group: Option<&str>, index: Option<&Index>) -> PathBuf {
    let dir = workspaces.join(name);
    let view = dir.join(VIEWS_DIR).join(VIEW_WORKING);
    std::fs::create_dir_all(&view).expect("view dir");
    let marker = WorkspaceMarker {
        root: PathBuf::from("/nowhere"),
        updated_unix: 0,
        group: group.map(str::to_string),
    };
    std::fs::write(
        dir.join(crate::store::WORKSPACE_MARKER_FILE),
        serde_json::to_vec(&marker).expect("marker"),
    )
    .expect("write marker");
    if let Some(index) = index {
        std::fs::write(view.join(INDEX_FILE), rmp_serde::to_vec_named(index).expect("encode")).expect("write map");
    }
    dir
}

fn survey_for(workspaces: &Path) -> SeedVerdict {
    survey(workspaces, "own", GROUP, TREE, &builder())
}

#[test]
fn a_sibling_workspace_of_the_group_with_the_tree_is_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_workspace(dir.path(), "own", Some(GROUP), None);
    write_workspace(dir.path(), "donor", Some(GROUP), Some(&matching()));
    assert_eq!(
        survey_for(dir.path()),
        SeedVerdict::Donor {
            workspace: "donor".to_string(),
            files: 1
        }
    );
}

#[test]
fn the_workspace_being_seeded_never_donates_to_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_workspace(dir.path(), "own", Some(GROUP), Some(&matching()));
    assert_eq!(survey_for(dir.path()), SeedVerdict::NoDonor { considered: 0 });
}

#[test]
fn a_workspace_of_another_group_or_without_a_marker_group_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_workspace(dir.path(), "elsewhere", Some("group-b"), Some(&matching()));
    write_workspace(dir.path(), "unmarked", None, Some(&matching()));
    assert_eq!(survey_for(dir.path()), SeedVerdict::NoDonor { considered: 0 });
}

#[test]
fn a_workspace_on_another_tree_is_considered_but_does_not_donate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let other = map(Some(revision(Some(OTHER_TREE), false)), builder());
    write_workspace(dir.path(), "donor", Some(GROUP), Some(&other));
    assert_eq!(survey_for(dir.path()), SeedVerdict::NoDonor { considered: 1 });
}

#[test]
fn an_unreadable_map_falls_through_to_the_next_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let broken = write_workspace(dir.path(), "a-broken", Some(GROUP), None);
    std::fs::write(
        broken.join(VIEWS_DIR).join(VIEW_WORKING).join(INDEX_FILE),
        b"not a file map",
    )
    .expect("write garbage");
    write_workspace(dir.path(), "b-donor", Some(GROUP), Some(&matching()));
    assert_eq!(
        survey_for(dir.path()),
        SeedVerdict::Donor {
            workspace: "b-donor".to_string(),
            files: 1
        }
    );
}

#[test]
fn a_missing_workspaces_directory_is_no_donor() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        survey_for(&dir.path().join("absent")),
        SeedVerdict::NoDonor { considered: 0 }
    );
}

#[test]
fn a_lookup_decodes_at_most_the_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let other = map(Some(revision(Some(OTHER_TREE), false)), builder());
    for n in 0..=MAX_DONORS_CONSIDERED + 4 {
        write_workspace(dir.path(), &format!("w{n:03}"), Some(GROUP), Some(&other));
    }
    write_workspace(dir.path(), "z-donor", Some(GROUP), Some(&matching()));
    assert_eq!(
        survey_for(dir.path()),
        SeedVerdict::NoDonor {
            considered: MAX_DONORS_CONSIDERED
        }
    );
}

fn git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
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

fn git_stdout(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).expect("utf8").trim().to_string()
}

#[test]
fn two_worktrees_of_one_commit_share_a_key_that_a_local_edit_removes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = crate::testing::canonical_path(dir.path());
    let main = base.join("main");
    std::fs::create_dir_all(&main).expect("mkdir");
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join("a.rs"), "fn a() {}\n").expect("write");
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "base"]);
    let linked = base.join("linked");
    git(
        &main,
        &["worktree", "add", "-q", linked.to_str().expect("utf8"), "-b", "second"],
    );

    let expected = git_stdout(&main, &["rev-parse", "HEAD^{tree}"]);
    let main_revision = crate::index_provenance::revision_at(&main);
    let linked_revision = crate::index_provenance::revision_at(&linked);
    assert_eq!(key_of(main_revision.as_ref()), Ok(expected.as_str()));
    assert_eq!(
        key_of(linked_revision.as_ref()),
        Ok(expected.as_str()),
        "status of the linked worktree: {}",
        git_stdout(&linked, &["status", "--porcelain=v1", "--ignored"])
    );

    std::fs::write(linked.join("a.rs"), "fn changed() {}\n").expect("edit");
    let edited = crate::index_provenance::revision_at(&linked);
    assert_eq!(key_of(edited.as_ref()), Err(KeyMiss::Dirty));
}

#[test]
fn a_commit_with_the_same_tree_but_another_id_keeps_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").expect("write");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "base"]);
    let first = crate::index_provenance::revision_at(&root).expect("revision");
    git(&root, &["commit", "-q", "--allow-empty", "-m", "same tree"]);
    let second = crate::index_provenance::revision_at(&root).expect("revision");
    assert_ne!(first.commit, second.commit);
    assert_eq!(key_of(Some(&first)), key_of(Some(&second)));
}
