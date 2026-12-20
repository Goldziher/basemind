//! The per-file facts a cross-file join needs beyond the stack graph: the declarations a file
//! exports under a qualified name and the references it left unbound.
//!
//! The stack-graph pass binds a reference to a definition of the same file. A reference with no
//! such definition is recorded as an [`UnboundRef`] (a qualified name path and the span of its last
//! segment), and a declaration as an [`ExportEdge`] named by the same `.`-joined path, so a join over
//! several files (the module directory of Terraform, the package of Go, the `source` closure of Bash) binds
//! the one to the other without reading either file again. Each language contributes a reader of its
//! parse tree; a language with none records nothing.
//!
//! A file records at most [`MAX_UNBOUND_PER_FILE`] unbound references. A file past the bound keeps
//! the first ones in source order and is marked [`DegradedReason::NodeCap`], so an answer says the
//! file's unbound references are incomplete instead of presenting a prefix as the whole.

use ahash::AHashSet;

use super::{go, hcl};
use crate::intel::model::{DegradedReason, FileResolvedRefs, UnboundRef};
use crate::lang::LangId;

/// Most unbound references one file records.
pub(crate) const MAX_UNBOUND_PER_FILE: usize = 2_048;

/// Fill `out.exports` and `out.unbound` for `lang` from the parse tree the stack graph was built
/// from. `out.intra` must already hold the file's in-file edges, which decide what is unbound.
pub(super) fn populate(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    match lang {
        "hcl" | "terraform" => {
            out.exports.extend(hcl::exports(source, root));
            let candidates = hcl::references(source, root).into_iter().map(|reference| UnboundRef {
                path: reference.path,
                start: reference.start,
                end: reference.end,
            });
            record_unbound(candidates, out);
        }
        "go" => {
            go::facts(source, root, out);
            let candidates = go::references(source, root, out);
            record_unbound(candidates.into_iter(), out);
        }
        "csharp" => crate::intel::import_use_facts::populate_csharp(source, root, out),
        "rust" => {
            super::rust::facts(source, root, out);
            crate::intel::import_use_facts::record_unbound_uses("rust", source, root, out);
        }
        "kotlin" => crate::intel::import_use_wildcards::populate_kotlin(source, root, out),
        "starlark" => super::starlark::populate(source, root, out),
        "bash" => super::bash::populate(source, root, out),
        _ => {}
    }
}

/// Keep the `candidates` no in-file edge uses, up to the per-file bound.
pub(super) fn record_unbound(candidates: impl Iterator<Item = UnboundRef>, out: &mut FileResolvedRefs) {
    let bound: AHashSet<u32> = out.intra.iter().map(|edge| edge.use_start).collect();
    for candidate in candidates.filter(|candidate| !bound.contains(&candidate.start)) {
        if out.unbound.len() >= MAX_UNBOUND_PER_FILE {
            out.degraded_reason = Some(DegradedReason::NodeCap);
            return;
        }
        out.unbound.push(candidate);
    }
}
