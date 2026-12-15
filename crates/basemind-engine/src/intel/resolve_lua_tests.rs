//! Tests of Lua reference resolution through the EmmyLua analyzer: exact edges for each binding kind,
//! and the fallback to tree-sitter `locals` when the analyzer cannot take the file.

use std::path::Path;
use std::sync::Mutex;

use super::*;
use crate::intel::resolve::resolve_file;

/// The byte offset of `marker`'s first occurrence in `source`, plus `into` bytes.
fn at(source: &str, marker: &str, into: usize) -> u32 {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("`{marker}` is in the source"));
    u32::try_from(start + into).expect("offset fits u32")
}

/// Serializes the tests that change the process-wide Lua engine choice.
static ENGINE_CHOICE: Mutex<()> = Mutex::new(());

fn edge(use_at: u32, def_at: u32, len: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start: use_at,
        use_end: use_at + len,
        def_start: def_at,
        def_end: def_at + len,
    }
}

fn facts(source: &str) -> FileResolvedRefs {
    resolve("lua", source.as_bytes()).expect("the analyzer takes the source")
}

#[test]
fn a_local_use_binds_to_its_declaration() {
    let src = "local limit = 10\nreturn limit + 1\n";
    let refs = facts(src);
    assert_eq!(
        refs.intra,
        [edge(at(src, "return limit", 7), at(src, "local limit", 6), 5)]
    );
    assert_eq!(refs.engine, Some(ResolveEngine::EmmyLua));
    assert_eq!(refs.degraded_reason, None);
}

#[test]
fn an_inner_local_shadows_the_outer_one() {
    let src = "local limit = 10\nlocal function f()\n  local limit = 0\n  return limit\nend\nreturn limit\n";
    assert_eq!(
        facts(src).intra,
        [
            edge(at(src, "return limit\nend", 7), at(src, "local limit = 0", 6), 5),
            edge(at(src, "end\nreturn limit", 11), at(src, "local limit = 10", 6), 5),
        ]
    );
}

#[test]
fn an_upvalue_read_binds_to_the_enclosing_local() {
    let src = "local count = 0\nlocal function read()\n  return count\nend\n";
    assert_eq!(
        facts(src).intra,
        [edge(at(src, "return count", 7), at(src, "local count", 6), 5)]
    );
}

#[test]
fn a_parameter_use_binds_to_the_parameter() {
    let src = "local function double(x)\n  return x * 2\nend\n";
    assert_eq!(
        facts(src).intra,
        [edge(at(src, "return x", 7), at(src, "double(x", 7), 1)]
    );
}

#[test]
fn a_global_defined_in_the_file_binds_to_its_definition() {
    let src = "function helper()\nend\nhelper()\n";
    assert_eq!(
        facts(src).intra,
        [edge(at(src, "end\nhelper", 4), at(src, "function helper", 9), 6)]
    );
}

#[test]
fn a_global_the_file_does_not_define_yields_no_edge() {
    let refs = facts("print(missing)\n");
    assert_eq!((refs.intra, refs.engine), (Vec::new(), Some(ResolveEngine::EmmyLua)));
}

#[test]
fn a_syntax_error_degrades_instead_of_resolving() {
    assert_eq!(resolve("lua", b"local = \n").unwrap_err(), DegradedReason::Error);
}

#[test]
fn a_non_utf8_file_degrades_with_its_reason() {
    assert_eq!(resolve("lua", b"x = 1\n\xff\n").unwrap_err(), DegradedReason::NonUtf8);
}

#[test]
fn an_oversized_file_degrades_with_the_node_cap() {
    let big = "x = 1\n".repeat(MAX_LUA_BYTES / 6 + 1);
    assert_eq!(resolve("lua", big.as_bytes()).unwrap_err(), DegradedReason::NodeCap);
}

#[test]
fn the_dispatcher_records_why_a_lua_file_fell_back() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs = resolve_file("lua", Path::new("bad.lua"), b"x = 1\n\xff\n", true);
    assert_eq!(refs.degraded_reason, Some(DegradedReason::NonUtf8));
    assert_ne!(refs.engine, Some(ResolveEngine::EmmyLua));
}

#[test]
fn the_dispatcher_answers_a_lua_file_with_the_analyzer() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs = resolve_file("lua", Path::new("a.lua"), b"local a = 1\nreturn a\n", true);
    assert_eq!(refs.engine, Some(ResolveEngine::EmmyLua));
}

#[test]
fn precise_resolution_off_keeps_a_lua_file_off_the_analyzer() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs = resolve_file("lua", Path::new("a.lua"), b"local a = 1\nreturn a\n", false);
    assert_ne!(refs.engine, Some(ResolveEngine::EmmyLua));
}

#[test]
fn configuring_locals_skips_the_analyzer_and_configuring_emmylua_restores_it() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let source = b"local a = 1\nreturn a\n";
    configure(LuaResolver::Locals);
    let locals = resolve_file("lua", Path::new("a.lua"), source, true);
    let enabled_under_locals = enabled();
    configure(LuaResolver::Emmylua);
    let analyzer = resolve_file("lua", Path::new("a.lua"), source, true);
    assert!(!enabled_under_locals);
    assert_ne!(locals.engine, Some(ResolveEngine::EmmyLua));
    assert_eq!(analyzer.engine, Some(ResolveEngine::EmmyLua));
}

#[test]
fn the_lua_stamp_differs_per_engine_and_follows_the_configured_one() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(engine_stamp(0, LuaResolver::Locals), 0);
    assert_ne!(engine_stamp(0, LuaResolver::Emmylua), 0);
    assert_ne!(
        engine_stamp(7, LuaResolver::Emmylua),
        engine_stamp(7, LuaResolver::Locals)
    );
    configure(LuaResolver::Locals);
    let locals = (stamp(7), crate::intel::resolve_cache::ruleset_stamp("lua"));
    configure(LuaResolver::Emmylua);
    let analyzer = (stamp(7), crate::intel::resolve_cache::ruleset_stamp("lua"));
    assert_ne!(locals.0, analyzer.0);
    assert_ne!(locals.1, analyzer.1);
}
