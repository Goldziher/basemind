use super::*;
#[cfg(unix)]
use crate::intel::external_index::staleness::read_sidecar;

fn entry(path: &str) -> ExternalIndexEntry {
    ExternalIndexEntry {
        path: path.to_string(),
        format: ExternalIndexFormat::Scip,
        languages: Vec::new(),
        command: None,
        args: Vec::new(),
        max_mb: 4,
    }
}

fn config(entries: Vec<ExternalIndexEntry>) -> ExternalIndexesConfig {
    ExternalIndexesConfig {
        enabled: true,
        run_indexers: true,
        index: entries,
        ..ExternalIndexesConfig::default()
    }
}

fn planned(plan: &Plan) -> &Planned {
    match plan {
        Plan::Run(planned) => planned,
        Plan::Skip { rel, reason } => panic!("{rel} was skipped: {reason}"),
    }
}

fn reason(plan: &Plan) -> &str {
    match plan {
        Plan::Skip { reason, .. } => reason,
        Plan::Run(planned) => panic!("{} was planned", planned.rel),
    }
}

#[test]
fn nothing_is_planned_unless_enabled_and_run_indexers_are_on() {
    let root = Path::new("/repo");
    let mut off = config(vec![entry("index.scip")]);
    off.run_indexers = false;
    assert!(plan(root, &off).is_empty());
    assert!(refusal(&off).expect("refusal").contains("run_indexers"));
    off.run_indexers = true;
    off.enabled = false;
    assert!(plan(root, &off).is_empty());
    assert!(refusal(&off).expect("refusal").contains("enabled"));
    assert!(refusal(&config(Vec::new())).expect("refusal").contains("no [["));
    assert!(plan(root, &ExternalIndexesConfig::default()).is_empty());
}

#[test]
fn an_entry_with_a_command_runs_that_command_in_the_repository() {
    let mut with_command = entry("out/index.scip");
    with_command.command = Some("my-indexer".to_string());
    with_command.args = vec!["--out".to_string(), "out/index.scip".to_string()];
    let plans = plan(Path::new("/repo"), &config(vec![with_command]));
    let planned = planned(&plans[0]);
    assert_eq!(planned.command.program, "my-indexer");
    assert_eq!(planned.command.args, ["--out", "out/index.scip"]);
    assert_eq!(planned.command.output, Path::new("/repo/out/index.scip"));
    assert_eq!(planned.command.max_bytes, 4 * BYTES_PER_MB);
    assert_eq!(planned.command.timeout, Duration::from_secs(1800));
    assert!(!planned.command.directory);
    assert_eq!(planned.log, Path::new("/repo/out/index.scip.basemind.log"));
}

#[test]
fn an_entry_without_a_command_runs_the_preset_of_its_language() {
    let mut go = entry("index.scip");
    go.languages = vec!["go".to_string()];
    let mut python = entry("index.scip");
    python.languages = vec!["python".to_string()];
    let plans = plan(Path::new("/work/demo"), &config(vec![go, python]));
    assert_eq!(planned(&plans[0]).command.program, "scip-go");
    assert_eq!(planned(&plans[0]).command.args, ["--output", "index.scip"]);
    assert_eq!(planned(&plans[1]).command.program, "scip-python");
    assert_eq!(
        planned(&plans[1]).command.args,
        ["index", ".", "--project-name", "demo"]
    );
}

#[test]
fn the_compiler_index_formats_run_their_own_presets() {
    let mut hiedb = entry(".hiedb");
    hiedb.format = ExternalIndexFormat::Hiedb;
    let mut store = entry(".build/default/index/store");
    store.format = ExternalIndexFormat::Indexstore;
    let plans = plan(Path::new("/repo"), &config(vec![hiedb, store]));
    assert_eq!(planned(&plans[0]).command.program, "hiedb");
    assert!(!planned(&plans[0]).command.directory);
    assert_eq!(planned(&plans[1]).command.program, "swift");
    assert!(planned(&plans[1]).command.directory);
}

#[test]
fn an_entry_that_cannot_be_run_says_why() {
    let mut unknown = entry("index.scip");
    unknown.languages = vec!["cobol".to_string()];
    let mut elsewhere = entry("build/index.scip");
    elsewhere.languages = vec!["go".to_string()];
    let globbed = entry("build/*.scip");
    let plans = plan(Path::new("/repo"), &config(vec![unknown, elsewhere, globbed]));
    assert!(reason(&plans[0]).contains("no indexer preset"));
    assert!(reason(&plans[1]).contains("writes `index.scip`, not `build/index.scip`"));
    assert!(reason(&plans[2]).contains("glob"));
}

#[cfg(unix)]
mod unix {
    use super::*;

    #[test]
    fn a_run_writes_the_index_and_records_the_commit_it_was_built_from() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut shell = entry("index.scip");
        shell.command = Some("sh".to_string());
        shell.args = vec!["-c".to_string(), "printf scip > index.scip".to_string()];
        let plans = plan(dir.path(), &config(vec![shell]));
        let reports = run_all(dir.path(), plans, Some("abc123"));
        let ran = reports[0].outcome.as_ref().expect("ran");
        assert_eq!(
            ran,
            &Ran {
                program: "sh".to_string(),
                bytes: 4
            }
        );
        let sidecar = read_sidecar(&dir.path().join("index.scip")).expect("sidecar");
        assert_eq!(
            sidecar,
            Sidecar {
                head: "abc123".to_string(),
                tool: "sh".to_string()
            }
        );
    }

    #[test]
    fn a_failing_command_and_a_skipped_entry_do_not_stop_the_others() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut failing = entry("a.scip");
        failing.command = Some("sh".to_string());
        failing.args = vec!["-c".to_string(), "exit 2".to_string()];
        let mut unknown = entry("b.scip");
        unknown.languages = vec!["cobol".to_string()];
        let mut working = entry("c.scip");
        working.command = Some("sh".to_string());
        working.args = vec!["-c".to_string(), "printf x > c.scip".to_string()];
        let plans = plan(dir.path(), &config(vec![failing, unknown, working]));
        let reports = run_all(dir.path(), plans, None);
        assert!(matches!(
            reports[0].outcome,
            Err(RunFailure::Failed(RunError::Failed { .. }))
        ));
        assert!(matches!(reports[1].outcome, Err(RunFailure::Skipped(_))));
        assert!(reports[2].outcome.is_ok());
        assert_eq!(read_sidecar(&dir.path().join("c.scip")), None);
    }
}

#[test]
fn the_clang_preset_follows_the_database_the_repository_holds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut clang = entry("index.scip");
    clang.languages = vec!["cpp".to_string()];
    let at_root = plan(dir.path(), &config(vec![clang.clone()]));
    assert_eq!(planned(&at_root[0]).command.program, "scip-clang");
    assert_eq!(
        planned(&at_root[0]).command.args,
        ["--compdb-path=compile_commands.json"]
    );

    std::fs::create_dir_all(dir.path().join("build")).expect("mkdir");
    std::fs::write(dir.path().join("build/compile_commands.json"), "[]").expect("write");
    let in_build = plan(dir.path(), &config(vec![clang]));
    assert_eq!(
        planned(&in_build[0]).command.args,
        ["--compdb-path=build/compile_commands.json"]
    );
}

#[test]
fn the_ruby_preset_adds_the_root_only_without_a_sorbet_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut ruby = entry("index.scip");
    ruby.languages = vec!["ruby".to_string()];
    let bare = plan(dir.path(), &config(vec![ruby.clone()]));
    assert_eq!(planned(&bare[0]).command.args, ["--index-file", "index.scip", "."]);

    std::fs::create_dir_all(dir.path().join("sorbet")).expect("mkdir");
    std::fs::write(dir.path().join("sorbet/config"), "--dir=.\n").expect("write");
    let sorbet = plan(dir.path(), &config(vec![ruby]));
    assert_eq!(planned(&sorbet[0]).command.args, ["--index-file", "index.scip"]);
}
