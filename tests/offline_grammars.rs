//! `BASEMIND_OFFLINE` and `BASEMIND_GRAMMAR_OFFLINE` as `basemind lang install` reads them (#208).
//!
//! Each run gets an isolated grammar cache and a grammar manifest URL nothing listens on, so a
//! download attempt fails at the connection. The error distinguishes that from an offline refusal.

use std::process::{Command, Output};

const OFFLINE_REFUSAL: &str = "offline mode: missing grammars";
const NOWHERE: &str = "http://127.0.0.1:1/manifest.json";

fn lang_install(vars: &[(&str, &str)]) -> Output {
    lang_install_with_cached(vars, &[], None, &[])
}

fn lang_install_with_cached(vars: &[(&str, &str)], cached: &[&str], config: Option<&str>, flags: &[&str]) -> Output {
    let home = tempfile::tempdir().expect("data home");
    let comms = tempfile::tempdir().expect("comms dir");
    let grammars = tempfile::tempdir().expect("grammar cache");
    if !cached.is_empty() {
        // The installer inventories the pack's versioned cache without loading its libraries.
        let version = basemind::grammar_pins::pack_version().expect("grammar pack version");
        let libs = grammars
            .path()
            .join("tree-sitter-language-pack")
            .join(format!("v{version}"))
            .join("libs");
        std::fs::create_dir_all(&libs).expect("versioned grammar cache");
        let prefix = std::env::consts::DLL_PREFIX;
        let suffix = std::env::consts::DLL_SUFFIX;
        for language in cached {
            std::fs::write(libs.join(format!("{prefix}tree_sitter_{language}{suffix}")), []).expect("cache marker");
        }
    }
    let cwd = tempfile::tempdir().expect("not a project");
    if let Some(config) = config {
        std::fs::write(cwd.path().join("basemind.toml"), config).expect("language configuration");
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_basemind"));
    command
        .args(flags)
        .args(["lang", "install"])
        .current_dir(cwd.path())
        .env("BASEMIND_DATA_HOME", home.path())
        .env("BASEMIND_COMMS_DIR", comms.path())
        .env("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", grammars.path())
        .env("TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL", NOWHERE)
        .env_remove("BASEMIND_OFFLINE")
        .env_remove("BASEMIND_GRAMMAR_OFFLINE");
    command.envs(vars.iter().copied());
    command.output().expect("run basemind lang install")
}

#[test]
fn offline_install_requires_config_file_grammars() {
    let vars = [("BASEMIND_OFFLINE", "1")];
    let mut cached = basemind::lang::OVERRIDE_LANGUAGES.to_vec();
    for flags in [&[][..], &["--verbose"]] {
        let output = lang_install_with_cached(&vars, &cached, None, flags);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success(), "installation accepted an incomplete cache");
        assert!(!stdout.contains("grammars ready"), "{stdout}");
        assert!(!stdout.contains("already cached"), "{stdout}");
        assert!(stderr.contains(OFFLINE_REFUSAL), "{stderr}");
        assert!(stderr.contains(r#"missing grammars ["ini", "toml"]"#), "{stderr}");
    }

    cached.extend(["ini", "toml"]);
    let output = lang_install_with_cached(&vars, &cached, None, &["--quiet"]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stdout.is_empty(), "{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn offline_install_checks_configured_preloads_with_the_default_grammars() {
    let vars = [("BASEMIND_OFFLINE", "1")];
    let config = Some(
        r#""$schema" = "v1"
[languages.rust]
preload = true
[languages.ini]
preload = true
[languages.toml]
preload = true
[languages.yaml]
preload = true
"#,
    );
    let mut cached = basemind::lang::OVERRIDE_LANGUAGES.to_vec();
    let output = lang_install_with_cached(&vars, &cached, config, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "installation accepted an incomplete cache");
    assert!(
        stderr.contains(r#"missing grammars ["ini", "toml", "yaml"]"#),
        "{stderr}"
    );

    cached.extend(["ini", "toml", "yaml"]);
    let output = lang_install_with_cached(&vars, &cached, config, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn an_offline_switch_refuses_the_grammar_download_and_names_both_variables() {
    for vars in [
        [("BASEMIND_OFFLINE", "1")],
        [("BASEMIND_OFFLINE", "true")],
        [("BASEMIND_OFFLINE", "on")],
        [("BASEMIND_GRAMMAR_OFFLINE", "1")],
        [("BASEMIND_GRAMMAR_OFFLINE", "ON")],
        [("BASEMIND_GRAMMAR_OFFLINE", "yes")],
    ] {
        let output = lang_install(&vars);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{vars:?}: {stderr}");
        assert!(stderr.contains(OFFLINE_REFUSAL), "{vars:?}: {stderr}");
        assert!(
            stderr.contains("BASEMIND_OFFLINE or BASEMIND_GRAMMAR_OFFLINE is set"),
            "{vars:?}: {stderr}"
        );
    }
}

#[test]
fn a_false_offline_value_tries_the_download() {
    for vars in [
        [("BASEMIND_GRAMMAR_OFFLINE", "false")],
        [("BASEMIND_GRAMMAR_OFFLINE", "no")],
        [("BASEMIND_GRAMMAR_OFFLINE", "off")],
        [("BASEMIND_GRAMMAR_OFFLINE", "0")],
        [("BASEMIND_OFFLINE", "false")],
        [("BASEMIND_OFFLINE", "0")],
        [("BASEMIND_OFFLINE", "Off")],
    ] {
        let output = lang_install(&vars);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "{vars:?}: the manifest URL is unreachable: {stderr}"
        );
        assert!(!stderr.contains(OFFLINE_REFUSAL), "{vars:?}: {stderr}");
        assert!(stderr.contains("grammar download failed"), "{vars:?}: {stderr}");
    }
}

#[test]
fn an_offline_switch_that_is_not_a_boolean_stops_the_command_naming_it() {
    for name in ["BASEMIND_OFFLINE", "BASEMIND_GRAMMAR_OFFLINE"] {
        let output = lang_install(&[(name, "maybe")]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "{name}=\"maybe\" is not a boolean: use 1, true, yes, on or 0, false, no, off"
            )),
            "{name}: {stderr}"
        );
        assert!(!stderr.contains("grammar download failed"), "{name}: {stderr}");
    }
}
