use super::*;

#[test]
fn only_files_indexed_in_a_lesser_form_are_degraded() {
    let cases = [
        (
            FileStatus::Updated {
                had_errors: true,
                error_count: 2,
                reused: false,
            },
            Some(DegradedFileReason::ParseErrors),
        ),
        (
            FileStatus::Updated {
                had_errors: false,
                error_count: 0,
                reused: false,
            },
            None,
        ),
        (FileStatus::ParseTimedOut, Some(DegradedFileReason::ParseTimedOut)),
        (
            FileStatus::ExtractFailed { msg: "boom".into() },
            Some(DegradedFileReason::ExtractFailed),
        ),
        (FileStatus::Unchanged, None),
        (FileStatus::SkippedBinary, None),
        (FileStatus::SkippedNoLang, None),
    ];
    for (status, expected) in cases {
        assert_eq!(degraded(&status), expected, "{status:?}");
    }
}
