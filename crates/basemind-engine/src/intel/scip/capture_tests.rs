use super::*;

fn sh(script: &str) -> (String, Vec<String>) {
    ("sh".to_string(), vec!["-c".to_string(), script.to_string()])
}

#[cfg(unix)]
mod unix {
    use super::*;

    #[test]
    fn standard_output_is_returned_whole() {
        let (program, args) = sh("printf 'a\\tb\\n'");
        assert_eq!(
            capture(&program, &args, Duration::from_secs(10), 1024).expect("run"),
            "a\tb\n"
        );
    }

    #[test]
    fn a_nonzero_exit_is_a_failure() {
        let (program, args) = sh("exit 3");
        let error = capture(&program, &args, Duration::from_secs(10), 1024).expect_err("failure");
        assert!(matches!(error, CaptureError::Failed { .. }), "{error}");
    }

    #[test]
    fn output_over_the_cap_is_refused() {
        let (program, args) = sh("printf 0123456789");
        let error = capture(&program, &args, Duration::from_secs(10), 4).expect_err("too large");
        assert!(matches!(error, CaptureError::TooLarge { max: 4, .. }), "{error}");
    }

    #[test]
    fn output_exactly_at_the_cap_is_accepted() {
        let (program, args) = sh("printf 0123");
        assert_eq!(
            capture(&program, &args, Duration::from_secs(10), 4).expect("run"),
            "0123"
        );
    }

    /// The shell's `sleep` is a child of its own that keeps the output pipe open (dash, Ubuntu's
    /// `sh`, does not exec a lone command): the limit holds only if that child dies too.
    #[test]
    fn a_helper_past_the_limit_is_killed_with_the_processes_it_started() {
        let (program, args) = sh("sleep 30; true");
        let started = Instant::now();
        let error = capture(&program, &args, Duration::from_millis(200), 1024).expect_err("timeout");
        assert!(matches!(error, CaptureError::Timeout { .. }), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_helper_past_the_limit_is_killed() {
        let (program, args) = sh("sleep 30");
        let started = Instant::now();
        let error = capture(&program, &args, Duration::from_millis(200), 1024).expect_err("timeout");
        assert!(matches!(error, CaptureError::Timeout { .. }), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn a_missing_program_is_a_spawn_error() {
    let error = capture("basemind-no-such-helper", &[], Duration::from_secs(1), 16).expect_err("spawn");
    assert!(matches!(error, CaptureError::Spawn { .. }), "{error}");
}
