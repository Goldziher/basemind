//! Golden facts of [`super::populate`]: one case per construct the tree-sitter queries missed or got wrong.

use super::*;
use crate::intel::model::ResolvedEdge;

fn facts(src: &str) -> FileResolvedRefs {
    let mut out = FileResolvedRefs::new("python");
    assert!(populate(src.as_bytes(), &mut out), "{src:?} must parse");
    out
}

fn start_of(src: &str, needle: &str, occurrence: usize) -> u32 {
    src.match_indices(needle).nth(occurrence).expect("needle present").0 as u32
}

fn exports(src: &str) -> Vec<(String, u32)> {
    let mut exports: Vec<_> = facts(src).exports.into_iter().map(|e| (e.name, e.name_start)).collect();
    exports.sort();
    exports
}

fn export(name: &str, start: u32) -> (String, u32) {
    (name.to_string(), start)
}

#[test]
fn definitions_and_assignments_export_their_identifier() {
    let src = "def f():\n    pass\n\n@deco\nclass C:\n    pass\n\nVALUE = 1\nTYPED: int = 2\n";
    assert_eq!(
        exports(src),
        [
            export("C", start_of(src, "C:", 0)),
            export("TYPED", start_of(src, "TYPED", 0)),
            export("VALUE", start_of(src, "VALUE", 0)),
            export("f", start_of(src, "f()", 0)),
        ]
    );
}

#[test]
fn names_bound_under_compound_statements_are_exports() {
    let src = "\
try:
    from fast import encode
except ImportError:
    def encode(data):
        return data
if FLAG:
    BRANCH = 1
else:
    BRANCH = 2
for LOOP in items:
    pass
with open(p) as HANDLE:
    pass
match cmd:
    case _:
        MATCHED = 1
while True:
    LOOPED = 1
";
    let names: Vec<String> = exports(src).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["BRANCH", "HANDLE", "LOOP", "LOOPED", "MATCHED", "encode"]);
}

#[test]
fn a_name_exports_once_at_its_first_binding() {
    let src = "X = 1\nX = 2\n";
    assert_eq!(exports(src), [export("X", 0)]);
}

#[test]
fn unpack_targets_and_type_aliases_export_each_name() {
    let src = "a, (b, *c) = 1, (2, 3)\n[d, e] = 1, 2\ntype Alias = int\nobj.attr = 1\nitems[0] = 1\n";
    let names: Vec<String> = exports(src).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["Alias", "a", "b", "c", "d", "e"]);
}

#[test]
fn function_locals_and_bare_annotations_are_not_exports() {
    let src = "def f():\n    local = 1\n    def inner():\n        pass\nclass C:\n    field = 1\nANNOTATED: int\n";
    assert_eq!(exports(src), [export("C", start_of(src, "C:", 0)), export("f", 4)]);
}

#[test]
fn imports_alone_are_not_exports() {
    assert!(exports("import os\nfrom m import f\n").is_empty());
}

/// (local, specifier, imported, local_start)
type ImportRow = (String, String, Option<String>, u32);

fn imports(src: &str) -> Vec<ImportRow> {
    let mut imports: Vec<_> = facts(src)
        .imports
        .into_iter()
        .map(|i| (i.local, i.specifier, i.imported, i.local_start))
        .collect();
    imports.sort_by_key(|import| import.3);
    imports
}

fn import(local: &str, specifier: &str, imported: Option<&str>, start: u32) -> ImportRow {
    (
        local.to_string(),
        specifier.to_string(),
        imported.map(str::to_string),
        start,
    )
}

#[test]
fn import_forms_bind_the_local_name_at_its_identifier() {
    let cases: &[(&str, Vec<ImportRow>)] = &[
        ("import os\n", vec![import("os", "os", None, 7)]),
        ("import os.path\n", vec![import("os", "os.path", None, 7)]),
        ("import a.b.c as n\n", vec![import("n", "a.b.c", None, 16)]),
        (
            "import a, b.c as d\n",
            vec![import("a", "a", None, 7), import("d", "b.c", None, 17)],
        ),
        ("from m import f\n", vec![import("f", "m", Some("f"), 14)]),
        ("from m import x as y\n", vec![import("y", "m", Some("x"), 19)]),
        ("from . import views\n", vec![import("views", ".", Some("views"), 14)]),
        (
            "from .impl import helper as helper\n",
            vec![import("helper", ".impl", Some("helper"), 28)],
        ),
        (
            "from ..pkg.mod import g\n",
            vec![import("g", "..pkg.mod", Some("g"), 22)],
        ),
        ("from m import *\n", vec![]),
    ];
    for (src, expected) in cases {
        assert_eq!(&imports(src), expected, "imports of {src:?}");
    }
}

#[test]
fn imports_inside_try_and_functions_are_recorded() {
    let src = "try:\n    import ujson as json\nexcept ImportError:\n    import json\n\ndef f():\n    from m import g\n";
    let locals: Vec<String> = imports(src).into_iter().map(|import| import.0).collect();
    assert_eq!(locals, ["json", "json", "g"]);
}

#[test]
fn several_imports_of_one_package_each_bind_the_package_name() {
    let src = "import a.b\nimport a.c\n";
    assert_eq!(
        imports(src),
        [import("a", "a.b", None, 7), import("a", "a.c", None, 18)]
    );
}

fn star_reexports(src: &str) -> Vec<(String, u32)> {
    facts(src)
        .reexports
        .into_iter()
        .map(|reexport| {
            assert!(reexport.named.is_none() && !reexport.is_type);
            (reexport.specifier, reexport.specifier_start)
        })
        .collect()
}

#[test]
fn star_imports_are_star_reexports_anchored_at_the_specifier() {
    let src = "from .impl import *\nfrom os.path import *\nfrom . import *\nfrom ..up import *\n";
    assert_eq!(
        star_reexports(src),
        [
            (".impl".to_string(), start_of(src, ".impl", 0)),
            ("os.path".to_string(), start_of(src, "os.path", 0)),
            (".".to_string(), start_of(src, ". import", 0)),
            ("..up".to_string(), start_of(src, "..up", 0)),
        ]
    );
}

#[test]
fn a_star_import_binds_no_import_edge() {
    assert!(imports("from .impl import *\n").is_empty());
}

#[test]
fn a_star_import_inside_a_conditional_is_still_a_module_level_reexport() {
    let src = "try:\n    from fast import *\nexcept ImportError:\n    from slow import *\n";
    let specifiers: Vec<String> = star_reexports(src)
        .into_iter()
        .map(|(specifier, _)| specifier)
        .collect();
    assert_eq!(specifiers, ["fast", "slow"]);
}

#[test]
fn a_file_that_does_not_parse_leaves_the_facts_untouched() {
    let mut out = FileResolvedRefs::new("python");
    assert!(!populate(b"def broken(:\n", &mut out));
    assert!(!populate(b"x = 1\n\xff\xfe\n", &mut out));
    assert!(out.exports.is_empty() && out.imports.is_empty() && out.reexports.is_empty());
}

#[test]
fn resolve_reports_the_ruff_engine_with_edges_and_facts() {
    let src = "import os\ndef f():\n    return os\n";
    let refs = resolve("python", src.as_bytes()).expect("the file parses");
    let use_start = src.rfind("os").expect("the use") as u32;
    assert_eq!(refs.engine, Some(ResolveEngine::Ruff));
    assert_eq!(refs.language, "python");
    assert_eq!(
        refs.intra,
        [ResolvedEdge {
            use_start,
            use_end: use_start + 2,
            def_start: 7,
            def_end: 9,
        }]
    );
    assert_eq!(refs.imports.len(), 1);
    assert_eq!(
        refs.exports
            .iter()
            .map(|export| export.name.as_str())
            .collect::<Vec<_>>(),
        ["f"]
    );
}

#[test]
fn resolve_declines_a_file_that_does_not_parse() {
    assert!(resolve("python", b"def broken(:\n").is_none());
    assert!(resolve("python", b"x = 1\n\xff\xfe\n").is_none());
}

#[test]
fn populate_leaves_the_edges_to_the_stack_graph_engine() {
    let mut out = FileResolvedRefs::new("python");
    assert!(populate(b"import os\nx = os\n", &mut out));
    assert!(out.intra.is_empty());
    assert_eq!(out.exports.len(), 1);
}
