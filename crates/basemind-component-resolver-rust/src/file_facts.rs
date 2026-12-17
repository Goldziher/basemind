//! Per-file definition edges: for each identifier of a requested Rust file, where rust-analyzer says
//! it is defined, kept when that definition is in the same file (the wire's `intra` edges).
//!
//! A definition in another file is the cross-file stitch's to join, from the file's imports and the
//! module lookups the component also answers, so it is not an edge here. A file whose facts are not
//! these (an unreadable one, one that differs from the copy on disk the workspace was loaded from,
//! a lookup that ran out of time) is declined or failed whole, so the host never merges a half
//! answer.

use std::time::Instant;

use basemind_component_protocol::{FileOutcome, WireEngine, WireFileFacts, WireResolvedEdge};

use crate::COMPONENT;
use crate::analyzer::{Analyzer, DefinitionSpan, Loader};
use crate::idents::identifiers;
use crate::session::{Engine, Session};

impl<L: Loader> Session<L> {
    /// The definition edges of `source`, the content of the repository file `path`.
    ///
    /// `Declined` leaves the file to the host's built-in engine; `Failed` carries a reason in the
    /// wire's vocabulary (`timeout`, `non_utf8`, `memory`).
    pub fn resolve_file(&mut self, path: &str, source: &[u8], deadline: Instant) -> FileOutcome {
        if !path.ends_with(".rs") {
            return FileOutcome::Declined(format!("{path} is not a Rust file"));
        }
        let Ok(text) = std::str::from_utf8(source) else {
            return FileOutcome::Failed("non_utf8".to_owned());
        };
        self.ensure_engine();
        self.enforce_memory();
        let Some(root) = self.root.clone() else {
            return FileOutcome::Declined("the Configure payload named no root".to_owned());
        };
        // The engine reads the file from disk; offsets of a different copy would name other tokens.
        if std::fs::read(root.join(path)).ok().as_deref() != Some(source) {
            return FileOutcome::Declined(format!("{path} differs from the copy rust-analyzer loaded"));
        }
        let analyzer = match &mut self.engine {
            Engine::Ready(analyzer) => analyzer,
            Engine::Unavailable(reason) if reason.starts_with("memory:") => {
                return FileOutcome::Failed("memory".to_owned());
            }
            Engine::Unavailable(reason) => return FileOutcome::Declined(reason.clone()),
            Engine::Idle => return FileOutcome::Declined("the engine is not loaded".to_owned()),
        };
        match intra_edges(analyzer.as_mut(), path, text, deadline) {
            Some(intra) => FileOutcome::Facts(Box::new(WireFileFacts {
                language: "rust".to_owned(),
                precise: true,
                dialect: String::new(),
                supersedes: Some(WireEngine::Stackgraph),
                engine_tag: Some(format!("{COMPONENT}@{}", env!("CARGO_PKG_VERSION"))),
                degraded: None,
                intra,
                imports: Vec::new(),
                exports: Vec::new(),
                reexports: Vec::new(),
            })),
            None => FileOutcome::Failed("timeout".to_owned()),
        }
    }
}

/// The edges from each identifier use to its same-file definition, or `None` when `deadline` passed
/// before every identifier was asked about.
fn intra_edges(
    analyzer: &mut dyn Analyzer,
    path: &str,
    text: &str,
    deadline: Instant,
) -> Option<Vec<WireResolvedEdge>> {
    let mut edges = Vec::new();
    for range in identifiers(text) {
        if Instant::now() >= deadline {
            return None;
        }
        let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end)) else {
            continue;
        };
        match analyzer.definition_span(path, range.start) {
            Ok(Some(DefinitionSpan {
                file,
                start: def_start,
                end: def_end,
            })) if file == path && def_start != start => edges.push(WireResolvedEdge {
                use_start: start,
                use_end: end,
                def_start,
                def_end,
            }),
            Ok(_) => {}
            Err(error) => eprintln!("resolver-rust: resolving a name in {path}: {error}"),
        }
    }
    Some(edges)
}

#[cfg(test)]
#[path = "file_facts_tests.rs"]
mod tests;
