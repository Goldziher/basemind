//! Bash and POSIX shell function definitions and the commands a file leaves unbound, read from the
//! parse tree.
//!
//! The stack-graph rules (`tsg/bash.tsg`) bind a command word to a function defined in the same
//! file. A command with no such function may be a function of a script the file sources, so the file
//! records both sides of the join over its `source` closure
//! ([`crate::intel::module_shell::source_join`]):
//!
//! - **Exports**: every function definition, named by the function, anchored on the name word the
//!   rules define.
//! - **Unbound commands**: the command words no in-file edge uses. A file that sources nothing has no
//!   other function to bind to, so it records none: the command words of a large script are then not
//!   spent against the per-file bound.

use std::sync::LazyLock;

use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor};

use super::unbound::record_unbound;
use crate::intel::model::{ExportEdge, FileResolvedRefs, UnboundRef};

const FUNCTION_QUERY: &str = "(function_definition name: (word) @export)";

const COMMAND_QUERY: &str = "(command name: (command_name (word) @command))";

/// The commands that read another script into the shell.
const SOURCE_COMMANDS: [&str; 2] = ["source", "."];

static QUERIES: LazyLock<Option<(Query, Query)>> = LazyLock::new(|| {
    let language = crate::lang::language("bash").ok()?;
    let compile = |source: &str| match Query::new(&language, source) {
        Ok(query) => Some(query),
        Err(error) => {
            tracing::debug!(%error, "stackgraph: bash query failed to compile");
            None
        }
    };
    Some((compile(FUNCTION_QUERY)?, compile(COMMAND_QUERY)?))
});

/// Fill `out.exports` and `out.unbound` from the parse tree of a shell script. `out.intra` must
/// already hold the file's in-file edges, which decide what is unbound.
pub(super) fn populate(source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    let Some((functions, commands)) = QUERIES.as_ref() else {
        return;
    };
    out.exports.extend(
        words(functions, "export", source, root)
            .into_iter()
            .map(|(name, start, _)| ExportEdge {
                name: name.to_string(),
                name_start: start,
            }),
    );
    let commands = words(commands, "command", source, root);
    if !commands.iter().any(|(name, _, _)| SOURCE_COMMANDS.contains(name)) {
        return;
    }
    let candidates = commands
        .into_iter()
        .filter(|(name, _, _)| !SOURCE_COMMANDS.contains(name) && *name != ":" && !name.contains('/'))
        .map(|(name, start, end)| UnboundRef {
            path: vec![name.to_string()],
            start,
            end,
        });
    record_unbound(candidates, out);
}

/// The text and span of every node `query` captures as `capture`, in source order.
fn words<'s>(query: &Query, capture: &str, source: &'s [u8], root: Node<'_>) -> Vec<(&'s str, u32, u32)> {
    let Some(index) = query.capture_index_for_name(capture) else {
        return Vec::new();
    };
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source);
    let mut found = Vec::new();
    while let Some(next) = matches.next() {
        for node in next.captures().iter().filter(|c| c.index == index).map(|c| c.node) {
            if let Ok(text) = node.utf8_text(source) {
                found.push((text, node.start_byte() as u32, node.end_byte() as u32));
            }
        }
    }
    found
}
