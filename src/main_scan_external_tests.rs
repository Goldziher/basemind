use super::*;
use basemind::intel::external_index::run::IndexerCommand;
use basemind::intel::external_index::runner::Planned;
use std::time::Duration;

fn planned(program: &str, args: &[&str], root: &std::path::Path) -> Plan {
    Plan::Run(Planned {
        rel: "index.scip".to_string(),
        command: IndexerCommand {
            program: program.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
            output: root.join("index.scip"),
            directory: false,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        },
        log: root.join("index.scip.basemind.log"),
    })
}

#[test]
fn a_clang_preset_without_a_database_is_skipped_with_the_fix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let plan = with_compdb(
        dir.path(),
        &[],
        planned("scip-clang", &["--compdb-path=compile_commands.json"], dir.path()),
    );
    let Plan::Skip { rel, reason } = plan else {
        panic!("expected a skip");
    };
    assert_eq!(rel, "index.scip");
    assert!(reason.contains("-DCMAKE_EXPORT_COMPILE_COMMANDS=ON"), "{reason}");
}

#[test]
fn a_clang_preset_reads_the_database_cmake_left_in_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("build")).expect("mkdir");
    std::fs::write(dir.path().join("build/compile_commands.json"), "[]").expect("write");
    let plan = with_compdb(
        dir.path(),
        &[],
        planned("scip-clang", &["--compdb-path=compile_commands.json"], dir.path()),
    );
    let Plan::Run(run) = plan else {
        panic!("expected a run");
    };
    assert_eq!(run.command.args, ["--compdb-path=build/compile_commands.json"]);
}

#[test]
fn an_operator_command_and_other_indexers_are_left_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (program, args) in [("scip-clang", ["--compdb-path=out/db.json"]), ("scip-go", ["--output"])] {
        let before = planned(program, &args, dir.path());
        assert_eq!(with_compdb(dir.path(), &[], before.clone()), before);
    }
}
