//! Parity between the `resolver-python` component and the ty resolver compiled into the core
//! (ADR-0063, #853).
//!
//! `crates/basemind-component-resolver-python/tests/parity.rs` drives the component over
//! `tests/parity/fixture/`; this test drives [`PythonResolver`] — ty first, then the path
//! arithmetic a ty miss falls back to — over the same fixture and the same
//! `tests/parity/answers.json`. Both must answer the table, so the two builds a user can install
//! (`slim` plus the component, `full` with the engine) cannot disagree about a Python import.
//!
//! The table was recorded from the component and reviewed by hand against the fixture before it
//! was committed: each target is the file Python's own import machinery would load for that
//! statement, not merely what one resolver happened to say. Rows cover a flat module, an absolute
//! import under `src/`, the defined `src/`-before-root rule for an ambiguous name, a miss, a
//! regular package (relative import, a relative climb with a tail, and `from … import` read as a
//! submodule), a stub-only module, and a `src/` package's submodule.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::python::PythonResolver;
use super::*;

/// One row of the recorded table.
#[derive(Deserialize)]
struct Case {
    importer: String,
    specifier: String,
    imported: Option<String>,
    submodule: bool,
    package: Option<String>,
    target: Option<String>,
}

impl Case {
    /// The import edge the stitch would hand the resolver for this row.
    fn edge(&self) -> ImportEdge {
        ImportEdge {
            local: self.imported.clone().unwrap_or_else(|| "mod".to_string()),
            specifier: self.specifier.clone(),
            imported: self.imported.clone(),
            is_type: false,
            local_start: 0,
            module_only: false,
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

/// The shared table and the fixture it was recorded over, both in the component crate.
fn parity_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../basemind-component-resolver-python/tests/parity")
}

fn table() -> Vec<Case> {
    let path = parity_dir().join("answers.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The fixture tree, as the repository-relative paths the resolver is built over.
fn fixture_files() -> Vec<String> {
    let root = parity_dir().join("fixture");
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    files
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

/// Every row resolves as the component's table records it.
#[test]
fn should_answer_the_recorded_table() {
    let files = fixture_files();
    let root = parity_dir().join("fixture");
    let resolver = PythonResolver::with_ty(files.iter().map(String::as_str));
    let cases = table();

    for (index, case) in cases.iter().enumerate() {
        let edge = case.edge();
        let package = case.package.as_deref().map(RelPath::from);
        let mut probes = ProbeSet::default();
        let got = if case.submodule {
            resolver.resolve_submodule(&root, &case.importer, package.as_ref(), &edge, &mut probes)
        } else {
            resolver.resolve(&root, &case.importer, &edge, &mut probes)
        };
        let got = got.and_then(|rel| rel.as_str().map(str::to_string));
        assert_eq!(got, case.target, "case {index}: {}", case.label());
    }
}
