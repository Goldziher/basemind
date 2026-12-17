use super::*;

#[test]
fn a_reading_reports_whole_mebibytes_and_keeps_unavailable_values_unavailable() {
    let sample = RssSample {
        current_bytes: Some(900 * MIB),
        peak_bytes: None,
    };

    let reading = StageReading::new(
        Some(5 * MIB + 17),
        sample,
        Some(3 * MIB - 1),
        Some(7 * MIB),
        Some(11 * MIB + 5),
        Some(13 * MIB + 1),
    );

    assert_eq!(
        reading,
        StageReading {
            rss_mb: Some(5),
            peak_rss_mb: None,
            resident_mb: Some(2),
            admission_mb: Some(7),
            allocator_committed_mb: Some(11),
            unflushed_mb: Some(13),
        }
    );
}

#[test]
fn a_stage_without_a_resident_structure_reports_none() {
    let reading = StageReading::new(None, RssSample::default(), None, None, None, None);

    assert_eq!(reading.resident_mb, None);
    assert_eq!(reading.admission_mb, None);
    assert_eq!(reading.allocator_committed_mb, None);
    assert_eq!(reading.unflushed_mb, None);
}
