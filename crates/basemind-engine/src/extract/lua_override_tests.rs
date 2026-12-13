//! The Lua override (`src/queries/lua.scm`) replaces the adapted TSLP `tags.scm` fallback for every
//! section: it keeps the fallback's declarations and calls and adds `require` imports.

use super::{Call, FileMapL1, SymbolKind};

const LUA: &str = include_str!("../../../../tests/fixtures/lua/shapes.lua");

fn outline() -> FileMapL1 {
    super::l1::extract_l1("lua", LUA.as_bytes()).expect("the fixture outlines")
}

fn calls() -> Vec<Call> {
    super::l2::extract_l2("lua", LUA.as_bytes())
        .expect("the fixture's calls extract")
        .calls
}

#[test]
fn outline_lists_functions_methods_and_assigned_functions() {
    let l1 = outline();
    let mut got: Vec<_> = l1.symbols.iter().map(|s| (s.name.as_str(), s.kind)).collect();
    got.sort_by_key(|(name, _)| *name);
    assert_eq!(
        got,
        [
            ("area", SymbolKind::Function),
            ("double", SymbolKind::Function),
            ("helper", SymbolKind::Function),
            ("inline", SymbolKind::Function),
            ("scaled", SymbolKind::Method),
        ],
        "{:?}",
        l1.symbols
    );
}

#[test]
fn require_calls_with_a_literal_are_imports_and_a_computed_name_is_not() {
    let l1 = outline();
    let modules: Vec<_> = l1.imports.iter().map(|import| import.module.as_deref()).collect();
    assert_eq!(
        modules,
        [Some("cjson"), Some("geometry.shapes"), Some("geometry.util")],
        "{:?}",
        l1.imports
    );
}

#[test]
fn calls_name_the_callee() {
    let calls = calls();
    let callees: Vec<_> = calls.iter().map(|call| call.callee.as_str()).collect();
    assert_eq!(
        callees.iter().filter(|callee| **callee == "helper").count(),
        1,
        "{callees:?}"
    );
    assert_eq!(
        callees.iter().filter(|callee| **callee == "require").count(),
        4,
        "{callees:?}"
    );
}
