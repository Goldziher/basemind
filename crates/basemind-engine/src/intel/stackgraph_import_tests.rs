//! The import edges the per-language import queries extract, one case per import form.

use super::*;
use crate::intel::model::ImportEdge;

fn imports_of(lang: LangId, src: &str) -> Option<Vec<ImportEdge>> {
    let _ = crate::lang::ensure_grammars();
    if crate::lang::language(lang).is_err() {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            &format!("the {lang} grammar is unavailable"),
        );
        return None;
    }
    let mut out = FileResolvedRefs::new(lang);
    populate_imports_exports(lang, src.as_bytes(), &mut out);
    let mut imports = out.imports;
    imports.sort_by_key(|import| import.local_start);
    Some(imports)
}

fn edge(local: &str, specifier: &str, imported: Option<&str>, local_start: u32) -> ImportEdge {
    ImportEdge {
        local: local.to_string(),
        specifier: specifier.to_string(),
        imported: imported.map(str::to_string),
        is_type: false,
        local_start,
        module_only: false,
    }
}

#[test]
fn python_import_forms_extract_one_edge_per_bound_name() {
    let cases: &[(&str, Vec<ImportEdge>)] = &[
        ("import os\n", vec![edge("os", "os", None, 7)]),
        ("import os.path\n", vec![edge("os", "os.path", None, 7)]),
        ("import a.b.c as n\n", vec![edge("n", "a.b.c", None, 16)]),
        (
            "import a, b.c as d\n",
            vec![edge("a", "a", None, 7), edge("d", "b.c", None, 17)],
        ),
        ("from m import f\n", vec![edge("f", "m", Some("f"), 14)]),
        ("from m import x as y\n", vec![edge("y", "m", Some("x"), 19)]),
        (
            "from m import f, x as y\n",
            vec![edge("f", "m", Some("f"), 14), edge("y", "m", Some("x"), 22)],
        ),
        ("from . import views\n", vec![edge("views", ".", Some("views"), 14)]),
        (
            "from .impl import helper as helper\n",
            vec![edge("helper", ".impl", Some("helper"), 28)],
        ),
        ("from ..pkg.mod import g\n", vec![edge("g", "..pkg.mod", Some("g"), 22)]),
        ("from m import *\n", vec![]),
    ];
    for (src, expected) in cases {
        let Some(imports) = imports_of("python", src) else {
            return;
        };
        assert_eq!(&imports, expected, "imports of {src:?}");
    }
}

#[test]
fn java_import_binds_the_simple_type_name() {
    let Some(imports) = imports_of("java", "import a.b.Foo;\nclass C {}\n") else {
        return;
    };
    assert_eq!(imports, vec![edge("Foo", "a.b.Foo", Some("Foo"), 11)]);
}

#[test]
fn java_static_imports_name_the_member_or_the_class() {
    let cases: &[(&str, Vec<ImportEdge>)] = &[
        (
            "import static a.b.C.m;\nclass K {}\n",
            vec![edge("m", "a.b.C.m", Some("m"), 20)],
        ),
        (
            "import static a.b.C.*;\nclass K {}\n",
            vec![edge("C", "a.b.C", Some("C"), 18)],
        ),
    ];
    for (src, expected) in cases {
        let Some(imports) = imports_of("java", src) else {
            return;
        };
        assert_eq!(&imports, expected, "imports of {src:?}");
    }
}

#[test]
fn cpp_quoted_includes_are_module_only_imports_and_system_includes_are_not_imports() {
    let src = "#include \"a.hpp\"\n#include <vector>\n#include \"dir/b.hpp\"\n";
    let Some(imports) = imports_of("cpp", src) else {
        return;
    };
    let module_only = |specifier: &str, local_start: u32| ImportEdge {
        module_only: true,
        ..edge("", specifier, None, local_start)
    };
    assert_eq!(imports, vec![module_only("a.hpp", 10), module_only("dir/b.hpp", 45)]);
}

#[test]
fn c_quoted_includes_are_module_only_imports_and_system_includes_are_not_imports() {
    let src = "#include \"a.h\"\n#include <stdio.h>\n#include \"dir/b.h\"\n";
    let Some(imports) = imports_of("c", src) else {
        return;
    };
    let module_only = |specifier: &str, local_start: u32| ImportEdge {
        module_only: true,
        ..edge("", specifier, None, local_start)
    };
    assert_eq!(imports, vec![module_only("a.h", 10), module_only("dir/b.h", 44)]);
}

#[test]
fn kotlin_imports_bind_the_last_segment_or_the_alias_and_a_wildcard_records_a_module_only_edge() {
    let src = "import a.b.Foo\nimport a.b.c.Bar as Baz\nimport a.b.*\nclass C\n";
    let Some(imports) = imports_of("kotlin", src) else {
        return;
    };
    assert_eq!(
        imports,
        vec![
            edge("Foo", "a.b.Foo", Some("Foo"), 11),
            edge("Baz", "a.b.c.Bar", Some("Bar"), 35),
            ImportEdge {
                module_only: true,
                ..edge("", "a.b", None, 39)
            }
        ]
    );
}

#[test]
fn csharp_using_aliases_bind_the_alias_and_a_namespace_using_records_a_module_only_edge() {
    let src = "using System;\nusing Foo = A.B.Bar;\nusing Baz = Qux;\nusing static A.B.Bar;\nclass C {}\n";
    let Some(imports) = imports_of("csharp", src) else {
        return;
    };
    assert_eq!(
        imports,
        vec![
            ImportEdge {
                module_only: true,
                ..edge("", "System", None, 0)
            },
            edge("Foo", "A.B.Bar", Some("Bar"), 20),
            edge("Baz", "Qux", Some("Qux"), 41)
        ]
    );
}
