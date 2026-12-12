//! Golden cases of [`super::analyze`]: name resolution through ruff's scopes and the re-exports
//! `__all__` and explicit aliases name.

use ruff_python_parser::parse_module;

use super::*;

fn analysis(src: &str, resolve_names: bool) -> Analysis {
    let parsed = parse_module(src).expect("the source parses");
    analyze(src, &parsed.syntax().body, resolve_names)
}

/// The byte where the `occurrence`-th `needle` begins.
fn at(src: &str, needle: &str, occurrence: usize) -> u32 {
    src.match_indices(needle).nth(occurrence).expect("needle present").0 as u32
}

/// `(use_start, def_start)` of every intra-file edge, by use.
fn edges(src: &str) -> Vec<(u32, u32)> {
    analysis(src, true)
        .intra
        .iter()
        .map(|edge| (edge.use_start, edge.def_start))
        .collect()
}

#[test]
fn a_local_assignment_shadows_the_module_name_inside_its_function_only() {
    let src = "x = 1\ndef f():\n    x = 2\n    return x\nprint(x)\n";
    assert_eq!(
        edges(src),
        [
            (at(src, "return x", 0) + 7, at(src, "x = 2", 0)),
            (at(src, "print(x)", 0) + 6, 0),
        ]
    );
}

#[test]
fn class_attributes_are_visible_to_the_class_body_and_not_to_its_methods() {
    let src = "class C:\n    a = 1\n    b = a\n    def m(self):\n        return a\n";
    assert_eq!(edges(src), [(at(src, "= a\n", 0) + 2, at(src, "a = 1", 0))]);
}

#[test]
fn a_function_body_sees_a_name_defined_after_the_function() {
    let src = "def early():\n    return later()\ndef later():\n    return 1\n";
    assert_eq!(
        edges(src),
        [(at(src, "return later", 0) + 7, at(src, "def later", 0) + 4)]
    );
}

#[test]
fn a_global_declaration_binds_assignments_and_reads_to_the_module_name() {
    let src = "counter = 0\ndef bump():\n    global counter\n    counter += 1\n    return counter\n";
    assert_eq!(
        edges(src),
        [
            (at(src, "counter += 1", 0), 0),
            (at(src, "return counter", 0) + 7, 0),
        ]
    );
}

#[test]
fn a_nonlocal_declaration_binds_reads_to_the_enclosing_function_name() {
    let src = "def outer():\n    n = 0\n    def inner():\n        nonlocal n\n        n = 1\n        return n\n    return inner\n";
    assert_eq!(
        edges(src),
        [
            (at(src, "return n", 0) + 7, at(src, "n = 0", 0)),
            (at(src, "return inner", 0) + 7, at(src, "inner():", 0)),
        ]
    );
}

#[test]
fn comprehension_targets_stay_in_the_comprehension_and_the_first_iterable_is_outside_it() {
    let src = "items = [1]\nsquares = [i * i for i in items]\nleak = i\n";
    let first = at(src, "i * i", 0);
    assert_eq!(
        edges(src),
        [
            (first, at(src, "i in", 0)),
            (first + 4, at(src, "i in", 0)),
            (at(src, "items]", 0), 0),
        ]
    );
}

#[test]
fn a_walrus_in_a_comprehension_binds_in_the_enclosing_scope() {
    let src = "data = [1]\ntotal = [y for x in data if (y := x)]\nprint(y)\n";
    let walrus = at(src, "y :=", 0);
    assert_eq!(
        edges(src),
        [
            (at(src, "y for", 0), walrus),
            (at(src, "data if", 0), 0),
            (at(src, "x)", 0), at(src, "x in", 0)),
            (at(src, "y)", 0), walrus),
        ]
    );
}

#[test]
fn a_deleted_name_resolves_to_nothing_but_a_live_one_resolves_to_its_import() {
    assert_eq!(edges("import os\nos.path\n"), [(at("import os\nos.path\n", "os.path", 0), 7)]);
    assert!(edges("import os\ndel os\nos.path\n").is_empty());
}

#[test]
fn an_exception_name_resolves_inside_its_handler_and_not_after_it() {
    let src = "try:\n    pass\nexcept ValueError as err:\n    print(err)\nprint(err)\n";
    assert_eq!(edges(src), [(at(src, "err)", 0), at(src, "err:", 0))]);
}

#[test]
fn parameters_bind_in_the_function_and_type_parameters_in_its_annotation_scope() {
    let src = "def f(a, *args, b=1, **kw):\n    return a + b\ndef g[T](x: T) -> T:\n    pass\n";
    assert_eq!(
        edges(src),
        [
            (at(src, "a + b", 0), at(src, "a,", 0)),
            (at(src, "b\ndef", 0), at(src, "b=1", 0)),
            (at(src, "T)", 0), at(src, "T]", 0)),
            (at(src, "T:", 0), at(src, "T]", 0)),
        ]
    );
}

#[test]
fn an_import_binding_is_anchored_at_the_name_the_statement_binds() {
    let src = "import os.path as p\np.join\n";
    assert_eq!(edges(src), [(at(src, "p.join", 0), at(src, "as p", 0) + 3)]);
}

#[test]
fn builtins_have_no_definition_in_the_file() {
    assert!(edges("print(len([]))\n").is_empty());
}

#[test]
fn skipping_name_resolution_keeps_the_facts_and_drops_the_edges() {
    let src = "import os\nx = os\n";
    let resolved = analysis(src, true);
    let skipped = analysis(src, false);
    assert_eq!(resolved.intra.len(), 1);
    assert!(skipped.intra.is_empty());
    assert_eq!(resolved.exports, skipped.exports);
    assert_eq!(resolved.imports, skipped.imports);
}

/// `(specifier, exported, imported)` of every named re-export, by position.
fn named_reexports(src: &str) -> Vec<(String, String, String)> {
    analysis(src, false)
        .reexports
        .into_iter()
        .filter_map(|reexport| {
            let named = reexport.named?;
            Some((reexport.specifier, named.exported, named.imported))
        })
        .collect()
}

fn reexport(specifier: &str, exported: &str, imported: &str) -> (String, String, String) {
    (specifier.to_string(), exported.to_string(), imported.to_string())
}

#[test]
fn dunder_all_and_explicit_aliases_name_the_reexports() {
    let src = "from .impl import helper, other\nfrom .impl import kept as kept\n__all__ = [\"helper\"]\n";
    let analysis = analysis(src, false);
    assert_eq!(
        analysis
            .reexports
            .iter()
            .map(|reexport| (reexport.specifier_start, reexport.named.clone().map(|named| named.exported)))
            .collect::<Vec<_>>(),
        [
            (at(src, ".impl", 0), Some("helper".to_string())),
            (at(src, ".impl", 1), Some("kept".to_string())),
        ]
    );
}

#[test]
fn every_form_of_dunder_all_lists_its_names() {
    let cases: &[(&str, &[&str])] = &[
        ("from m import a, b\n__all__ = [\"a\"]\n", &["a"]),
        ("from m import a, b\n__all__ = (\"a\", \"b\")\n", &["a", "b"]),
        ("from m import a, b\n__all__ = [\"a\"] + [\"b\"]\n", &["a", "b"]),
        ("from m import a, b\n__all__ = [\"a\"]\n__all__ += [\"b\"]\n", &["a", "b"]),
        ("from m import a, b\n__all__: list[str] = [\"b\"]\n", &["b"]),
        ("from m import a\ndef f():\n    __all__ = [\"a\"]\n", &[]),
        ("from m import a\n__all__ = [1]\n", &[]),
        ("from m import a\n", &[]),
    ];
    for (src, expected) in cases {
        let mut names: Vec<String> = named_reexports(src).into_iter().map(|row| row.1).collect();
        names.sort();
        assert_eq!(names, *expected, "re-exports of {src:?}");
    }
}

#[test]
fn a_named_reexport_carries_the_module_and_the_source_name() {
    let src = "from ..pkg import real as alias\n__all__ = [\"alias\"]\n";
    assert_eq!(named_reexports(src), [reexport("..pkg", "alias", "real")]);
}

#[test]
fn an_import_inside_a_function_is_never_a_reexport() {
    let src = "def f():\n    from m import a as a\n    return a\n__all__ = [\"a\"]\n";
    assert!(named_reexports(src).is_empty());
}
