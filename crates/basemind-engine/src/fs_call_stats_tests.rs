use super::*;

/// The exact values are asserted on a counter set of the test's own: the process-wide one is
/// bumped by every scan test running beside it.
#[test]
fn counts_resets_and_averages_per_file() {
    let counters = FsCounters::default();
    counters.note(FsCall::UnchangedStat);
    counters.note(FsCall::UnchangedStat);
    counters.note(FsCall::PresenceProbe);
    counters.note(FsCall::PresenceListing);
    counters.note(FsCall::BlobCreate);
    counters.note(FsCall::BlobRename);
    let read = counters.read();
    let taken = counters.take();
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
    assert_eq!(counters.take(), FsCallSnapshot::default(), "take resets");
}

#[test]
fn per_file_of_no_files_is_zero() {
    assert!(FsCallSnapshot::default().per_file(0).abs() < f64::EPSILON);
}
