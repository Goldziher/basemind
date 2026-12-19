use super::*;

/// Counters are process-wide, so the cases that assert exact values share one test.
#[test]
fn counts_resets_and_averages_per_file() {
    let _ = FsCallSnapshot::take();
    note(FsCall::UnchangedStat);
    note(FsCall::UnchangedStat);
    note(FsCall::PresenceProbe);
    note(FsCall::PresenceListing);
    note(FsCall::BlobCreate);
    note(FsCall::BlobRename);
    let read = FsCallSnapshot::read();
    let taken = FsCallSnapshot::take();
    assert_eq!(read, taken, "read does not reset");
    assert_eq!(
        taken,
        FsCallSnapshot {
            unchanged_stats: 2,
            presence_probes: 1,
            presence_listings: 1,
            blob_creates: 1,
            blob_renames: 1,
        }
    );
    assert_eq!(taken.total(), 6);
    assert!((taken.per_file(3) - 2.0).abs() < f64::EPSILON);
    assert_eq!(FsCallSnapshot::take(), FsCallSnapshot::default(), "take resets");
}

#[test]
fn per_file_of_no_files_is_zero() {
    assert!(FsCallSnapshot::default().per_file(0).abs() < f64::EPSILON);
}
