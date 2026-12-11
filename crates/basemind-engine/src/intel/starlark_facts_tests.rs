use std::path::Path;

use super::*;

/// The byte offset of the `nth` (0-based) occurrence of `needle` in `src`.
fn at(src: &str, needle: &str, nth: usize) -> u32 {
    src.match_indices(needle)
        .nth(nth)
        .unwrap_or_else(|| panic!("{needle:?} occurs fewer than {} times", nth + 1))
        .0 as u32
}

/// The edge from the `use_nth` occurrence of `name` to its `def_nth` occurrence.
fn edge(src: &str, name: &str, use_nth: usize, def_nth: usize) -> ResolvedEdge {
    let len = name.len() as u32;
    let (use_start, def_start) = (at(src, name, use_nth), at(src, name, def_nth));
    ResolvedEdge {
        use_start,
        use_end: use_start + len,
        def_start,
        def_end: def_start + len,
    }
}

fn facts(src: &str) -> FileResolvedRefs {
    resolve(src.as_bytes()).expect("the source parses")
}

#[test]
fn aliased_load_binds_the_alias_and_the_symbol_string() {
    let src = "load(\"//tools:defs.bzl\", \"macro\", renamed = \"other\")\nmacro(name = \"a\")\nrenamed()\nother()\n";
    let refs = facts(src);

    assert_eq!(
        refs.intra,
        vec![edge(src, "macro", 1, 0), edge(src, "renamed", 1, 0)],
        "`other` is the symbol loaded under `renamed`, so it binds nothing here"
    );
    assert_eq!(
        refs.imports,
        vec![
            ImportEdge {
                local: "macro".into(),
                specifier: "//tools:defs.bzl".into(),
                imported: Some("macro".into()),
                is_type: false,
                local_start: at(src, "macro", 0),
                module_only: false,
            },
            ImportEdge {
                local: "renamed".into(),
                specifier: "//tools:defs.bzl".into(),
                imported: Some("other".into()),
                is_type: false,
                local_start: at(src, "renamed", 0),
                module_only: false,
            },
        ]
    );
    assert_eq!(refs.engine, Some(ResolveEngine::Starlark));
    assert_eq!(refs.language, "starlark");
}

#[test]
fn a_parameter_and_a_local_shadow_the_module_name() {
    let src = "glob = 1\ndef f(glob):\n    return glob\ndef g():\n    return glob\ndef h():\n    glob = 2\n    return glob\ncopy = glob\n";
    assert_eq!(
        facts(src).intra,
        vec![
            edge(src, "glob", 2, 1),
            edge(src, "glob", 3, 0),
            edge(src, "glob", 5, 4),
            edge(src, "glob", 6, 0),
        ]
    );
}

#[test]
fn a_use_before_the_local_assignment_is_still_the_local() {
    let src = "total = 0\ndef f():\n    seen = total\n    total = 1\n    return seen\n";
    assert_eq!(
        facts(src).intra,
        vec![edge(src, "total", 1, 2), edge(src, "seen", 1, 0)],
        "Starlark scopes are static: `total` is local to `f` throughout"
    );
}

#[test]
fn comprehension_variables_do_not_leak() {
    let src = "values = [1, 2]\ndoubled = [elem * 2 for elem in values if elem]\nleak = elem\n";
    assert_eq!(
        facts(src).intra,
        vec![
            edge(src, "elem", 0, 1),
            edge(src, "values", 1, 0),
            edge(src, "elem", 2, 1),
        ],
        "the trailing `elem` is bound by nothing"
    );
}

#[test]
fn the_first_iterable_is_evaluated_outside_the_comprehension() {
    let src = "item = [1]\nout = [item for item in item]\n";
    assert_eq!(
        facts(src).intra,
        vec![edge(src, "item", 1, 2), edge(src, "item", 3, 0)],
        "the iterable `item` is the module's; the element `item` is the loop variable"
    );
}

#[test]
fn a_macro_binds_its_parameters_and_later_module_functions() {
    let src = "def make_lib(lib_name):\n    native.cc_library(name = lib_name)\n    wrap(lib_name)\n\ndef wrap(wrapped):\n    pass\n";
    assert_eq!(
        facts(src).intra,
        vec![
            edge(src, "lib_name", 1, 0),
            edge(src, "wrap", 0, 1),
            edge(src, "lib_name", 2, 0),
        ],
        "`native` and the keyword `name` bind nothing"
    );
}

#[test]
fn a_lambda_binds_its_parameters_and_sees_the_module() {
    let src = "base = 1\nadd = lambda arg: arg + base\n";
    assert_eq!(
        facts(src).intra,
        vec![edge(src, "arg", 1, 0), edge(src, "base", 1, 0)]
    );
}

#[test]
fn exports_are_public_module_bindings_and_not_loaded_names() {
    let src = "load(\"//a:b.bzl\", \"loaded\")\npublic_one = 1\n_hidden = 2\ndef public_fn(): pass\ndef _private_fn(): pass\n(first, _second) = (1, 2)\nfor loop_var in [1]:\n    pass\ndef inner():\n    not_exported = 1\n";
    let refs = facts(src);
    let exports: Vec<(&str, u32)> = refs
        .exports
        .iter()
        .map(|export| (export.name.as_str(), export.name_start))
        .collect();
    assert_eq!(
        exports,
        vec![
            ("public_one", at(src, "public_one", 0)),
            ("public_fn", at(src, "public_fn", 0)),
            ("first", at(src, "first", 0)),
            ("loop_var", at(src, "loop_var", 0)),
            ("inner", at(src, "inner", 0)),
        ]
    );
}

#[test]
fn an_exported_name_is_its_first_binding() {
    let src = "value = 1\nvalue = 2\n";
    let refs = facts(src);
    assert_eq!(
        refs.exports,
        vec![ExportEdge {
            name: "value".into(),
            name_start: 0
        }]
    );
}

#[test]
fn a_file_the_parser_rejects_degrades_with_an_error() {
    assert_eq!(resolve(b"def (\n").unwrap_err(), DegradedReason::Error);
}

#[test]
fn bytes_that_are_not_utf8_degrade_as_non_utf8() {
    assert_eq!(resolve(b"x = 1\n\xff\xfe\n").unwrap_err(), DegradedReason::NonUtf8);
}

#[test]
fn nesting_beyond_the_cap_degrades_as_node_cap() {
    let deep = format!("x = {}1{}\n", "[".repeat(MAX_DEPTH + 8), "]".repeat(MAX_DEPTH + 8));
    let outcome = resolve(deep.as_bytes());
    assert!(
        matches!(outcome, Err(DegradedReason::NodeCap | DegradedReason::Error)),
        "a deeply nested file degrades instead of overflowing the stack: {outcome:?}"
    );
}

#[test]
fn the_dispatcher_resolves_a_starlark_file_with_this_engine_and_degrades_a_broken_one() {
    let good = crate::intel::resolve::resolve_file("starlark", Path::new("BUILD"), b"x = 1\ny = x\n", true);
    assert_eq!(good.engine, Some(ResolveEngine::Starlark));
    assert_eq!(good.degraded_reason, None);

    let broken = crate::intel::resolve::resolve_file("starlark", Path::new("BUILD"), b"def (\n", true);
    assert_eq!(broken.degraded_reason, Some(DegradedReason::Error));
    assert_ne!(broken.engine, Some(ResolveEngine::Starlark));
}

#[test]
fn the_engine_stamp_differs_from_the_ruleset_stamp_and_is_never_zero() {
    assert_ne!(engine_stamp(7), 7);
    assert_ne!(engine_stamp(ENGINE_STAMP), 0);
}

#[test]
fn a_colon_label_binds_to_the_target_of_that_name_in_the_file() {
    let src = "cc_library(name = \"core\", srcs = [\"a.cc\"])\ncc_test(name = \"t\", deps = [\":core\", \":missing\"] + [\"//pkg:core\"], data = \":core\")\n";
    let target = at(src, "core", 0);
    // `:core` also occurs inside `//pkg:core`, the second occurrence.
    let label = |nth: usize| {
        let start = at(src, ":core", nth);
        ResolvedEdge {
            use_start: start,
            use_end: start + 5,
            def_start: target,
            def_end: target + 4,
        }
    };
    assert_eq!(
        facts(src).intra,
        vec![label(0), label(2)],
        "`:missing` names no target and `//pkg:core` names another package"
    );
}

#[test]
fn a_target_name_never_binds_a_variable_and_a_variable_never_binds_a_label() {
    let src = "core = 1\ncc_test(name = \"t\", deps = [core, \":core\"])\n";
    assert_eq!(
        facts(src).intra,
        vec![edge(src, "core", 1, 0)],
        "the `core` variable binds; `\":core\"` has no target"
    );
}
