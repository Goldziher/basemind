//! The `load()` bindings and public globals of a Starlark file, and the functions and unbound
//! commands of a shell script.

use super::tests::grammar_unavailable;
use super::*;

fn facts(lang: LangId, src: &str) -> Option<FileResolvedRefs> {
    if grammar_unavailable(lang) {
        return None;
    }
    Some(resolve_stackgraph(lang, src.as_bytes()).unwrap_or_else(|| panic!("{lang} resolution failed for {src:?}")))
}

fn export_names(refs: &FileResolvedRefs) -> Vec<&str> {
    let mut names: Vec<&str> = refs.exports.iter().map(|export| export.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn unbound_names(refs: &FileResolvedRefs) -> Vec<String> {
    refs.unbound
        .iter()
        .map(|reference| reference.qualified_name())
        .collect()
}

const LOADS: &str = "load(\"//tools:defs.bzl\", \"macro\", '_hidden', helper = \"other\")\n\
                     load(\n    \":local.bzl\",\n    \"one\",\n    two = \"z\",\n)\n\
                     macro(name = \"a\")\n";

#[test]
fn every_loaded_symbol_is_an_import_of_its_label() {
    let Some(refs) = facts("starlark", LOADS) else {
        return;
    };
    let mut sorted: Vec<_> = refs.imports.iter().collect();
    sorted.sort_by_key(|import| import.local_start);
    let imports: Vec<(&str, &str, Option<&str>)> = sorted
        .into_iter()
        .map(|import| {
            (
                import.local.as_str(),
                import.specifier.as_str(),
                import.imported.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        imports,
        [
            ("macro", "//tools:defs.bzl", Some("macro")),
            ("_hidden", "//tools:defs.bzl", Some("_hidden")),
            ("helper", "//tools:defs.bzl", Some("other")),
            ("one", ":local.bzl", Some("one")),
            ("two", ":local.bzl", Some("z")),
        ]
    );
}

#[test]
fn a_loaded_name_is_anchored_on_the_definition_the_rules_bind_to() {
    let Some(refs) = facts("starlark", LOADS) else {
        return;
    };
    let used = LOADS.rfind("macro(").unwrap() as u32;
    let edge = refs
        .intra
        .iter()
        .find(|edge| edge.use_start == used)
        .expect("the use binds in the file");
    let import = refs.imports.iter().find(|import| import.local == "macro").unwrap();
    assert_eq!(edge.def_start, import.local_start);
    let alias = refs.imports.iter().find(|import| import.local == "helper").unwrap();
    assert_eq!(alias.local_start as usize, LOADS.find("helper").unwrap());
}

#[test]
fn only_public_top_level_names_are_exported() {
    let src = "def macro(name):\n    inner = 1\n    return inner\n\ndef _private():\n    pass\n\nPUBLIC = 1\n\
               _HIDDEN = 2\nx, y = 1, 2\nif True:\n    nested = 3\n";
    let Some(refs) = facts("starlark", src) else {
        return;
    };
    assert_eq!(export_names(&refs), ["PUBLIC", "macro"]);
    let macro_export = refs.exports.iter().find(|export| export.name == "macro").unwrap();
    assert_eq!(macro_export.name_start as usize, src.find("macro").unwrap());
}

#[test]
fn a_file_with_no_load_has_no_imports() {
    let Some(refs) = facts("starlark", "x = 1\nload_me = 2\n") else {
        return;
    };
    assert!(refs.imports.is_empty());
}

const SCRIPT: &str = "source ./lib.sh\n. ./other.sh\nfrom_lib\nhelper() { :; }\nhelper\nls /tmp\n./run.sh\n";

#[test]
fn every_function_definition_is_an_export() {
    let src = "a() { :; }\nfunction b { :; }\nif true; then\n  c() { :; }\nfi\n";
    let Some(refs) = facts("bash", src) else {
        return;
    };
    assert_eq!(export_names(&refs), ["a", "b", "c"]);
    let a = refs.exports.iter().find(|export| export.name == "a").unwrap();
    assert_eq!(a.name_start, 0, "the export is anchored on the name word");
}

#[test]
fn a_command_the_sourcing_script_does_not_define_is_unbound() {
    let Some(refs) = facts("bash", SCRIPT) else {
        return;
    };
    assert_eq!(unbound_names(&refs), ["from_lib", "ls"]);
    let command = &refs.unbound[0];
    assert_eq!(&SCRIPT[command.start as usize..command.end as usize], "from_lib");
}

#[test]
fn a_script_that_sources_nothing_records_no_unbound_command() {
    let Some(refs) = facts("bash", "helper() { :; }\nhelper\nfrom_lib\nls\n") else {
        return;
    };
    assert!(refs.unbound.is_empty());
    assert_eq!(export_names(&refs), ["helper"]);
}
