use super::*;

fn family(name: &str) -> &'static Family {
    FAMILIES.iter().find(|family| family.name == name).expect("family")
}

#[test]
fn every_family_names_a_binary_inputs_and_a_command() {
    for family in FAMILIES {
        assert!(!family.binary.is_empty(), "{}", family.name);
        assert!(!family.build_inputs.is_empty(), "{}", family.name);
        assert!(!family.index_command.is_empty(), "{}", family.name);
        assert!(!family.languages.is_empty(), "{}", family.name);
    }
}

#[test]
fn a_go_module_is_detected_without_the_indexer_on_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("go.mod"), "module x\n").expect("write");
    let reports = detect(dir.path(), &[], false);
    let go = reports.iter().find(|r| r.family.name == "go").expect("go");
    assert!(go.applies());
    assert_eq!(go.binary_path, None);
    assert!(go.summary().contains("scip-go not on PATH"));
    assert!(go.summary().contains("go.mod"));
    let python = reports.iter().find(|r| r.family.name == "python").expect("python");
    assert!(!python.applies());
}

#[test]
fn an_extension_input_matches_a_root_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("app.sln"), "").expect("write");
    let reports = detect(dir.path(), &[], false);
    let dotnet = reports.iter().find(|r| r.family.name == "dotnet").expect("dotnet");
    assert_eq!(dotnet.build_inputs_present, vec!["*.sln"]);
}

#[test]
fn the_indexer_is_found_in_the_first_path_directory_that_holds_it() {
    let first = tempfile::tempdir().expect("tempdir");
    let second = tempfile::tempdir().expect("tempdir");
    std::fs::write(second.path().join("scip-go"), "").expect("write");
    let dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];
    assert_eq!(find_on_path("scip-go", &dirs), Some(second.path().join("scip-go")));
    assert_eq!(find_on_path("scip-ruby", &dirs), None);
    assert_eq!(family("go").binary, "scip-go");
}

#[test]
fn detection_without_versions_never_runs_a_binary() {
    let bin = tempfile::tempdir().expect("tempdir");
    let marker = bin.path().join("ran");
    let script = bin.path().join("scip-go");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).expect("write");
    let reports = detect(bin.path(), &[bin.path().to_path_buf()], false);
    let go = reports.iter().find(|r| r.family.name == "go").expect("go");
    assert_eq!(go.binary_path.as_deref(), Some(script.as_path()));
    assert_eq!(go.version, None);
    assert!(!marker.exists());
}

#[cfg(unix)]
#[test]
fn a_version_probe_reads_the_first_output_line() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().expect("tempdir");
    let script = bin.path().join("scip-go");
    std::fs::write(&script, "#!/bin/sh\necho 'scip-go v0.1.26'\n").expect("write");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let reports = detect(bin.path(), &[bin.path().to_path_buf()], true);
    let go = reports.iter().find(|r| r.family.name == "go").expect("go");
    assert_eq!(go.version.as_deref(), Some("scip-go v0.1.26"));
}

#[test]
fn the_go_command_names_the_output_the_family_declares() {
    let go = family("go");
    assert_eq!(go.index_command, "scip-go --output index.scip");
    assert!(go.index_command.ends_with(go.output));
}
