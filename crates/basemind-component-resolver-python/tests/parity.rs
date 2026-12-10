//! The component half of the Python resolver parity table (ADR-0063, #853).
//!
//! `resolver-python` and the engine compiled into the core under `code-intel-python` are the same
//! ty resolver, built twice: the component links it so a `slim` build can install it, the engine
//! links it so a `full` build needs no component. Nothing else proves they answer alike, so this
//! test indexes `parity/fixture/` into the real component binary and resolves `parity/answers.json`
//! through it.
//!
//! The table is a recording, not a derivation: it was filled from the component's own answers and
//! then reviewed row by row against the fixture, so a wrong answer copied in here would make the
//! parity test vacuous. The engine's half,
//! `crates/basemind-engine/src/intel/resolver_python_parity_tests.rs`, reads the same table.

use std::path::{Path, PathBuf};

use basemind_component_conformance::{Identity, Launcher};
use basemind_component_protocol::{ModuleBatch, ModuleIndex, ModuleItem, Request, Response};
use serde_json::Value;

/// The recorded answers, compiled in so a stale table is a recompile rather than a silent read.
const TABLE: &str = include_str!("parity/answers.json");

/// One row of the table: the lookup the stitch makes, and the file the resolver must name.
struct Case {
    importer: String,
    specifier: String,
    imported: Option<String>,
    submodule: bool,
    package: Option<String>,
    target: Option<String>,
}

impl Case {
    /// The lookup this row asks of the component.
    fn item(&self) -> ModuleItem {
        ModuleItem {
            importer: self.importer.clone(),
            specifier: self.specifier.clone(),
            imported: self.imported.clone(),
            submodule: self.submodule,
            package: self.package.clone(),
        }
    }

    /// How the row reads in a failure message.
    fn label(&self) -> String {
        match &self.imported {
            Some(imported) if self.submodule => {
                format!(
                    "{}: from {} import {imported} (submodule of {:?})",
                    self.importer, self.specifier, self.package
                )
            }
            Some(imported) => format!("{}: from {} import {imported}", self.importer, self.specifier),
            None => format!("{}: import {}", self.importer, self.specifier),
        }
    }
}

/// The table, parsed. A missing or mistyped field is a broken table, not a skipped case.
fn table() -> Vec<Case> {
    let document: Value = serde_json::from_str(TABLE).expect("answers.json is valid JSON");
    document
        .as_array()
        .expect("answers.json holds an array of cases")
        .iter()
        .map(|row| Case {
            importer: string(row, "importer"),
            specifier: string(row, "specifier"),
            imported: optional(row, "imported"),
            submodule: row["submodule"].as_bool().expect("submodule is a boolean"),
            package: optional(row, "package"),
            target: optional(row, "target"),
        })
        .collect()
}

fn string(row: &Value, key: &str) -> String {
    row[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} is a string"))
        .to_string()
}

fn optional(row: &Value, key: &str) -> Option<String> {
    match &row[key] {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => panic!("{key} is a string or null, not {other}"),
    }
}

/// The fixture tree, as the repository-relative paths the component indexes.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/parity/fixture")
}

fn collect(dir: &Path, root: &Path, files: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("the fixture is readable") {
        let path = entry.expect("a fixture entry").path();
        if path.is_dir() {
            collect(&path, root, files);
        } else {
            let rel = path.strip_prefix(root).expect("a path under the fixture");
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Every row resolves as the table records it, and every hit names a path the component read, so a
/// target that appeared out of nowhere could not pass.
#[test]
fn should_answer_the_recorded_table() {
    let root = fixture();
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();

    let mut session = Launcher::new(
        env!("CARGO_BIN_EXE_basemind-component-resolver-python"),
        Identity::new("resolver-python", env!("CARGO_PKG_VERSION")),
    )
    .start()
    .expect("the component starts");
    session.handshake().expect("the handshake answers");
    let indexed = session
        .call(1, &Request::Index(ModuleIndex { files }))
        .expect("the index call answers");
    assert!(matches!(indexed, Response::Indexed), "{indexed:?}");

    let cases = table();
    let lookups: Vec<ModuleItem> = cases.iter().map(Case::item).collect();
    let resolved = session
        .call(
            2,
            &Request::ResolveModule(ModuleBatch {
                config_id: 0,
                engine: "ty".to_string(),
                lookups,
            }),
        )
        .expect("the resolve call answers");
    let Response::Modules(result) = resolved else {
        panic!("a module batch answers with modules, not {resolved:?}");
    };

    assert_eq!(result.targets.len(), cases.len(), "one target per lookup");
    for (case, got) in cases.iter().zip(&result.targets) {
        assert_eq!(got, &case.target, "{}", case.label());
    }
    for case in &cases {
        if let Some(target) = &case.target {
            assert!(
                result.reads.contains(target),
                "{} resolved to {target}, which the component does not report reading",
                case.label()
            );
        }
    }
}
