use super::*;

#[test]
fn a_commit_day_round_trips_through_unix_seconds() {
    assert_eq!(day_unix("1970-01-01"), Some(0));
    assert_eq!(day_unix("2024-03-01"), Some(1_709_251_200));
    assert_eq!(utc_day(1_709_251_200), "2024-03-01");
}

#[test]
fn a_commit_day_too_large_for_unix_seconds_is_refused_not_overflowed() {
    assert_eq!(day_unix("9223372036854775807-01-01"), None);
    assert_eq!(day_unix("9223372036854775807-06-15"), None);
    assert_eq!(day_unix("999999999999999-06-15"), None);
}

#[test]
fn a_commit_row_with_an_overflowing_date_fails_to_deserialize() {
    let row = r#"{"sha":"a","author":"b","date":"9223372036854775807-01-01","subject":"c"}"#;
    assert!(serde_json::from_str::<CommitView>(row).is_err());
}
