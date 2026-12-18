use super::*;

fn repo() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn touch(root: &Path, rel: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, "[]").expect("write");
}

fn bin_with(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
    let dir = repo();
    for name in names {
        std::fs::write(dir.path().join(name), "").expect("write");
    }
    let dirs = vec![dir.path().to_path_buf()];
    (dir, dirs)
}

#[test]
fn a_database_at_the_root_wins_over_one_in_build() {
    let dir = repo();
    touch(dir.path(), COMPDB);
    touch(dir.path(), BUILD_COMPDB);
    assert_eq!(compdb(dir.path(), &[]), Compdb::Present(COMPDB.to_string()));
    assert_eq!(clang_args(dir.path()), ["--compdb-path=compile_commands.json"]);
}

#[test]
fn the_database_cmake_left_in_build_is_used_when_the_root_has_none() {
    let dir = repo();
    touch(dir.path(), BUILD_COMPDB);
    assert_eq!(compdb(dir.path(), &[]), Compdb::Present(BUILD_COMPDB.to_string()));
    assert_eq!(clang_args(dir.path()), ["--compdb-path=build/compile_commands.json"]);
}

#[test]
fn only_the_preset_arguments_are_rewritten() {
    let args = |parts: &[&str]| parts.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert!(is_preset_clang_args(&args(&["--compdb-path=compile_commands.json"])));
    assert!(is_preset_clang_args(&args(&[
        "--compdb-path=build/compile_commands.json"
    ])));
    assert!(!is_preset_clang_args(&args(&["--compdb-path=out/db.json"])));
    assert!(!is_preset_clang_args(&args(&[
        "--compdb-path=compile_commands.json",
        "-j4"
    ])));
}

#[test]
fn clang_args_default_to_the_root_database() {
    assert_eq!(clang_args(repo().path()), ["--compdb-path=compile_commands.json"]);
}

#[test]
fn a_cmake_project_with_cmake_on_path_can_generate_the_database() {
    let dir = repo();
    touch(dir.path(), CMAKE_LISTS);
    let (_bin, dirs) = bin_with(&["cmake"]);
    assert_eq!(compdb(dir.path(), &dirs), Compdb::Generatable);
}

#[test]
fn a_cmake_project_without_cmake_names_the_fix() {
    let dir = repo();
    touch(dir.path(), CMAKE_LISTS);
    let Compdb::Missing(text) = compdb(dir.path(), &[]) else {
        panic!("expected Missing");
    };
    assert!(text.contains("-DCMAKE_EXPORT_COMPILE_COMMANDS=ON"));
    assert!(text.contains("bear -- <your build command>"));
    assert!(text.contains("`bear` is not on PATH"));
}

#[test]
fn the_missing_text_says_when_bear_is_available() {
    let (_bin, dirs) = bin_with(&["bear"]);
    let Compdb::Missing(text) = compdb(repo().path(), &dirs) else {
        panic!("expected Missing");
    };
    assert!(text.contains("`bear` is on PATH"));
}

#[test]
fn generating_without_a_way_to_make_one_is_an_error_with_the_fix() {
    let error = generate_compdb(repo().path(), &[], Duration::from_secs(5)).expect_err("missing");
    assert!(matches!(error, CompdbError::Missing(_)));
    assert!(error.to_string().contains("compile_commands.json"));
}

#[test]
fn generating_returns_an_existing_database_without_running_anything() {
    let dir = repo();
    touch(dir.path(), BUILD_COMPDB);
    let rel = generate_compdb(dir.path(), &[], Duration::from_secs(5)).expect("present");
    assert_eq!(rel, BUILD_COMPDB);
}

#[cfg(unix)]
#[test]
fn generating_runs_the_cmake_configure_step_and_returns_the_build_database() {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo();
    touch(dir.path(), CMAKE_LISTS);
    let bin = repo();
    let stub = bin.path().join("cmake");
    std::fs::write(
        &stub,
        "#!/bin/sh\nmkdir -p build\nprintf '%s ' \"$@\" > build/args.txt\necho '[]' > build/compile_commands.json\n",
    )
    .expect("write");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let dirs = vec![bin.path().to_path_buf()];

    let rel = generate_compdb(dir.path(), &dirs, Duration::from_secs(20)).expect("generated");
    assert_eq!(rel, BUILD_COMPDB);
    assert!(dir.path().join(BUILD_COMPDB).is_file());
    let args = std::fs::read_to_string(dir.path().join("build/args.txt")).expect("args");
    assert_eq!(args.trim(), "-S . -B build -DCMAKE_EXPORT_COMPILE_COMMANDS=ON");
}

#[cfg(unix)]
#[test]
fn a_configure_step_that_writes_no_database_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo();
    touch(dir.path(), CMAKE_LISTS);
    let bin = repo();
    let stub = bin.path().join("cmake");
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").expect("write");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let error = generate_compdb(dir.path(), &[bin.path().to_path_buf()], Duration::from_secs(20)).expect_err("none");
    assert!(matches!(error, CompdbError::Configure(_)), "{error}");
}

#[test]
fn ruby_with_a_sorbet_config_takes_its_files_from_it() {
    let dir = repo();
    touch(dir.path(), SORBET_CONFIG);
    assert_eq!(ruby_args(dir.path()), ["--index-file", "index.scip"]);
}

#[test]
fn ruby_without_a_sorbet_config_is_given_the_repository_root() {
    assert_eq!(ruby_args(repo().path()), ["--index-file", "index.scip", "."]);
}

#[test]
fn setup_notes_name_each_missing_prerequisite_and_stay_quiet_otherwise() {
    let dir = repo();
    assert!(setup_notes(dir.path(), &[]).is_empty());

    touch(dir.path(), CMAKE_LISTS);
    touch(dir.path(), "Gemfile");
    let notes = setup_notes(dir.path(), &[]);
    assert_eq!(notes.len(), 2);
    assert!(notes[0].starts_with("clang: no compile_commands.json"));
    assert!(notes[1].starts_with("ruby: no sorbet/config"));

    let (_bin, dirs) = bin_with(&["cmake"]);
    assert!(setup_notes(dir.path(), &dirs)[0].contains("writes build/compile_commands.json"));

    touch(dir.path(), BUILD_COMPDB);
    touch(dir.path(), SORBET_CONFIG);
    assert!(setup_notes(dir.path(), &dirs).is_empty());
}
