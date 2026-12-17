use super::{exceeded, parse_kib};

#[test]
fn should_read_ps_kibibytes_as_mebibytes() {
    assert_eq!(parse_kib("  2048\n"), Some(2));
    assert_eq!(parse_kib("1023"), Some(0));
    assert_eq!(parse_kib(""), None);
    assert_eq!(parse_kib("RSS"), None);
}

#[test]
fn should_report_only_a_reading_over_the_ceiling() {
    assert_eq!(exceeded(Some(512), Some(512)), None);
    assert_eq!(exceeded(Some(513), None), None);
    assert_eq!(exceeded(None, Some(512)), None);
    let message = exceeded(Some(900), Some(512)).expect("over the ceiling");
    assert!(message.starts_with("memory:"), "{message}");
    assert!(message.contains("900 MiB") && message.contains("512 MiB"), "{message}");
    assert!(message.contains("`memory_mb` under `[components.limits]`"), "{message}");
}

#[cfg(unix)]
#[test]
fn should_read_this_process_on_unix() {
    assert!(super::resident_mb().is_some_and(|mb| mb > 0));
}
