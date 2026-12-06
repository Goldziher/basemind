use std::fs;

use super::*;

fn reason_of(files: &[(&str, &[u8])], path: &str, edit: impl FnOnce(&mut Config)) -> Option<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    for (name, bytes) in files {
        let file = root.join(name);
        fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        fs::write(file, bytes).expect("write");
    }
    let mut config = crate::config::default_for_root(&root);
    edit(&mut config);
    skip_reason(&root, &config, &RelPath::from(path))
}

#[test]
fn a_source_file_no_rule_skips_has_no_reason() {
    assert_eq!(
        reason_of(&[("src/a.py", b"def a():\n    return 1\n")], "src/a.py", |_| {}),
        None
    );
}

#[test]
fn a_bazel_prefixed_source_directory_is_not_skipped() {
    let reason = reason_of(
        &[(
            "tools/bazel-buildtools/parse_events.py",
            b"def parse():\n    return 1\n",
        )],
        "tools/bazel-buildtools/parse_events.py",
        |_| {},
    );
    assert_eq!(reason, None);
}

#[test]
fn not_indexed_names_the_built_in_exclude_rule() {
    let reason = reason_of(&[("vendor/x.py", b"x = 1\n")], "vendor/x.py", |_| {}).expect("a reason");
    assert!(reason.contains("built-in exclude `**/vendor/**`"), "{reason}");
}

#[test]
fn not_indexed_names_the_user_exclude_pattern() {
    let reason = reason_of(&[("gen/x.py", b"x = 1\n")], "gen/x.py", |config| {
        config.scan.exclude = vec!["gen".to_string()];
    })
    .expect("a reason");
    assert!(reason.contains("`scan.exclude` pattern `gen`"), "{reason}");
}

#[test]
fn not_indexed_names_a_binary_file() {
    let reason = reason_of(&[("blob.py", b"\0\0\0binary")], "blob.py", |_| {}).expect("a reason");
    assert!(reason.contains("looks binary"), "{reason}");
}

#[test]
fn not_indexed_names_an_unsupported_language() {
    let reason = reason_of(&[("notes.zzzunknown", b"text\n")], "notes.zzzunknown", |_| {}).expect("a reason");
    assert!(reason.contains("no supported grammar"), "{reason}");
}

#[cfg(unix)]
#[test]
fn not_indexed_names_a_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    fs::write(root.join("real.py"), b"x = 1\n").expect("write");
    std::os::unix::fs::symlink(root.join("real.py"), root.join("link.py")).expect("symlink");
    let config = crate::config::default_for_root(&root);
    let reason = skip_reason(&root, &config, &RelPath::from("link.py")).expect("a reason");
    assert!(reason.contains("symlink"), "{reason}");
}
