//! Properties of the boot and process identity parsing: boot comparison is symmetric and total over
//! any text, and the Linux `stat` reader finds its field whatever the command is named.

use proptest::prelude::*;

use super::*;

fn identity() -> impl Strategy<Value = String> {
    prop_oneof![
        "(?s).{0,16}",
        any::<u32>().prop_map(|secs| format!("{TIME_PREFIX}{secs}")),
        "[0-9a-f-]{0,36}".prop_map(|id| format!("{ID_PREFIX}{id}")),
    ]
}

proptest! {
    #[test]
    fn two_boots_compare_the_same_in_either_order(a in identity(), b in identity()) {
        prop_assert_eq!(same_boot(&a, &b), same_boot(&b, &a));
    }

    #[test]
    fn a_boot_is_the_same_boot_as_itself(a in identity()) {
        prop_assert_eq!(same_boot(&a, &a), Some(true));
    }

    #[test]
    fn two_boot_times_are_one_boot_within_the_slack(base in 0u64..u64::from(u32::MAX), drift in 0u64..40) {
        let a = format!("{TIME_PREFIX}{base}");
        let b = format!("{TIME_PREFIX}{}", base + drift);
        prop_assert_eq!(same_boot(&a, &b), Some(drift <= BOOT_TIME_SLACK_SECS));
    }

    #[test]
    fn a_boot_time_and_a_boot_id_cannot_be_compared(secs in any::<u32>(), id in "[0-9a-f-]{1,36}") {
        let time = format!("{TIME_PREFIX}{secs}");
        let opaque = format!("{ID_PREFIX}{id}");
        prop_assert_eq!(same_boot(&time, &opaque), None);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_pid_that_no_process_can_have_is_gone(pid in prop_oneof![Just(0u32), (i32::MAX as u32 + 1)..=u32::MAX]) {
        prop_assert_eq!(pid_state(pid), PidState::Gone);
    }
}

#[cfg(target_os = "linux")]
mod stat {
    use super::*;

    /// A `/proc/<pid>/stat` line with `command` in field 2 and `start` in field 22.
    fn stat_line(pid: u32, command: &str, state: char, start: i64, tail: &str) -> String {
        let middle = (4..=21).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
        format!("{pid} ({command}) {state} {middle} {start} {tail}")
    }

    proptest! {
        #[test]
        fn the_start_field_is_found_whatever_the_command_is_named(
            pid in 1u32..=u32::MAX,
            command in "[^\n]{0,24}",
            start in any::<i64>(),
            tail in "[0-9 ]{0,40}",
        ) {
            let line = stat_line(pid, &command, 'S', start, &tail);
            prop_assert_eq!(crate::boot_identity::linux::start_ticks_in(&line), Some(start));
        }

        #[test]
        fn a_zombie_is_read_from_the_state_field_after_the_command(command in "[^\n]{0,24}", zombie in any::<bool>()) {
            let state = if zombie { 'Z' } else { 'S' };
            let line = stat_line(7, &command, state, 1, "");
            prop_assert_eq!(crate::boot_identity::linux::is_zombie_in(&line), zombie);
        }

        #[test]
        fn no_text_makes_the_stat_reader_panic(text in "(?s).{0,200}") {
            let _ = crate::boot_identity::linux::start_ticks_in(&text);
            let _ = crate::boot_identity::linux::is_zombie_in(&text);
        }
    }
}
