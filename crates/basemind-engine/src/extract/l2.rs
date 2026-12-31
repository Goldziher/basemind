use std::convert::Infallible;
use std::ops::ControlFlow;

use tree_sitter::{Node, Query, QueryMatch};

use super::rust_macro_items::MacroBodies;
use super::{Call, DocComment, ExtractError, FileMapL2, SCHEMA_VER, capture_name};
use crate::lang::{
    LangId, ParseOutcome, QueryKind, parse_with_default_timeout, parse_with_default_timeout_and_progress,
    try_get_query, with_parser,
};

/// The L2 map (calls and doc comments) of `source`, parsed as [`crate::source_text::as_text`] so a
/// file that is not UTF-8 is mapped at its own offsets.
pub fn extract_l2(lang: LangId, source: &[u8]) -> Result<FileMapL2, ExtractError> {
    let text = crate::source_text::as_text(source);
    let source = text.as_bytes();
    let outcome = with_parser(lang, |p| parse_with_default_timeout(p, source))?;
    extract_l2_after_parse(lang, source, outcome)
}

/// Extract L2 with progress from the initial syntax parse at original source byte offsets.
///
/// The callback can return a typed stop without an L2 map. Short parses may complete without
/// invoking it. Macro parsing and query extraction after the initial parse run normally.
/// The callback runs synchronously. Keep it short and nonblocking.
///
/// # Errors
/// Returns the same grammar, timeout, and extraction errors as [`extract_l2`].
///
/// # Panics
/// The callback must not reenter the same thread's parser pool, even for a different language.
/// An unwinding callback panic resumes after the interrupted parser has been reset.
pub fn extract_l2_with_parse_progress<B>(
    lang: LangId,
    source: &[u8],
    progress: impl FnMut(usize) -> ControlFlow<B>,
) -> Result<ControlFlow<B, FileMapL2>, ExtractError> {
    extract_l2_with_progress(lang, source, progress, |_| ControlFlow::Continue(()))
}

/// Extract L2 with synchronous progress from the initial syntax parse and the native queries.
///
/// Parse offsets refer to the original source. Query progress identifies the active calls or docs
/// query, including calls inside parsed macro bodies. Small inputs may finish without a callback.
/// A callback break returns its reason without an L2 map. Keep callbacks short and nonblocking.
///
/// # Errors
/// Returns the same grammar, timeout, and extraction errors as [`extract_l2`].
///
/// # Panics
/// A callback must not reenter its thread's parser pool or query cursor while they are borrowed.
/// A callback panic resumes unwinding on the Rust side after the native operation stops.
pub fn extract_l2_with_progress<B>(
    lang: LangId,
    source: &[u8],
    parse_progress: impl FnMut(usize) -> ControlFlow<B>,
    mut query_progress: impl FnMut(QueryKind) -> ControlFlow<B>,
) -> Result<ControlFlow<B, FileMapL2>, ExtractError> {
    let text = crate::source_text::as_text(source);
    let source = text.as_bytes();
    let outcome = with_parser(lang, |parser| {
        parse_with_default_timeout_and_progress(parser, source, parse_progress)
    })?;
    let outcome = match outcome {
        ControlFlow::Break(reason) => return Ok(ControlFlow::Break(reason)),
        ControlFlow::Continue(outcome) => outcome,
    };
    let tree = parsed_tree(outcome)?;
    let bodies = MacroBodies::collect(lang, tree.root_node(), source)?;
    match extract_l2_from_tree_with_progress(lang, &tree, source, &bodies, &mut query_progress) {
        Ok(map) => Ok(ControlFlow::Continue(map)),
        Err(QueryStop::Caller(reason)) => Ok(ControlFlow::Break(reason)),
        Err(QueryStop::Extract(error)) => Err(error),
    }
}

fn extract_l2_after_parse(lang: LangId, source: &[u8], outcome: ParseOutcome) -> Result<FileMapL2, ExtractError> {
    let tree = parsed_tree(outcome)?;
    let bodies = MacroBodies::collect(lang, tree.root_node(), source)?;
    extract_l2_from_tree(lang, &tree, source, &bodies)
}

fn parsed_tree(outcome: ParseOutcome) -> Result<tree_sitter::Tree, ExtractError> {
    match outcome {
        ParseOutcome::Ok(tree) => Ok(tree),
        ParseOutcome::Failed => Err(ExtractError::ParseFailure),
        ParseOutcome::TimedOut => Err(ExtractError::ParseTimeout(crate::lang::parse_timeout())),
    }
}

enum QueryStop<B> {
    Caller(B),
    Extract(ExtractError),
}

impl<B> From<ExtractError> for QueryStop<B> {
    fn from(error: ExtractError) -> Self {
        Self::Extract(error)
    }
}

/// Extract L2 data (calls + docs) from a pre-parsed tree-sitter `Tree`. Separated from
/// `extract_l2` so the scanner can share one parse between L1 and L2 when eager L2 is
/// enabled, avoiding a second full parse per file on the hot path. `bodies` are the file's parsed
/// macro bodies, shared with L1: their calls come from the calls query over their own parse, so the
/// lexical token-tree match skips them.
pub(super) fn extract_l2_from_tree(
    lang: LangId,
    tree: &tree_sitter::Tree,
    source: &[u8],
    bodies: &MacroBodies,
) -> Result<FileMapL2, ExtractError> {
    match extract_l2_from_tree_with_progress(lang, tree, source, bodies, &mut |_| {
        ControlFlow::<Infallible>::Continue(())
    }) {
        Ok(map) => Ok(map),
        Err(QueryStop::Extract(error)) => Err(error),
        Err(QueryStop::Caller(reason)) => match reason {},
    }
}

fn extract_l2_from_tree_with_progress<B>(
    lang: LangId,
    tree: &tree_sitter::Tree,
    source: &[u8],
    bodies: &MacroBodies,
    progress: &mut impl FnMut(QueryKind) -> ControlFlow<B>,
) -> Result<FileMapL2, QueryStop<B>> {
    let root = tree.root_node();

    let mut calls = run_calls(lang, root, source, &|at| bodies.covers(at, 0), progress)?;
    bodies.extend_calls(source, &mut calls, |body_root, text, skip| {
        run_calls(lang, body_root, text, skip, progress)
    })?;
    if lang == "markdown" {
        calls.extend(markdown_references(source));
    }
    if lang == "sql" {
        super::sql_scope::drop_cte_references(root, source, &mut calls);
        #[cfg(feature = "sql-ast")]
        super::sql_ast::enrich_calls(root, source, &mut calls);
    }
    let docs = run_docs(lang, root, source, progress)?;

    Ok(FileMapL2 {
        schema_ver: SCHEMA_VER,
        language: lang.to_string(),
        calls,
        docs,
    })
}

/// The calls under `root`. `skip_lexical(byte)` drops a lexical token-tree match at that byte.
fn run_calls<B>(
    lang: LangId,
    root: tree_sitter::Node,
    source: &[u8],
    skip_lexical: &dyn Fn(usize) -> bool,
    progress: &mut impl FnMut(QueryKind) -> ControlFlow<B>,
) -> Result<Vec<Call>, QueryStop<B>> {
    run_query(lang, QueryKind::Calls, root, source, progress, |query, m| {
        build_call(query, m, source, skip_lexical)
    })
}

fn run_docs<B>(
    lang: LangId,
    root: tree_sitter::Node,
    source: &[u8],
    progress: &mut impl FnMut(QueryKind) -> ControlFlow<B>,
) -> Result<Vec<DocComment>, QueryStop<B>> {
    run_query(lang, QueryKind::Docs, root, source, progress, |query, m| {
        build_doc(query, m, source)
    })
}

fn run_query<'tree, B, T>(
    lang: LangId,
    kind: QueryKind,
    root: Node<'tree>,
    source: &[u8],
    progress: &mut impl FnMut(QueryKind) -> ControlFlow<B>,
    mut build: impl FnMut(&Query, &QueryMatch<'_, 'tree>) -> Option<T>,
) -> Result<Vec<T>, QueryStop<B>> {
    let Some(q) = try_get_query(lang, kind).map_err(ExtractError::from)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let walk = super::query_walk::for_each_match_with_progress(
        &q,
        root,
        source,
        |m| {
            if let Some(item) = build(&q, m) {
                out.push(item);
            }
        },
        |_| progress(kind),
    )?;
    match walk {
        ControlFlow::Continue(_) => Ok(out),
        ControlFlow::Break(reason) => Err(QueryStop::Caller(reason)),
    }
}

fn build_call(q: &Query, m: &QueryMatch, source: &[u8], skip_lexical: &dyn Fn(usize) -> bool) -> Option<Call> {
    let mut qualifier: Option<Node> = None;
    let mut callee: Option<Node> = None;
    let mut range_node = None;
    let mut lexical: (Option<Node>, Option<Node>) = (None, None);
    for cap in m.captures() {
        let cname = capture_name(q, cap.index);
        match cname {
            "call.qualifier" => qualifier = Some(cap.node),
            "call.callee" => callee = Some(cap.node),
            "call.range" => range_node = Some(cap.node),
            "call.lexical_callee" => lexical.0 = Some(cap.node),
            "call.lexical_args" => lexical.1 = Some(cap.node),
            name if name.starts_with("http.") => return super::http::client_call(q, m, source),
            _ => {}
        }
    }
    if let (Some(name), Some(args)) = lexical {
        if skip_lexical(name.start_byte()) {
            return None;
        }
        return lexical_macro_call(name, args, source);
    }
    let (callee, range) = (callee?, range_node?);
    let text = match qualifier {
        Some(prefix) => format!("{}.{}", prefix.utf8_text(source).ok()?, callee.utf8_text(source).ok()?),
        None => callee.utf8_text(source).ok()?.to_string(),
    };
    let position = qualifier.unwrap_or(callee);
    Some(call_at_name(text, position, range))
}

/// A call positioned at its callee name node, ending where the call ends. In `a\n    .b()` and
/// `a::b()` the call is at `b`, the line and column a text search reports and the byte a resolver
/// records the use at, not at the receiver or path that starts the expression; it also keeps the
/// calls of one chain (`a.b().c()`) at distinct start bytes.
pub(super) fn call_at_name(callee: String, name: Node, range: Node) -> Call {
    let pos = name.start_position();
    Call {
        callee,
        start_byte: name.start_byte() as u32,
        end_byte: range.end_byte().max(name.end_byte()) as u32,
        start_row: pos.row as u32,
        start_col: pos.column as u32,
    }
}

/// Token kinds that, directly before `name(`, make it a definition or a binding pattern rather
/// than a call.
const DEFINITION_KEYWORDS: &[&str] = &["fn", "struct", "enum", "union", "let"];

/// `Fn(A) -> B` and its siblings are trait bounds, not calls.
const FN_TRAITS: &[&[u8]] = &[b"Fn", b"FnMut", b"FnOnce"];

/// Macros whose arguments after the first comma are a pattern (`matches!(x, Some(_) if ok(x))`).
const PATTERN_MACROS: &[&[u8]] = &[b"matches", b"assert_matches", b"debug_assert_matches"];

/// A call inside a macro's unparsed token tree: `name` immediately followed by a `(`-delimited
/// `args` tree (no `!` between, which would make it a nested macro), not preceded by a definition
/// keyword or `let`, not inside an attribute (`#[cfg(all(..))]`) or a `matches!` pattern, and inside
/// a `macro_invocation` (a `macro_rules!` body is a template, not a call site). Like every other
/// call it is name-only; the range spans `name(..)`.
fn lexical_macro_call(name: Node, args: Node, source: &[u8]) -> Option<Call> {
    if name.next_sibling() != Some(args) || source.get(args.start_byte()) != Some(&b'(') {
        return None;
    }
    let callee = source.get(name.start_byte()..name.end_byte())?;
    if FN_TRAITS.contains(&callee) {
        return None;
    }
    if name
        .prev_sibling()
        .is_some_and(|p| DEFINITION_KEYWORDS.contains(&p.kind()))
    {
        return None;
    }
    let mut owner = name.parent();
    while let Some(n) = owner.filter(|n| n.kind() == "token_tree") {
        if is_attribute_body(n, source) || in_pattern(n, name.start_byte(), source) {
            return None;
        }
        owner = n.parent();
    }
    if owner?.kind() != "macro_invocation" {
        return None;
    }
    let pos = name.start_position();
    Some(Call {
        callee: name.utf8_text(source).ok()?.to_string(),
        start_byte: name.start_byte() as u32,
        end_byte: args.end_byte() as u32,
        start_row: pos.row as u32,
        start_col: pos.column as u32,
    })
}

/// `[..]` written as `#[..]` or `#![..]`. The `#` may be lexed together with the punctuation around it
/// (`#!`), so the previous token is matched by its trailing bytes.
fn is_attribute_body(tt: Node, source: &[u8]) -> bool {
    if source.get(tt.start_byte()) != Some(&b'[') {
        return false;
    }
    let Some(prev) = tt.prev_sibling() else {
        return false;
    };
    let text = &source[prev.start_byte()..prev.end_byte()];
    if text.ends_with(b"#") || text.ends_with(b"#!") {
        return true;
    }
    text == b"!"
        && prev
            .prev_sibling()
            .is_some_and(|p| source[p.start_byte()..p.end_byte()].ends_with(b"#"))
}

/// Whether byte `at` inside `tt` is not code: anywhere in the predicate of `cfg!(any(unix, ..))`, or
/// in the pattern of a [`PATTERN_MACROS`] macro, after the first top-level comma and before an `if`
/// guard.
fn in_pattern(tt: Node, at: usize, source: &[u8]) -> bool {
    let text = |n: Node| &source[n.start_byte()..n.end_byte()];
    // Read the macro name off the bytes before `tt` (`name!(`, `name! (`): no sibling walk for the
    // common case of a token tree that is no macro's argument list.
    let before = source[..tt.start_byte()].trim_ascii_end();
    let Some(before) = before.strip_suffix(b"!") else {
        return false;
    };
    let before = before.trim_ascii_end();
    let ident = before
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
        .count();
    let name = &before[before.len() - ident..];
    if name == b"cfg" {
        return true;
    }
    if !PATTERN_MACROS.contains(&name) {
        return false;
    }
    let mut cursor = tt.walk();
    let mut after_comma = false;
    for child in tt.children(&mut cursor).take_while(|c| c.start_byte() < at) {
        if child.kind() == "if" {
            return false;
        }
        after_comma |= !child.is_named() && text(child).contains(&b',');
    }
    after_comma
}

fn build_doc(q: &Query, m: &QueryMatch, source: &[u8]) -> Option<DocComment> {
    for cap in m.captures() {
        if capture_name(q, cap.index) == "doc.text" {
            let node = cap.node;
            let text = node.utf8_text(source).ok()?.to_string();
            return Some(DocComment {
                text,
                start_byte: node.start_byte() as u32,
                end_byte: node.end_byte() as u32,
            });
        }
    }
    None
}

/// Harvest Obsidian's reference graph from a Markdown file's raw bytes as [`Call`]s. The
/// tree-sitter-markdown grammar does not model any of these — wikilinks, `#tags`, and the inline
/// half of standard links live inside opaque `inline` nodes — so we scan the bytes line by line.
/// Three reference kinds are surfaced, all as `Call`s whose `callee` a `find_references` query can
/// match:
///
/// - **Wikilinks** `[[Note]]`, `[[Note#Heading|alias]]`, `![[Embed]]` → callee is the note name
///   (the `#anchor` and `|alias` stripped), matching how Obsidian resolves a link by name.
/// - **Standard links** `[text](Note.md)`, `![alt](img/Diagram.png)` → callee is the destination's
///   note/file name (directory, `.md` extension, and `#anchor` stripped, `%20` decoded), so a vault
///   using Markdown links shares one backlink graph with wikilink vaults. External URLs
///   (`http(s)://`, `mailto:`) and bare `#anchor` links are skipped.
/// - **Tags** `#tag`, nested `#area/sub` → callee is the tag *with* its leading `#`, so
///   `find_references "#project"` lists every note carrying that tag. Inline tags plus YAML
///   frontmatter `tags:` (inline `[a, b]` and block `- a` list forms) are both harvested.
///
/// The scan is fence-aware: fenced code blocks (```` ``` ````/`~~~`) are skipped so code such as
/// `#include` or `[foo](bar)` in a snippet does not pollute the graph. It does not descend into
/// inline-code spans, so a `#hex` inside backticks on a prose line can still be captured — rare and
/// acceptable. `memchr` keeps line splitting linear.
pub(crate) fn markdown_references(source: &[u8]) -> Vec<Call> {
    let mut out = Vec::new();
    let mut row = 0u32;
    let mut line_start = 0usize;
    let mut in_fence = false;
    let mut fence_char = 0u8;
    let mut in_frontmatter = source.starts_with(b"---\n") || source.starts_with(b"---\r\n");
    let mut in_tags_block = false;
    let mut first_line = true;

    let len = source.len();
    loop {
        let nl = memchr::memchr(b'\n', &source[line_start..])
            .map(|n| line_start + n)
            .unwrap_or(len);
        let mut line_end = nl;
        if line_end > line_start && source[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        let line = &source[line_start..line_end];

        if in_frontmatter {
            if !first_line && (line == b"---" || line == b"...") {
                in_frontmatter = false;
            } else if !first_line {
                scan_frontmatter_line(line, line_start, row, &mut in_tags_block, &mut out);
            }
        } else {
            let trimmed = trim_ascii_start(line);
            if trimmed.starts_with(b"```") || trimmed.starts_with(b"~~~") {
                let marker = trimmed[0];
                if !in_fence {
                    in_fence = true;
                    fence_char = marker;
                } else if marker == fence_char {
                    in_fence = false;
                }
            } else if !in_fence {
                scan_body_line(line, line_start, row, &mut out);
            }
        }

        first_line = false;
        if nl == len {
            break;
        }
        row += 1;
        line_start = nl + 1;
    }
    out
}

fn trim_ascii_start(line: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < line.len() && (line[i] == b' ' || line[i] == b'\t') {
        i += 1;
    }
    &line[i..]
}

/// Scan one non-fenced body line for wikilinks, standard note links, and inline tags.
fn scan_body_line(line: &[u8], line_start: usize, row: u32, out: &mut Vec<Call>) {
    scan_wikilinks(line, line_start, row, out);
    scan_standard_links(line, line_start, row, out);
    scan_inline_tags(line, line_start, row, out);
}

fn push_call(out: &mut Vec<Call>, callee: String, line_start: usize, col: usize, span: usize, row: u32) {
    let start = line_start + col;
    out.push(Call {
        callee,
        start_byte: start as u32,
        end_byte: (start + span) as u32,
        start_row: row,
        start_col: col as u32,
    });
}

fn scan_wikilinks(line: &[u8], line_start: usize, row: u32, out: &mut Vec<Call>) {
    use memchr::memmem;
    let mut i = 0;
    while let Some(rel) = memmem::find(&line[i..], b"[[") {
        let open = i + rel;
        let inner = open + 2;
        let Some(close_rel) = memmem::find(&line[inner..], b"]]") else {
            break;
        };
        let close = inner + close_rel;
        if let Some(target) = wikilink_target(&line[inner..close]) {
            push_call(out, target, line_start, open, close + 2 - open, row);
        }
        i = close + 2;
    }
}

fn scan_standard_links(line: &[u8], line_start: usize, row: u32, out: &mut Vec<Call>) {
    use memchr::memmem;
    let mut i = 0;
    while let Some(rel) = memmem::find(&line[i..], b"](") {
        let mid = i + rel;
        let dest_start = mid + 2;
        let Some(close_rel) = memchr::memchr(b')', &line[dest_start..]) else {
            break;
        };
        let dest_end = dest_start + close_rel;
        if let Some(target) = mdlink_target(&line[dest_start..dest_end]) {
            push_call(out, target, line_start, dest_start, dest_end - dest_start, row);
        }
        i = dest_end + 1;
    }
}

fn scan_inline_tags(line: &[u8], line_start: usize, row: u32, out: &mut Vec<Call>) {
    let mut i = 0;
    while i < line.len() {
        if line[i] != b'#' {
            i += 1;
            continue;
        }
        let ok_prefix = i == 0
            || matches!(
                line[i - 1],
                b' ' | b'\t' | b'(' | b'[' | b'{' | b'>' | b'*' | b'_' | b'~' | b'"' | b'\''
            );
        let link_anchor = i >= 2 && line[i - 1] == b'(' && line[i - 2] == b']';
        if !ok_prefix || link_anchor {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut has_alpha = false;
        while j < line.len() && is_tag_char(line[j]) {
            if line[j].is_ascii_alphabetic() || line[j] >= 0x80 {
                has_alpha = true;
            }
            j += 1;
        }
        if j > i + 1
            && has_alpha
            && let Ok(tag) = std::str::from_utf8(&line[i..j])
        {
            push_call(out, tag.to_string(), line_start, i, j - i, row);
        }
        i = j.max(i + 1);
    }
}

fn is_tag_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/') || b >= 0x80
}

/// Parse a frontmatter line for `tags:` entries, emitting each as a `#tag` call. Handles the inline
/// `tags: [a, b]` / `tags: a, b` form and the block form (`tags:` followed by `  - a` list lines);
/// `in_tags_block` carries the block state across lines. Any other unindented `key:` ends the block.
fn scan_frontmatter_line(line: &[u8], line_start: usize, row: u32, in_tags_block: &mut bool, out: &mut Vec<Call>) {
    let Ok(text) = std::str::from_utf8(line) else {
        return;
    };
    let indent = text.len() - text.trim_start().len();
    let trimmed = text.trim();

    if *in_tags_block {
        if let Some(item) = trimmed.strip_prefix("- ") {
            emit_tag_value(item, line_start, indent, row, out);
            return;
        }
        if indent == 0 && trimmed.contains(':') {
            *in_tags_block = false;
        } else if trimmed.is_empty() {
            return;
        }
    }

    let key = trimmed.split(':').next().unwrap_or("");
    if key == "tags" || key == "tag" {
        let rest = trimmed.strip_prefix(key).unwrap_or("").trim_start_matches(':').trim();
        if rest.is_empty() {
            *in_tags_block = true;
            return;
        }
        let inner = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or(rest);
        for part in inner.split(',') {
            emit_tag_value(part.trim(), line_start, indent, row, out);
        }
    }
}

fn emit_tag_value(raw: &str, line_start: usize, col: usize, row: u32, out: &mut Vec<Call>) {
    let value = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.is_empty() || !value.bytes().all(is_tag_char) {
        return;
    }
    push_call(out, format!("#{value}"), line_start, col, value.len(), row);
}

/// Reduce a wikilink's inner text to its target note name: drop the `|alias` display text, then the
/// `#heading` anchor, then trim. Returns `None` for an empty target.
fn wikilink_target(raw: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(raw).ok()?;
    let s = s.split('|').next().unwrap_or(s);
    let s = s.split('#').next().unwrap_or(s);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Reduce a standard-link destination to a note/file name, or `None` if it is an external URL or a
/// bare same-page anchor. Strips the `#anchor`/`?query`, the directory prefix, and a trailing `.md`,
/// and decodes `%20` — so `[t](notes/My%20Note.md#h)` resolves to `My Note`, unifying the backlink
/// graph with `[[My Note]]`.
fn mdlink_target(raw: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(raw).ok()?.trim();
    if s.is_empty() || s.starts_with('#') || s.contains("://") || s.starts_with("mailto:") {
        return None;
    }
    let s = s.split(['#', '?']).next().unwrap_or(s);
    let s = s.rsplit('/').next().unwrap_or(s);
    let s = s.strip_suffix(".md").unwrap_or(s);
    let decoded = s.replace("%20", " ");
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod markdown_ref_tests {
    use super::*;

    fn callees(src: &str) -> Vec<String> {
        markdown_references(src.as_bytes())
            .into_iter()
            .map(|c| c.callee)
            .collect()
    }

    #[test]
    fn extracts_plain_aliased_anchored_and_embed_wikilinks() {
        let src = "# Note\n\nSee [[Other Note]] and [[Target#Section|click here]].\n\nEmbed: ![[Diagram.png]]\nNo link here.\n";
        assert_eq!(
            callees(src),
            vec![
                "Other Note".to_string(),
                "Target".to_string(),
                "Diagram.png".to_string()
            ]
        );
    }

    #[test]
    fn reports_accurate_row_and_col_for_wikilink() {
        let src = "line0\nline1\nabc [[Target]]\n";
        let links = markdown_references(src.as_bytes());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].callee, "Target");
        assert_eq!(links[0].start_row, 2);
        assert_eq!(links[0].start_col, 4);
    }

    #[test]
    fn ignores_unclosed_and_empty_wikilinks() {
        assert_eq!(callees("an [[unclosed link\nand [[ ]] empty\n"), Vec::<String>::new());
    }

    #[test]
    fn extracts_standard_note_links_and_skips_external_urls() {
        let src = "[to a note](My%20Note.md) [image](img/Diagram.png) [site](https://example.com) [top](#heading)\n";
        assert_eq!(callees(src), vec!["My Note".to_string(), "Diagram.png".to_string()]);
    }

    #[test]
    fn extracts_inline_tags_including_nested_and_ignores_non_tags() {
        let src = "Tagged #project and #area/sub here. Not a#tag, not #123, anchor [[N#Head]].\n";
        assert_eq!(
            callees(src),
            vec!["N".to_string(), "#project".to_string(), "#area/sub".to_string()]
        );
    }

    #[test]
    fn skips_tags_and_links_inside_fenced_code() {
        let src = "real #tag\n```\n#include <stdio.h>\n[nope](nope.md)\n```\nafter #done\n";
        assert_eq!(callees(src), vec!["#tag".to_string(), "#done".to_string()]);
    }

    #[test]
    fn extracts_frontmatter_tags_inline_and_block() {
        let inline = "---\ntitle: Note\ntags: [alpha, beta]\n---\nbody #gamma\n";
        assert_eq!(
            callees(inline),
            vec!["#alpha".to_string(), "#beta".to_string(), "#gamma".to_string()]
        );
        let block = "---\ntags:\n  - one\n  - two\naliases: [x]\n---\n";
        assert_eq!(callees(block), vec!["#one".to_string(), "#two".to_string()]);
    }
}
