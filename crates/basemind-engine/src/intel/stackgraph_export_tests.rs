//! The export edges the per-language export queries extract.

use super::*;

fn export_names(lang: LangId, src: &str) -> Option<Vec<String>> {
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
    let mut names: Vec<String> = out.exports.into_iter().map(|export| export.name).collect();
    names.sort();
    Some(names)
}

#[test]
fn python_module_level_definitions_and_assignments_are_exports() {
    let src = "def f():\n    pass\n\n\nclass C:\n    pass\n\n\n@deco\ndef g():\n    pass\n\n\nVALUE = 1\n";
    let Some(names) = export_names("python", src) else {
        return;
    };
    assert_eq!(names, ["C", "VALUE", "f", "g"]);
}

#[test]
fn python_assignments_inside_a_function_are_not_exports() {
    let Some(names) = export_names("python", "def f():\n    local = 1\n") else {
        return;
    };
    assert_eq!(names, ["f"]);
}

#[test]
fn csharp_top_level_types_are_exports_with_or_without_a_namespace() {
    let cases: &[(&str, &[&str])] = &[
        (
            "namespace A.B { class C {} interface I {} enum E {} struct S {} record R(int X); }\n",
            &["C", "E", "I", "R", "S"],
        ),
        ("namespace A;\nclass C { class Inner {} }\n", &["C"]),
        ("class Global {}\n", &["Global"]),
        ("namespace A { class C { void M() {} } }\n", &["C"]),
    ];
    for (src, expected) in cases {
        let Some(names) = export_names("csharp", src) else {
            return;
        };
        assert_eq!(&names, expected, "exports of {src:?}");
    }
}

#[test]
fn java_top_level_types_are_exports_and_members_are_not() {
    let Some(names) = export_names(
        "java",
        "package a;\nclass C { class Inner {} void m() {} }\ninterface I {}\n",
    ) else {
        return;
    };
    assert_eq!(names, ["C", "I"]);
}

#[test]
fn c_file_scope_names_without_static_are_exports() {
    let src = "static int hidden(void) { return 1; }\nstatic inline int inlined(void) { return 1; }\n\
int shown(void) { return 2; }\nint *pointer(void) { return 0; }\nint prototype(int);\n\
static int local_state = 1;\nint global_state = 3;\nint table[3];\nint *cursor;\nstatic int *own;\n\
typedef int count_t;\n#define LIMIT 1\n#define TWICE(x) ((x) + (x))\n\
int nested(void) { int inside = 1; return inside; }\n";
    let Some(names) = export_names("c", src) else {
        return;
    };
    assert_eq!(
        names,
        [
            "LIMIT",
            "TWICE",
            "count_t",
            "cursor",
            "global_state",
            "nested",
            "pointer",
            "prototype",
            "shown",
            "table"
        ]
    );
}

#[test]
fn cpp_file_scope_names_without_static_are_exports_and_namespace_members_are_not() {
    let src = "namespace util { int hidden = 1; }\nclass Widget { int member; };\nstruct Point { int x; };\n\
enum Color { Red };\nusing Id = int;\ntemplate <typename T> class Box { };\n\
template <typename T> T twice(T value) { return value; }\n\
template <typename T> static T hidden_twice(T value) { return value; }\nstatic int internal() { return 1; }\n\
int shown() { return 2; }\nint prototype(int);\nclass Forward;\n";
    let Some(names) = export_names("cpp", src) else {
        return;
    };
    assert_eq!(
        names,
        [
            "Box",
            "Color",
            "Id",
            "Point",
            "Widget",
            "prototype",
            "shown",
            "twice",
            "util"
        ]
    );
}

#[test]
fn kotlin_top_level_names_without_private_are_exports() {
    let src = "package demo\nprivate fun hidden() {}\nfun shown() {}\nclass Shown\nprivate class Hidden\n\
object Single\ntypealias Names = List<String>\nconst val LIMIT = 1\nprivate val secret = 2\n\
internal fun internalOne() {}\nfun Receiver.extension() {}\nclass Outer { fun member() {} }\n";
    let Some(names) = export_names("kotlin", src) else {
        return;
    };
    assert_eq!(
        names,
        [
            "LIMIT",
            "Names",
            "Outer",
            "Shown",
            "Single",
            "extension",
            "internalOne",
            "shown"
        ]
    );
}
