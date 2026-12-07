//! Body of `code_read`: one symbol's source body, or an explicit line span of an indexed file.

use crate::engine::error::EngineError;
use crate::engine::files::{indexed_file, not_indexed_in};
use crate::engine::freshness::{self, Live, Unloadable};
use crate::engine::ops::index::LARGE_FILE_LINES;
use crate::engine::pick::pick_symbol;
use crate::engine::rev_source::ContentSource;
use crate::engine::types::code::{
    CodeReadParams, CodeReadResult, ExpandParams, ExpandResponse, ReadSpanResponse, kind_to_str, parse_kind,
};
use crate::engine::workspace::Workspace;
use crate::query;

/// Maximum body size returned in a single read (128 KiB).
///
/// Symbols and spans larger than this are cut after the last whole line that fits; the response
/// then says `truncated: true` and its `end_line` is the last line returned. Chosen to comfortably
/// cover any hand-written function while bounding the response against generated code or minified
/// JS.
const EXPAND_BODY_CAP: usize = 128 * 1024;

/// `truncated_reason` of a body cut at [`EXPAND_BODY_CAP`].
const SIZE_CAP: &str = "size_cap";

/// The argument shapes `code_read` accepts, quoted in every shape error.
const READ_SHAPES: &str = "pass {path, symbol} (a symbol's body; add `line`, any line inside it, or `kind` when \
     several share the name) or {path, line, end_line} (a 1-based inclusive line span)";

impl Workspace {
    /// `code_read`: a symbol's source body, or a 1-based inclusive line span of an indexed file.
    pub fn code_read(&self, p: CodeReadParams) -> Result<CodeReadResult, EngineError> {
        code_read(self, p)
    }
}

fn code_read(ws: &Workspace, p: CodeReadParams) -> Result<CodeReadResult, EngineError> {
    let shape_error = |problem: &str| EngineError::invalid_argument(format!("`code_read`: {problem}; {READ_SHAPES}"));
    match (p.symbol, p.line) {
        (None, None) => Err(shape_error("neither `symbol` nor `line` was given")),
        (Some(name), line) => {
            if p.end_line.is_some() {
                return Err(shape_error("`end_line` applies only to a line span"));
            }
            run_expand(
                ws,
                ExpandParams {
                    path: p.path,
                    name,
                    kind: p.kind,
                    line,
                },
            )
            .map(CodeReadResult::Symbol)
        }
        (None, Some(line)) => {
            if p.kind.is_some() {
                return Err(shape_error("`kind` applies only to a symbol read"));
            }
            read_span(ws, &p.path, line, p.end_line.unwrap_or(line)).map(CodeReadResult::Span)
        }
    }
}

/// Read lines `line..=end_line` of an indexed file (code or document): from the working tree, or from
/// the view's own tree (a revision's git objects, or the source tree the workspace was opened over).
fn read_span(
    ws: &Workspace,
    path: &crate::path::RelPath,
    line: u32,
    end_line: u32,
) -> Result<ReadSpanResponse, EngineError> {
    if line == 0 || end_line < line {
        return Err(EngineError::invalid_argument(format!(
            "`code_read`: lines are 1-based and `end_line` must be >= `line` (got {line}..{end_line})"
        )));
    }
    // Only the store's file map is consulted: a span never waits for the in-RAM map to build.
    let span = match ContentSource::of(ws, "code_read")? {
        Some(content) => {
            content.require_indexed(&ws.store_read(), "code_read", path)?;
            let bytes = content.load("code_read", path)?;
            read_lines(bytes.as_slice(), line, end_line)
        }
        None => {
            let file = indexed_file(ws, &ws.store_read(), "code_read", path)?;
            std::fs::File::open(file).and_then(|file| read_lines(file, line, end_line))
        }
    }
    .map_err(|_| freshness::unloadable("code_read", path, Unloadable::Gone, 0))?;
    let total_lines = span.total_lines;
    if line > total_lines.max(1) {
        return Err(EngineError::invalid_argument(format!(
            "`code_read`: `{path}` has {total_lines} lines; line {line} is out of range"
        )));
    }
    let (body, truncated, last) = cap_body(&span.head, span.bytes, line);
    Ok(ReadSpanResponse {
        path: path.to_string(),
        line,
        end_line: last,
        total_lines,
        omitted_bytes: span.bytes.saturating_sub(body.len()),
        body,
        bytes: span.bytes,
        truncated,
        truncated_reason: truncated.then_some((SIZE_CAP).to_string()),
        notice: outline_notice(path, line, end_line, total_lines),
    })
}

/// The notice on a span of more than [`LARGE_FILE_LINES`] lines (so of a file at least that long):
/// one such read spends most of an agent's context, where `code_outline` and a narrower span do not.
/// The span counts the lines asked for, clamped to the file, whether or not the size cap cut it.
fn outline_notice(path: &crate::path::RelPath, line: u32, end_line: u32, total_lines: u32) -> Option<String> {
    let lines = end_line.min(total_lines).saturating_sub(line).saturating_add(1);
    (lines > LARGE_FILE_LINES).then(|| {
        format!(
            "this span is {lines} of the {total_lines} lines of `{path}`; read `code_outline {{\"path\":\"{path}\"}}` \
             and then the narrower span you need"
        )
    })
}

/// Lines `line..=end_line` of a file, as [`read_lines`] found them.
struct LineSpan {
    /// The span's leading bytes: all of it, or one byte more than [`EXPAND_BODY_CAP`].
    head: Vec<u8>,
    /// Byte length of the whole span, without the last line's terminator.
    bytes: usize,
    total_lines: u32,
}

/// Stream `reader` once, keeping the head of lines `line..=end_line` and counting every line.
///
/// A response carries at most [`EXPAND_BODY_CAP`] bytes of the span, so the file is never held
/// whole: ten lines out of a generated file of any size cost its IO and a few kilobytes of RAM.
fn read_lines(mut reader: impl std::io::Read, line: u32, end_line: u32) -> std::io::Result<LineSpan> {
    let mut chunk = vec![0u8; 64 * 1024];
    let mut head: Vec<u8> = Vec::new();
    let (mut bytes, mut current, mut newlines) = (0usize, 1u32, 0u32);
    let mut last_byte = None;
    // The last two bytes of the span so far: when it ends on `\n`, the one before it may be `\r`.
    let (mut span_prev, mut span_last) = (0u8, 0u8);
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        let mut rest = &chunk[..read];
        last_byte = rest.last().copied();
        while !rest.is_empty() {
            let (piece, ends_line) = match memchr::memchr(b'\n', rest) {
                Some(newline) => (&rest[..=newline], true),
                None => (rest, false),
            };
            if (line..=end_line).contains(&current) {
                bytes += piece.len();
                span_prev = if piece.len() >= 2 {
                    piece[piece.len() - 2]
                } else {
                    span_last
                };
                span_last = piece[piece.len() - 1];
                let room = (EXPAND_BODY_CAP + 1).saturating_sub(head.len());
                head.extend_from_slice(&piece[..piece.len().min(room)]);
            }
            if ends_line {
                current = current.saturating_add(1);
                newlines += 1;
            }
            rest = &rest[piece.len()..];
        }
    }
    let total_lines = newlines + u32::from(last_byte.is_some_and(|byte| byte != b'\n'));
    // The last line's terminator is not part of the span: one line is read as `text`, not `text\n`.
    let last = end_line.min(total_lines.max(1));
    if bytes > 0 && last <= newlines {
        bytes -= 1;
        if span_prev == b'\r' && bytes > 0 {
            bytes -= 1;
        }
        head.truncate(bytes.min(head.len()));
    }
    Ok(LineSpan {
        head,
        bytes,
        total_lines,
    })
}

/// `line` without the `\r` of a CRLF terminator, which the untruncated span drops too.
fn without_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// `raw` without the terminator of its last line, so a symbol whose span runs on past that
/// terminator ends on its last line, as a line span does.
fn without_terminator(raw: &[u8]) -> &[u8] {
    raw.strip_suffix(b"\n").map_or(raw, without_cr)
}

/// `head`, the leading bytes of a span of `bytes` bytes that starts on `line`, as a response body.
///
/// A span over [`EXPAND_BODY_CAP`] is cut after the last whole line that fits, so the body never
/// ends in a line fragment or half a character; one line longer than the cap is cut at a character
/// boundary. Returns the body, whether it was cut, and the 1-based line it ends on.
fn cap_body(head: &[u8], bytes: usize, line: u32) -> (String, bool, u32) {
    let truncated = bytes > EXPAND_BODY_CAP;
    let kept = if truncated {
        let window = &head[..EXPAND_BODY_CAP.min(head.len())];
        // The byte after the window decides whether its last line is whole.
        let ends_a_line = head.get(window.len()) == Some(&b'\n');
        match memchr::memrchr(b'\n', window) {
            _ if ends_a_line => without_cr(window),
            Some(newline) => without_cr(&window[..newline]),
            None => {
                let mut end = window.len();
                while end > 0 && head.get(end).is_some_and(|byte| byte & 0xC0 == 0x80) {
                    end -= 1;
                }
                &window[..end]
            }
        }
    } else {
        head
    };
    let last_line = line + memchr::memchr_iter(b'\n', kept).count() as u32;
    (String::from_utf8_lossy(kept).into_owned(), truncated, last_line)
}

/// Where a symbol read takes the file's bytes from.
enum Source {
    /// The file in the working tree.
    WorkingTree(std::path::PathBuf),
    /// The blob of a revision, or the bytes of a source tree the workspace reads through.
    Content(ContentSource),
}

/// Resolve one symbol by `(path, name[, kind][, line])` and return its raw source body. The outline
/// is the indexed one while the file still holds the indexed content, else a fresh parse of the
/// file as it is now. A view whose index does not describe the working tree reads its own tree's
/// bytes, never the file at the root.
///
/// A name that several definitions share is an error listing each with its line span (see
/// [`pick_symbol`]), never a silent first match.
fn run_expand(ws: &Workspace, params: ExpandParams) -> Result<ExpandResponse, EngineError> {
    let kind_filter = params
        .kind
        .as_deref()
        .map(parse_kind)
        .transpose()
        .map_err(|e| EngineError::invalid_argument(format!("`code_read`: invalid kind {:?}: {e}", params.kind)))?;

    let content = ContentSource::of(ws, "code_read")?;
    let (indexed, entry, source) = {
        let store = ws.store_read();
        let not_indexed = || not_indexed_in(&store, &ws.root, "code_read", &params.path);
        let l1 = query::file_outline(&store, &params.path).map_err(|_| not_indexed())?;
        let entry = store.lookup(&params.path).cloned().ok_or_else(not_indexed)?;
        let source = match content {
            Some(content) => Source::Content(content),
            None => Source::WorkingTree(indexed_file(ws, &store, "code_read", &params.path)?),
        };
        (l1, entry, source)
    };
    let max_bytes = ws.config.scan.max_file_bytes;
    // The indexed spans locate a symbol only in the bytes that were indexed. In an edited file the
    // symbol is found by parsing what is there now, never by cutting at the old offsets. A view's own
    // tree is the indexed content by construction.
    let live = match &source {
        Source::Content(content) => Live {
            bytes: content.load("code_read", &params.path)?,
            fresh: true,
        },
        Source::WorkingTree(file) => freshness::load(file, (&entry).into(), max_bytes)
            .map_err(|reason| freshness::unloadable("code_read", &params.path, reason, max_bytes))?,
    };
    let l1 = if live.fresh {
        std::sync::Arc::new(indexed)
    } else {
        freshness::reparse(ws, "code_read", &params.path, &live.bytes)?
    };
    let (file_bytes, stale) = (live.bytes, !live.fresh);
    let symbol = pick_symbol(
        "code_read",
        &params.path,
        None,
        &l1.symbols,
        Some(&file_bytes),
        &params.name,
        kind_filter,
        params.line,
    )?
    .symbol;

    let start = symbol.start_byte as usize;
    let end = (symbol.end_byte as usize).min(file_bytes.len());
    let raw = without_terminator(file_bytes.get(start..end).unwrap_or(&[]));

    let full_bytes = raw.len();
    let (body, truncated, end_line) = cap_body(raw, full_bytes, symbol.start_row + 1);

    Ok(ExpandResponse {
        path: params.path.to_string(),
        name: symbol.name.clone(),
        kind: kind_to_str(symbol.kind).to_string(),
        line: symbol.start_row + 1,
        end_line,
        omitted_bytes: full_bytes.saturating_sub(body.len()),
        body,
        bytes: full_bytes,
        truncated,
        truncated_reason: truncated.then_some((SIZE_CAP).to_string()),
        stale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span_of(contents: &[u8], line: u32, end_line: u32) -> (Vec<u8>, usize, u32) {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f.txt");
        std::fs::write(&file, contents).expect("write");
        let span = read_lines(std::fs::File::open(&file).expect("open"), line, end_line).expect("read");
        (span.head, span.bytes, span.total_lines)
    }

    #[test]
    fn only_a_span_of_more_than_the_large_file_lines_names_code_outline() {
        let path = crate::path::RelPath::from("src/big.rs");
        assert_eq!(
            outline_notice(&path, 1, 2_001, 2_500).as_deref(),
            Some(
                "this span is 2001 of the 2500 lines of `src/big.rs`; read `code_outline {\"path\":\"src/big.rs\"}` \
                 and then the narrower span you need"
            )
        );
        assert_eq!(
            outline_notice(&path, 100, u32::MAX, 2_500).as_deref(),
            Some(
                "this span is 2401 of the 2500 lines of `src/big.rs`; read `code_outline {\"path\":\"src/big.rs\"}` \
                 and then the narrower span you need"
            ),
            "the span is clamped to the file"
        );
        assert_eq!(outline_notice(&path, 1, 2_000, 2_500), None, "exactly the threshold");
        assert_eq!(
            outline_notice(&path, 1, u32::MAX, 2_000),
            None,
            "a whole file of the threshold"
        );
        assert_eq!(outline_notice(&path, 1, u32::MAX, 0), None, "an empty file");
    }

    #[test]
    fn a_symbol_whose_span_includes_its_terminator_ends_on_its_last_line() {
        for source in [&b"fn a() {\n}\n"[..], &b"fn a() {\r\n}\r\n"[..], &b"fn a() {\n}"[..]] {
            let raw = without_terminator(source);
            let (body, truncated, end_line) = cap_body(raw, raw.len(), 5);
            assert!(!truncated);
            assert_eq!(end_line, 6, "{source:?}");
            assert!(body.ends_with('}'), "{body:?}");
        }
        assert_eq!(without_terminator(b"\n"), b"");
        assert_eq!(without_terminator(b"a\n\n"), b"a\n", "a blank last line stays a line");
    }

    #[test]
    fn a_span_excludes_its_last_terminator_and_counts_every_line() {
        assert_eq!(span_of(b"one\ntwo\nthree\n", 2, 2), (b"two".to_vec(), 3, 3));
        assert_eq!(
            span_of(b"one\ntwo\nthree\n", 1, 3),
            (b"one\ntwo\nthree".to_vec(), 13, 3)
        );
        assert_eq!(span_of(b"one\ntwo\nthree", 3, 9), (b"three".to_vec(), 5, 3));
        assert_eq!(span_of(b"one\n\nthree\n", 2, 2), (Vec::new(), 0, 3));
        assert_eq!(span_of(b"", 1, 1), (Vec::new(), 0, 0));
        assert_eq!(span_of(b"one\n", 5, 6), (Vec::new(), 0, 1));
    }

    #[test]
    fn a_crlf_span_excludes_its_last_carriage_return_too() {
        assert_eq!(span_of(b"one\r\ntwo\r\nthree\r\n", 3, 3), (b"three".to_vec(), 5, 3));
        assert_eq!(
            span_of(b"one\r\ntwo\r\nthree\r\n", 1, 2),
            (b"one\r\ntwo".to_vec(), 8, 3)
        );
        assert_eq!(span_of(b"one\r\ntwo\r\nthree", 3, 3), (b"three".to_vec(), 5, 3));
    }

    #[test]
    fn a_span_longer_than_the_cap_keeps_only_its_head() {
        let line = "x".repeat(99) + "\n";
        let contents = line.repeat(3_000);
        let (head, bytes, total_lines) = span_of(contents.as_bytes(), 1, 3_000);
        assert_eq!(head.len(), EXPAND_BODY_CAP + 1);
        assert_eq!(bytes, contents.len() - 1);
        assert_eq!(total_lines, 3_000);

        let (body, truncated, last_line) = cap_body(&head, bytes, 1);
        assert!(truncated);
        assert_eq!(
            body.len(),
            (EXPAND_BODY_CAP / 100) * 100 - 1,
            "whole lines, no trailing newline"
        );
        assert_eq!(last_line as usize, EXPAND_BODY_CAP / 100);
    }

    /// The cap can fall exactly between a line and its terminator. That line fits and is kept.
    #[test]
    fn a_line_that_ends_exactly_at_the_cap_is_kept() {
        let contents = "y".repeat(128) + "\n" + &("x".repeat(127) + "\n").repeat(1_100);
        assert_eq!(
            contents.as_bytes()[EXPAND_BODY_CAP],
            b'\n',
            "a terminator sits right after the cap"
        );

        let (head, bytes, _) = span_of(contents.as_bytes(), 1, u32::MAX);
        let (body, truncated, last_line) = cap_body(&head, bytes, 1);
        assert!(truncated);
        assert_eq!(body.len(), EXPAND_BODY_CAP, "the whole window is whole lines");
        assert!(
            body.ends_with(&"x".repeat(127)),
            "the last fitting line is there in full"
        );
        assert_eq!(last_line, 1_024);
        assert_eq!(body.lines().count(), 1_024);
    }

    #[test]
    fn a_truncated_crlf_body_does_not_keep_the_last_carriage_return() {
        let contents = "x".repeat(98) + "\r\n";
        let contents = contents.repeat(2_000);
        let (head, bytes, _) = span_of(contents.as_bytes(), 1, u32::MAX);
        let (body, truncated, _) = cap_body(&head, bytes, 1);
        assert!(truncated);
        assert!(body.ends_with('x'), "no dangling CR: {:?}", &body[body.len() - 4..]);

        let at_the_cap = "y".repeat(EXPAND_BODY_CAP - 1) + "\r\n" + &"z".repeat(100) + "\r\n";
        let (head, bytes, _) = span_of(at_the_cap.as_bytes(), 1, u32::MAX);
        let (body, truncated, _) = cap_body(&head, bytes, 1);
        assert!(truncated);
        assert!(body.ends_with('y'), "the line ending at the window's edge too");
    }

    #[test]
    fn one_line_longer_than_the_cap_is_cut_at_a_character_boundary() {
        let contents = "é".repeat(EXPAND_BODY_CAP);
        let (head, bytes, _) = span_of(contents.as_bytes(), 1, 1);
        let (body, truncated, last_line) = cap_body(&head, bytes, 7);
        assert!(truncated);
        assert_eq!(body.len(), EXPAND_BODY_CAP);
        assert!(body.chars().all(|c| c == 'é'));
        assert_eq!(last_line, 7);

        let shifted = format!("a{contents}");
        let (head, bytes, _) = span_of(shifted.as_bytes(), 1, 1);
        let (body, _, _) = cap_body(&head, bytes, 1);
        assert_eq!(body.len(), EXPAND_BODY_CAP - 1, "the cap falls inside a character");
    }
}
