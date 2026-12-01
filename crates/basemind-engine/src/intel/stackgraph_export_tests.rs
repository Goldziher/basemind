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
