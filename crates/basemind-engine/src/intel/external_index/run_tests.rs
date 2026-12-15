use super::*;

fn command(program: &str, args: &[&str], output: PathBuf, max_bytes: u64, timeout: Duration) -> IndexerCommand {
    IndexerCommand {
        program: program.to_string(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        output,
        directory: false,
        max_bytes,
        timeout,
    }
}

#[cfg(unix)]
mod unix {
    use super::*;

    #[test]
    fn a_run_that_writes_its_output_succeeds_and_logs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("run.log");
        let out = dir.path().join("index.scip");
        let cmd = command(
            "sh",
            &["-c", "echo hello; printf abc > index.scip"],
            out,
            1024,
            Duration::from_secs(10),
        );
        assert_eq!(run_indexer(dir.path(), &cmd, &log).expect("run"), 3);
        assert!(std::fs::read_to_string(&log).expect("log").contains("hello"));
    }

    #[test]
    fn a_run_past_the_limit_is_killed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cmd = command(
            "sh",
            &["-c", "sleep 30"],
            dir.path().join("index.scip"),
            1024,
            Duration::from_millis(200),
        );
        let started = Instant::now();
        let error = run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect_err("timeout");
        assert!(matches!(error, RunError::Timeout { .. }), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_nonzero_exit_is_a_failure_naming_the_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("run.log");
        let cmd = command(
            "sh",
            &["-c", "exit 3"],
            dir.path().join("index.scip"),
            1024,
            Duration::from_secs(10),
        );
        let error = run_indexer(dir.path(), &cmd, &log).expect_err("failure");
        assert!(
            matches!(&error, RunError::Failed { log: l, .. } if *l == log),
            "{error}"
        );
    }

    #[test]
    fn a_run_that_writes_no_output_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cmd = command(
            "true",
            &[],
            dir.path().join("index.scip"),
            1024,
            Duration::from_secs(10),
        );
        let error = run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect_err("no output");
        assert!(matches!(error, RunError::NoOutput { .. }), "{error}");
    }

    #[test]
    fn an_output_over_its_cap_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cmd = command(
            "sh",
            &["-c", "printf abcdef > index.scip"],
            dir.path().join("index.scip"),
            4,
            Duration::from_secs(10),
        );
        let error = run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect_err("too large");
        assert!(matches!(error, RunError::TooLarge { size: 6, max: 4, .. }), "{error}");
    }
}

#[test]
fn a_program_that_does_not_exist_is_a_spawn_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cmd = command(
        "basemind-no-such-indexer",
        &[],
        dir.path().join("index.scip"),
        1024,
        Duration::from_secs(1),
    );
    let error = run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect_err("spawn");
    assert!(matches!(error, RunError::Spawn { .. }), "{error}");
}

#[cfg(unix)]
mod directory_output {
    use super::*;

    #[test]
    fn a_directory_output_is_accepted_when_the_command_makes_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cmd = command(
            "sh",
            &["-c", "mkdir -p store"],
            dir.path().join("store"),
            1,
            Duration::from_secs(10),
        );
        cmd.directory = true;
        assert_eq!(
            run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect("run"),
            0
        );
    }

    #[test]
    fn a_file_where_a_directory_is_expected_is_no_output() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cmd = command(
            "sh",
            &["-c", "printf x > store"],
            dir.path().join("store"),
            1024,
            Duration::from_secs(10),
        );
        cmd.directory = true;
        let error = run_indexer(dir.path(), &cmd, &dir.path().join("run.log")).expect_err("no output");
        assert!(matches!(error, RunError::NoOutput { .. }), "{error}");
    }
}
