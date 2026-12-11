//! `relative_to_root`: a target under a root, across separator and Windows verbatim-prefix styles.

use super::relative_to_root;

#[test]
fn a_verbatim_root_matches_a_plain_target() {
    assert_eq!(
        relative_to_root(r"\\?\D:\a\repo", r"D:\a\repo\src\a.ts").as_deref(),
        Some("src/a.ts")
    );
}

#[test]
fn a_plain_root_matches_a_verbatim_target() {
    assert_eq!(
        relative_to_root(r"D:\a\repo", r"\\?\D:\a\repo\a.ts").as_deref(),
        Some("a.ts")
    );
}

#[test]
fn posix_paths_pass_through() {
    assert_eq!(
        relative_to_root("/r/repo/", "/r/repo/x/y.ts").as_deref(),
        Some("x/y.ts")
    );
}

#[test]
fn a_sibling_sharing_a_prefix_or_the_root_itself_is_outside() {
    assert_eq!(relative_to_root("/r/repo", "/r/repo2/a.ts"), None);
    assert_eq!(relative_to_root("/r/repo", "/r/repo"), None);
}
