//! Lua reference resolution through the EmmyLua analyzer (feature `code-intel-lua`).
//!
//! The analyzer parses the file, builds its declaration tree and answers, for each name use, the
//! declaration it binds: locals, upvalues, parameters and the globals the file defines itself. Only
//! bindings inside the file become edges, which keeps the facts a pure function of the file's bytes;
//! `require` rows and the file edges they produce come from the L1 outline and `module_lua.rs`.
//! A file the analyzer cannot take (not UTF-8, over the size cap, syntax errors, a panic inside the
//! analyzer) is reported to the caller, which answers with tree-sitter `locals` and records why.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use emmylua_code_analysis::{EmmyLuaAnalysis, LuaSemanticDeclId, SemanticDeclLevel};
use emmylua_parser::{LuaAstNode, LuaNameExpr, LuaSyntaxElement};

use crate::config::LuaResolver;
use crate::intel::model::{DegradedReason, FileResolvedRefs, ResolveEngine, ResolvedEdge};
use crate::lang::LangId;

/// Largest source handed to the analyzer; a bigger file (a bundled or generated one) is resolved by
/// tree-sitter `locals` at a fraction of the cost.
const MAX_LUA_BYTES: usize = 512 * 1024;

/// The absolute path the analyzer files each source under. The facts never depend on it: only
/// the file's own bytes are analyzed.
const VIRTUAL_PATH: &str = "/basemind/file.lua";

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Apply `[code_intel] lua_resolver` to this process. Call before a scan's resolve work starts.
pub fn configure(resolver: LuaResolver) {
    ENABLED.store(resolver == LuaResolver::Emmylua, Ordering::Relaxed);
}

/// Whether `[code_intel] lua_resolver` selects the analyzer.
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Mixed into the stamp of Lua files while the analyzer resolves them.
const EMMYLUA_STAMP_SALT: u32 = 0x85EB_CA6B;

/// The Lua stamp `stack_stamp` becomes under `resolver`, so facts from one engine never answer a
/// lookup for the other.
pub(crate) fn engine_stamp(stack_stamp: u32, resolver: LuaResolver) -> u32 {
    match resolver {
        LuaResolver::Emmylua => (stack_stamp ^ EMMYLUA_STAMP_SALT).max(1),
        LuaResolver::Locals => stack_stamp,
    }
}

/// The resolve cache stamp of the Lua engine in use, on top of `stack_stamp`.
pub(crate) fn stamp(stack_stamp: u32) -> u32 {
    let resolver = if enabled() {
        LuaResolver::Emmylua
    } else {
        LuaResolver::Locals
    };
    engine_stamp(stack_stamp, resolver)
}

/// The analyzer's facts for a Lua file: the in-file name-use to declaration edges.
pub(crate) fn resolve(lang: LangId, source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if source.len() > MAX_LUA_BYTES {
        return Err(DegradedReason::NodeCap);
    }
    let intra = catch_unwind(AssertUnwindSafe(|| intra_edges(text))).map_err(|_| DegradedReason::Error)??;
    let mut facts = FileResolvedRefs::new(lang);
    facts.intra = intra;
    facts.engine = Some(ResolveEngine::EmmyLua);
    Ok(facts)
}

fn intra_edges(text: &str) -> Result<Vec<ResolvedEdge>, DegradedReason> {
    let mut analysis = EmmyLuaAnalysis::new();
    let file_id = analysis
        .update_file_by_path(&PathBuf::from(VIRTUAL_PATH), Some(text.to_string()))
        .ok_or(DegradedReason::Error)?;
    let model = analysis
        .compilation
        .get_semantic_model(file_id)
        .ok_or(DegradedReason::Error)?;
    if model.get_file_parse_error().is_some_and(|errors| !errors.is_empty()) {
        return Err(DegradedReason::Error);
    }
    let decls = model.get_db().get_decl_index();
    let mut edges: Vec<ResolvedEdge> = model
        .get_root()
        .descendants::<LuaNameExpr>()
        .filter_map(|name| {
            let element = LuaSyntaxElement::Node(name.syntax().clone());
            let Some(LuaSemanticDeclId::LuaDecl(decl_id)) = model.find_decl(element, SemanticDeclLevel::default())
            else {
                return None;
            };
            if decl_id.file_id != file_id {
                return None;
            }
            let (use_range, def_range) = (name.get_range(), decls.get_decl(&decl_id)?.get_range());
            (use_range != def_range).then(|| ResolvedEdge {
                use_start: u32::from(use_range.start()),
                use_end: u32::from(use_range.end()),
                def_start: u32::from(def_range.start()),
                def_end: u32::from(def_range.end()),
            })
        })
        .collect();
    edges.sort_by_key(|edge| edge.use_start);
    Ok(edges)
}

#[cfg(test)]
#[path = "resolve_lua_tests.rs"]
mod tests;
