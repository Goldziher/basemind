use super::*;

#[test]
fn only_python_under_the_ruff_mode_changes_its_cache_key() {
    assert_eq!(stamp_under("python", true), u32::from_be_bytes(*b"ruff"));
    assert_eq!(stamp_under("python", false), 0);
    assert_eq!(stamp_under("typescript", true), 0);
    assert_eq!(stamp_under("java", true), 0);
}
