//! Parse failures of the stack-graph build: where the first syntax error is, and the retry that
//! lets a C# file with conditional compilation build.
//!
//! The vendored tree-sitter C# grammar fails on `#if` / `#endif` lines that stand where it does not
//! expect a directive (a switch section, a type-parameter list, a base list), and the stack-graph
//! build refuses a tree with any error node. A file that failed that way is parsed once more with
//! its conditional directives and the branches after the first neutralised, which keeps every byte
//! offset and line break, so the facts of the retry point at the real source.

use crate::intel::model::{DegradedReason, ResolvedEdge};
use crate::lang::LangId;

use super::{LangEngine, StackgraphFailure, resolve_intra};

/// Where the first tree-sitter `ERROR` or `MISSING` node of `source` starts, as `line:column
/// (kind)` with 1-based numbers, or `None` when it parses cleanly. Runs only on the failure path.
pub(super) fn first_syntax_error(lang: LangId, source: &[u8]) -> Option<String> {
    use crate::lang::{ParseOutcome, parse_with_default_timeout, with_parser};

    let Ok(ParseOutcome::Ok(tree)) = with_parser(lang, |p| parse_with_default_timeout(p, source)) else {
        return None;
    };
    let root = tree.root_node();
    if !root.has_error() {
        return None;
    }
    let mut node = root;
    loop {
        if node.is_error() || node.is_missing() {
            let at = node.start_position();
            let kind = if node.is_missing() { "missing" } else { "error" };
            return Some(format!("{}:{} ({kind} {})", at.row + 1, at.column + 1, node.kind()));
        }
        let mut cursor = node.walk();
        let next = node.children(&mut cursor).find(tree_sitter::Node::has_error)?;
        node = next;
    }
}

/// [`resolve_intra`], retried once on a neutralised copy of the source when a C# file failed
/// because it does not parse cleanly. The first failure is the one reported when the retry fails too.
pub(super) fn resolve_intra_retrying(
    engine: &LangEngine,
    lang: LangId,
    src: &str,
) -> Result<(Vec<ResolvedEdge>, tree_sitter::Tree), StackgraphFailure> {
    let failure = match resolve_intra(engine, lang, src) {
        Err(failure) if lang == "csharp" && is_parse_failure(&failure) => failure,
        other => return other,
    };
    let Some(neutral) = neutralize_conditionals(src) else {
        return Err(failure);
    };
    resolve_intra(engine, lang, &neutral).map_err(|retry| failure_to_report(failure, retry))
}

/// The failure to report when the retry on the neutralised source failed too: the retry's when it
/// parsed and gave up on a budget or an engine error, since the file then does parse and the first
/// failure's syntax error is not why it degrades; the first failure's when the retry fails to parse.
fn failure_to_report(first: StackgraphFailure, retry: StackgraphFailure) -> StackgraphFailure {
    if is_parse_failure(&retry) { first } else { retry }
}

fn is_parse_failure(failure: &StackgraphFailure) -> bool {
    failure.reason == DegradedReason::Error && failure.detail.contains("Error parsing source")
}

enum Directive {
    If,
    OtherBranch,
    EndIf,
}

fn directive(line: &str) -> Option<Directive> {
    let rest = line.trim_start().strip_prefix('#')?.trim_start();
    match rest.split(|c: char| !c.is_ascii_alphabetic()).next()? {
        "if" => Some(Directive::If),
        "elif" | "else" => Some(Directive::OtherBranch),
        "endif" => Some(Directive::EndIf),
        _ => None,
    }
}

/// `src` with every `#if`, `#elif`, `#else` and `#endif` line and every line of a branch after the
/// first one of its `#if` replaced by spaces (line breaks kept, so every offset and line number
/// stays), or `None` when the source has no conditional directive.
pub(super) fn neutralize_conditionals(src: &str) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(src.len());
    // One entry per open `#if`: true once its first branch is over.
    let mut open: Vec<bool> = Vec::new();
    let mut dropped = 0usize;
    let mut changed = false;
    for line in src.split_inclusive('\n') {
        let blank = match directive(line) {
            Some(Directive::If) => {
                open.push(false);
                true
            }
            Some(Directive::OtherBranch) => {
                if let Some(past_first) = open.last_mut().filter(|past_first| !**past_first) {
                    *past_first = true;
                    dropped += 1;
                }
                true
            }
            Some(Directive::EndIf) => {
                if open.pop() == Some(true) {
                    dropped -= 1;
                }
                true
            }
            None => dropped > 0,
        };
        if blank {
            changed = true;
            out.extend(line.bytes().map(|b| if matches!(b, b'\n' | b'\r') { b } else { b' ' }));
        } else {
            out.extend_from_slice(line.as_bytes());
        }
    }
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_parse_tests.rs"]
mod tests;
