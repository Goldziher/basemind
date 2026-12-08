use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::handle_is_inside_root;
use super::{CACHE_TTL, ConfineCache, is_inside_root};
#[cfg(unix)]
use super::{is_symlink_refusal, open_for_read};

fn repo_with(files: &[&str]) -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("tempdir");
    for rel in files {
        let path = repo.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, "x").expect("write");
    }
    repo
}

#[test]
fn siblings_in_one_directory_canonicalize_the_root_once_and_the_directory_per_read() {
    let repo = repo_with(&["a/one.rs", "a/two.rs", "a/three.rs"]);
    let mut cache = ConfineCache::default();
    let now = Instant::now();
    for name in ["one.rs", "two.rs", "three.rs"] {
        assert!(cache.is_inside(repo.path(), &repo.path().join("a").join(name), now));
    }
    assert_eq!(cache.canonicalized, 4, "root once, directory per read");
}

#[test]
fn each_read_canonicalizes_its_directory_but_not_the_root_again() {
    let repo = repo_with(&["a/one.rs", "b/two.rs"]);
    let mut cache = ConfineCache::default();
    let now = Instant::now();
    assert!(cache.is_inside(repo.path(), &repo.path().join("a/one.rs"), now));
    assert!(cache.is_inside(repo.path(), &repo.path().join("b/two.rs"), now));
    assert_eq!(cache.canonicalized, 3, "root once, two directories");
}

#[test]
fn an_expired_entry_is_resolved_again() {
    let repo = repo_with(&["a/one.rs"]);
    let mut cache = ConfineCache::default();
    let start = Instant::now();
    let abs = repo.path().join("a/one.rs");
    assert!(cache.is_inside(repo.path(), &abs, start));
    assert!(cache.is_inside(repo.path(), &abs, start + CACHE_TTL + Duration::from_millis(1)));
    assert_eq!(cache.canonicalized, 4, "root twice, directory twice");
}

#[test]
fn a_path_without_a_file_name_or_a_missing_directory_is_outside() {
    let repo = repo_with(&["a/one.rs"]);
    let mut cache = ConfineCache::default();
    let now = Instant::now();
    assert!(!cache.is_inside(repo.path(), &repo.path().join("a/.."), now));
    assert!(!cache.is_inside(repo.path(), &repo.path().join("gone/one.rs"), now));
    assert!(!cache.is_inside(&repo.path().join("gone"), &repo.path().join("a/one.rs"), now));
}

#[test]
fn a_sibling_directory_sharing_the_root_prefix_is_outside() {
    let repo = repo_with(&["app/one.rs", "app-other/two.rs"]);
    let root = repo.path().join("app");
    assert!(is_inside_root(&root, &root.join("one.rs")));
    assert!(!is_inside_root(&root, &repo.path().join("app-other/two.rs")));
}

#[cfg(unix)]
#[test]
fn a_directory_swapped_for_a_link_between_reads_is_outside_within_the_ttl() {
    let outside = repo_with(&["b.rs"]);
    let repo = repo_with(&["pkg/a.rs"]);
    let mut cache = ConfineCache::default();
    let now = Instant::now();
    assert!(cache.is_inside(repo.path(), &repo.path().join("pkg/a.rs"), now));

    std::fs::remove_dir_all(repo.path().join("pkg")).expect("remove");
    std::os::unix::fs::symlink(outside.path(), repo.path().join("pkg")).expect("symlink");

    assert!(!cache.is_inside(repo.path(), &repo.path().join("pkg/b.rs"), now));
}

#[cfg(unix)]
#[test]
fn a_symlinked_directory_leading_out_of_the_root_is_outside() {
    let outside = repo_with(&["secret.rs"]);
    let repo = repo_with(&["real.rs"]);
    std::os::unix::fs::symlink(outside.path(), repo.path().join("linkdir")).expect("symlink");
    assert!(is_inside_root(repo.path(), &repo.path().join("real.rs")));
    assert!(!is_inside_root(repo.path(), &repo.path().join("linkdir/secret.rs")));
}

#[cfg(unix)]
#[test]
fn a_symlink_is_refused_by_the_open_itself_unless_followed() {
    let outside = repo_with(&["secret.rs"]);
    let repo = repo_with(&["real.rs"]);
    let link = repo.path().join("link.rs");
    std::os::unix::fs::symlink(outside.path().join("secret.rs"), &link).expect("symlink");

    let refused = open_for_read(&link, false).expect_err("a link is refused");
    assert!(is_symlink_refusal(&refused), "got {refused:?}");
    assert!(open_for_read(&link, true).is_ok());
    assert!(open_for_read(&repo.path().join("real.rs"), false).is_ok());
    let missing = open_for_read(&repo.path().join("absent.rs"), false).expect_err("missing");
    assert!(!is_symlink_refusal(&missing));
}

#[cfg(unix)]
#[test]
fn opening_a_fifo_does_not_block() {
    let repo = tempfile::tempdir().expect("tempdir");
    let fifo = repo.path().join("pipe.rs");
    let name = std::ffi::CString::new(fifo.to_str().expect("utf8")).expect("cstring");
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let file = open_for_read(&fifo, false).expect("opens without a writer");
    assert!(!file.metadata().expect("fstat").is_file());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn an_open_handle_is_judged_by_the_file_it_reads_not_by_its_pathname() {
    let outside = repo_with(&["b.rs"]);
    let repo = repo_with(&["a.rs"]);
    let inside_handle = std::fs::File::open(repo.path().join("a.rs")).expect("open inside");
    let outside_handle = std::fs::File::open(outside.path().join("b.rs")).expect("open outside");
    assert!(handle_is_inside_root(repo.path(), &inside_handle));
    assert!(!handle_is_inside_root(repo.path(), &outside_handle));
}
