//! The chunker the component answers with: the core's rules, on this side of the pipe (#855,
//! ADR-0064).
//!
//! A helper's answer used to carry text only and the core cut it a second time. Protocol 5 carries
//! the chunks, so the cut has to happen here, and it has to agree chunk for chunk with the core's
//! built-in path: the two are compared byte for byte by `extract/doc_component_parity_tests.rs`.
//! The functions below are the core's (`extract/doc_text.rs`, `extract/doc_source.rs`,
//! `extract/doc_guard.rs`) narrowed to what the three covered formats need: no enrichment, no
//! embeddings, no heading breadcrumbs. Keeping the copies side by side with a parity test is the
//! alternative ADR-0064 rejects — a helper that re-implements the rules differently.
//!
//! - A document whose file is its own text (`text/plain`) is cut from the file: prose breaks at a
//!   blank line, else a line end, and overlaps by whole lines.
//! - Anything else (Markdown, a notebook) is cut where xberg's Markdown splitter cuts, with
//!   carried-over fences and words snapped out of a chunk's start and HTML entities decoded where
//!   the core decodes them.

use basemind_component_protocol::ExtractedChunk;

/// Chunk size, in characters, of the core's default `[documents] max_characters`.
pub const MAX_CHARACTERS: usize = 1000;

/// Chunk overlap, in characters, of the core's default `[documents] overlap`.
pub const OVERLAP: usize = 200;

/// Byte spans of the chunks of `text`, each at most `max_chars` characters, in order. Whitespace-only
/// spans are dropped.
pub fn spans(text: &str, max_chars: usize, overlap: usize) -> Vec<(usize, usize)> {
    let max_chars = max_chars.max(1);
    let overlap = overlap.min(max_chars.saturating_sub(1));
    let mut spans = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let window_end = text[start..]
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(i, _)| start + i);
        let end = if window_end == text.len() {
            window_end
        } else {
            break_in(text, start, window_end)
        };
        if !text[start..end].trim().is_empty() {
            spans.push((start, end));
        }
        if end >= text.len() {
            break;
        }
        start = if overlap == 0 {
            end
        } else {
            overlap_start(text, start, end, overlap)
        };
    }
    spans
}

/// Where a prose chunk starting at `start` and limited to `window_end` ends: the latest paragraph
/// break in the back half of the window, else a line start there, else the end of the last
/// whitespace there, else `window_end`.
fn break_in(text: &str, start: usize, window_end: usize) -> usize {
    let mut half = start + (window_end - start) / 2;
    while !text.is_char_boundary(half) {
        half -= 1;
    }
    let bytes = text.as_bytes();
    // `(rank, at)`: the highest rank wins, the later position on a tie.
    let mut best: Option<(usize, usize)> = None;
    for newline in memchr::memchr_iter(b'\n', &bytes[half..window_end]) {
        let at = half + newline + 1;
        if at <= start {
            continue;
        }
        let rank = usize::from(line_is_blank(bytes, at));
        if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
            best = Some((rank, at));
        }
    }
    if let Some((_, at)) = best {
        return at;
    }
    text[half..window_end]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(window_end, |(i, c)| half + i + c.len_utf8())
}

/// Whether the line that ends just before `at` (a line start) is blank, so `at` starts a paragraph.
fn line_is_blank(bytes: &[u8], at: usize) -> bool {
    let before = &bytes[..at - 1];
    let line_start = memchr::memrchr(b'\n', before).map_or(0, |i| i + 1);
    before[line_start..].iter().all(u8::is_ascii_whitespace)
}

/// The start of the chunk after `[start, end)`: the first line start in its last `overlap`
/// characters, else the first word start there, or `end` when that tail holds neither.
fn overlap_start(text: &str, start: usize, end: usize, overlap: usize) -> usize {
    let tail = text[start..end]
        .char_indices()
        .rev()
        .nth(overlap.saturating_sub(1))
        .map_or(start, |(i, _)| start + i);
    if tail <= start {
        return end;
    }
    if text.as_bytes()[tail - 1] == b'\n' {
        return tail;
    }
    memchr::memchr(b'\n', &text.as_bytes()[tail..end])
        .map(|i| tail + i + 1)
        .filter(|&next| next < end)
        .or_else(|| word_start(text, tail, end))
        .unwrap_or(end)
}

/// The first position in `[from, end)` where a word starts: a non-whitespace character right after
/// whitespace.
fn word_start(text: &str, from: usize, end: usize) -> Option<usize> {
    let mut after_space = text[..from].chars().next_back().is_some_and(char::is_whitespace);
    text[from..end].char_indices().find_map(|(i, c)| {
        let found = after_space && !c.is_whitespace();
        after_space = c.is_whitespace();
        found.then_some(from + i)
    })
}

/// Whether a document of `file_len` bytes and type `mime` must bypass xberg's markdown splitter:
/// structured data always, other text-like files once they pass their size cutover. Mirrors the
/// core's rule for the formats this component covers (1 MiB of Markdown, 4 MiB of plain text).
pub fn prefers_linear_chunking(mime: &str, file_len: u64) -> bool {
    if !is_text_like(mime) {
        return false;
    }
    if is_structured_data(mime) {
        return true;
    }
    let plain = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("text/plain");
    file_len > if plain { 4 * 1024 * 1024 } else { 1024 * 1024 }
}

/// True for formats whose extracted text is roughly the size of the file: binary containers (PDF,
/// Office, images) are excluded, an email is text, and so is anything machine-written.
///
/// This is the core's predicate (`extract::doc_guard::is_text_like`), kept in step with it: a format
/// one side sends to the splitter and the other to the linear chunker would store different chunks
/// for the same file.
fn is_text_like(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime.starts_with("text/")
        || mime == "message/rfc822"
        || ["json", "yaml", "xml", "toml", "csv"]
            .iter()
            .any(|marker| mime.contains(marker))
}

/// True for machine-written structured data (json, yaml, xml and svg, csv/tsv) — except the Office
/// and OpenDocument packages, which are zips of prose whose media types merely contain "xml".
fn is_structured_data(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if mime.contains("officedocument") || mime.contains("opendocument") {
        return false;
    }
    ["json", "yaml", "xml", "svg", "csv", "tab-separated"]
        .iter()
        .any(|marker| mime.contains(marker))
}

/// The 1-based first and last line of each span of `text`.
fn line_ranges(text: &str, spans: &[(usize, usize)]) -> Vec<(u32, u32)> {
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|i| i + 1))
        .collect();
    let line_of = |offset: usize| u32::try_from(line_starts.partition_point(|&s| s <= offset)).unwrap_or(u32::MAX);
    spans
        .iter()
        .map(|&(start, end)| (line_of(start), line_of(end.saturating_sub(1).max(start))))
        .collect()
}

/// A document chunked from its own UTF-8 text: the prose spans of `text`, with their source lines.
pub fn text_chunks(text: &str) -> Vec<ExtractedChunk> {
    let spans = spans(text, MAX_CHARACTERS, OVERLAP);
    let lines = line_ranges(text, &spans);
    spans
        .iter()
        .zip(lines)
        .map(|(&(start, end), (line_start, line_end))| ExtractedChunk {
            text: text[start..end].to_string(),
            source: None,
            byte_start: u32::try_from(start).unwrap_or(u32::MAX),
            byte_end: u32::try_from(end).unwrap_or(u32::MAX),
            line_start: Some(line_start),
            line_end: Some(line_end),
            section: Vec::new(),
            page_start: None,
            page_end: None,
        })
        .collect()
}

/// A document xberg answered without chunks (or that is not its own text): the linear fixed-size
/// chunker over `text`, with source lines looked up in `source` when that is the same text.
pub fn linear_chunks(text: &str, source: Option<&str>) -> Vec<ExtractedChunk> {
    let spans = linear_spans(text, MAX_CHARACTERS, OVERLAP);
    let from_source = source == Some(text);
    let lines = from_source.then(|| line_ranges(text, &spans));
    spans
        .iter()
        .enumerate()
        .map(|(i, &(start, end))| ExtractedChunk {
            text: text[start..end].to_string(),
            source: None,
            byte_start: u32::try_from(start).unwrap_or(u32::MAX),
            byte_end: u32::try_from(end).unwrap_or(u32::MAX),
            line_start: lines.as_ref().map(|lines| lines[i].0),
            line_end: lines.as_ref().map(|lines| lines[i].1),
            section: Vec::new(),
            page_start: None,
            page_end: None,
        })
        .collect()
}

/// A document xberg cut into chunks: each chunk snapped out of a carried-over fence or word, its
/// text entity-decoded where the core decodes it, its source lines found in `source` when the
/// chunks index that text.
pub fn xberg_chunks(
    content: &str,
    mime: &str,
    source: Option<&str>,
    chunks: &[xberg::types::Chunk],
    paged: bool,
) -> Vec<ExtractedChunk> {
    let blocks = fenced_blocks(content);
    let decode = decodes_entities(mime);
    let decode_in_code = decode && source.is_some_and(|source| !has_entity(source));
    let mut previous_end = 0;
    let mut out: Vec<ExtractedChunk> = chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let meta = &chunk.metadata;
            let (mut start, end, mut text) = (meta.byte_start, meta.byte_end, chunk.content.clone());
            let exact = content.get(start..end) == Some(chunk.content.as_str());
            if i > 0 && exact {
                let (snapped, opener) = snap_start(content, &blocks, start, previous_end);
                if snapped > start && snapped < end {
                    text = content[snapped..end].to_string();
                    start = snapped;
                }
                if let Some(opener) = opener {
                    text = format!("{opener}\n{text}");
                }
            }
            if exact {
                previous_end = previous_end.max(end);
            }
            let text = if decode {
                decode_entities_where(&text, decode_in_code).into_owned()
            } else {
                text
            };
            // The core keeps page ranges only for paged formats; a splitter may report the page a
            // heading fell on for a text format, and storing it would differ from the built-in
            // path's blob.
            let pages = paged
                .then(|| meta.first_page.map(|first| (first, meta.last_page.unwrap_or(first))))
                .flatten();
            ExtractedChunk {
                text,
                source: serde_json::to_value(chunk.chunk_type)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string)),
                byte_start: u32::try_from(start).unwrap_or(u32::MAX),
                byte_end: u32::try_from(end).unwrap_or(u32::MAX),
                line_start: None,
                line_end: None,
                section: chunk.metadata.heading_path.clone(),
                page_start: pages.map(|pages| pages.0),
                page_end: pages.map(|pages| pages.1),
            }
        })
        .collect();
    // The lines a chunk covers are located in the source, exactly as the core locates them; when
    // the renderer rewrote the text, the located span of whole source lines is what a reader can
    // seek to, so the byte span follows it.
    if let Some(source) = source {
        let rewritten = source != content;
        let located = locate_chunks(source, out.iter().map(|chunk| chunk.text.as_str()));
        for (chunk, at) in out.iter_mut().zip(located) {
            let Some(at) = at else { continue };
            chunk.line_start = Some(at.lines.0);
            chunk.line_end = Some(at.lines.1);
            if rewritten {
                chunk.byte_start = u32::try_from(at.bytes.0).unwrap_or(u32::MAX);
                chunk.byte_end = u32::try_from(at.bytes.1).unwrap_or(u32::MAX);
            }
        }
    }
    out
}

/// Chunking of a text-like file that is not its own UTF-8 text: the linear chunker over xberg's
/// decoded text, as the core's fallback does.
fn linear_spans(text: &str, max_chars: usize, overlap: usize) -> Vec<(usize, usize)> {
    let max_chars = max_chars.max(1);
    let overlap = overlap.min(max_chars.saturating_sub(1));
    let mut spans = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let rest = &text[start..];
        let window_end = rest
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(i, _)| start + i);
        let mut end = window_end;
        if window_end < text.len() {
            let window = &text[start..window_end];
            let half = window.len() / 2;
            let break_at = window.rfind('\n').map(|i| i + 1).filter(|&i| i > half).or_else(|| {
                window
                    .char_indices()
                    .rev()
                    .find(|(i, c)| c.is_whitespace() && i + c.len_utf8() > half)
                    .map(|(i, c)| i + c.len_utf8())
            });
            if let Some(offset) = break_at {
                end = start + offset;
            }
        }
        if !text[start..end].trim().is_empty() {
            spans.push((start, end));
        }
        if end >= text.len() {
            break;
        }
        let next = text[start..end]
            .char_indices()
            .rev()
            .nth(overlap.saturating_sub(1))
            .map_or(end, |(i, _)| start + i);
        start = if overlap == 0 || next <= start {
            end
        } else {
            boundary_at_or_after(text, next, end)
        };
    }
    spans
}

/// The first line start, else the first word start, in `text[at..limit]`; `limit` when there is
/// neither.
fn boundary_at_or_after(text: &str, at: usize, limit: usize) -> usize {
    if at == 0 || text.as_bytes().get(at - 1) == Some(&b'\n') {
        return at;
    }
    let window = &text[at..limit];
    if let Some(newline) = window.find('\n') {
        return at + newline + 1;
    }
    let before = text[..at].chars().next_back();
    if !before.is_some_and(char::is_alphanumeric) {
        return at;
    }
    window
        .char_indices()
        .find(|(_, c)| c.is_whitespace())
        .map_or(at, |(i, _)| at + i)
}

/// Bytes of source a lookup may search past its window, as a multiple of the source's length.
const SOURCE_LINES_SPILL_FACTOR: usize = 4;

/// Chunk lines tried, from each end, to find where a chunk starts and where it ends.
const LOOKUP_LINES: usize = 2;

/// A shorter run of plain text than this does not locate a line: it recurs too often.
const MIN_FRAGMENT: usize = 12;

/// The longest run of plain text a fragment lookup searches for.
const MAX_FRAGMENT: usize = 64;

/// `source` with every run of whitespace written as one space, and the offset in it at which each
/// source line starts. The extractor rewraps text (a soft-wrapped Markdown paragraph becomes one
/// line), so lines are matched with their whitespace collapsed.
struct Collapsed {
    text: Vec<u8>,
    line_marks: Vec<usize>,
    /// For each byte of `text`, the offset of the source byte it stands for (the first of a
    /// collapsed run of whitespace), saturating at `u32::MAX`.
    origin: Vec<u32>,
    /// The offset in the source at which each line starts, in order, the first being 0.
    line_starts: Vec<usize>,
}

impl Collapsed {
    fn of(source: &str) -> Self {
        let mut text = Vec::with_capacity(source.len());
        let mut origin = Vec::with_capacity(source.len());
        let mut line_marks = vec![0];
        let mut line_starts = vec![0];
        let mut in_space = false;
        for (at, &byte) in source.as_bytes().iter().enumerate() {
            if byte.is_ascii_whitespace() {
                if !in_space {
                    text.push(b' ');
                    origin.push(u32::try_from(at).unwrap_or(u32::MAX));
                    in_space = true;
                }
                if byte == b'\n' {
                    line_marks.push(text.len());
                    line_starts.push(at + 1);
                }
            } else {
                text.push(byte);
                origin.push(u32::try_from(at).unwrap_or(u32::MAX));
                in_space = false;
            }
        }
        Self {
            text,
            line_marks,
            origin,
            line_starts,
        }
    }

    /// The span of whole source lines, as byte offsets into `source`, that holds the collapsed
    /// bytes `first..=last`: from the start of the line of `first` to the end of the line of `last`
    /// (without its line break).
    fn source_span(&self, source: &[u8], first: usize, last: usize) -> (usize, usize) {
        let origin = |at: usize| self.origin.get(at).map_or(source.len(), |&offset| offset as usize);
        let from = origin(first).min(source.len());
        let from = self.line_starts[self.line_starts.partition_point(|&start| start <= from) - 1];
        let at = origin(last).min(source.len());
        let to = self
            .line_starts
            .get(self.line_starts.partition_point(|&start| start <= at))
            .map_or(source.len(), |&next| next - 1);
        let to = if to > from && source[to - 1] == b'\r' {
            to - 1
        } else {
            to
        };
        (from, to)
    }

    /// The 1-based source line of the byte at `offset` of the collapsed text.
    fn line_of(&self, offset: usize) -> u32 {
        u32::try_from(self.line_marks.partition_point(|&mark| mark <= offset)).unwrap_or(u32::MAX)
    }
}

/// `text` with its whitespace collapsed as [`Collapsed`] does, and trimmed.
fn collapse(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// A run of plain text in `line` that the extractor's rewriting leaves alone: the line without its
/// list, quote, heading or table marker, cut at the first (or, `from_end`, the last) markup
/// character, whitespace collapsed, at most [`MAX_FRAGMENT`] bytes. `None` when no such run is long
/// enough to locate the line.
fn plain_fragment(line: &str, from_end: bool) -> Option<String> {
    let line = line.trim_start_matches(['#', '>', '*', '-', '+', '|', ' ', '\t']);
    let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let line = if digits.len() < line.len() {
        digits.strip_prefix(['.', ')']).unwrap_or(line)
    } else {
        line
    };
    let markup = |c: char| {
        matches!(
            c,
            '*' | '_' | '`' | '[' | ']' | '(' | ')' | '|' | '<' | '>' | '&' | '\\' | '~'
        )
    };
    let mut runs = line.split(markup).map(collapse).filter(|run| run.len() >= MIN_FRAGMENT);
    let run = if from_end { runs.next_back()? } else { runs.next()? };
    if run.len() <= MAX_FRAGMENT {
        return Some(run);
    }
    let cut = if from_end {
        let mut at = run.len() - MAX_FRAGMENT;
        while !run.is_char_boundary(at) {
            at += 1;
        }
        run[at..].to_string()
    } else {
        let mut at = MAX_FRAGMENT;
        while !run.is_char_boundary(at) {
            at -= 1;
        }
        run[..at].to_string()
    };
    Some(cut)
}

/// What to search for to find `line`: the line itself, whitespace collapsed, then a plain fragment
/// of it.
fn needles(line: &str, from_end: bool) -> impl Iterator<Item = String> {
    std::iter::once(collapse(line)).chain(plain_fragment(line, from_end))
}

/// Where a chunk sits in its source: its 1-based lines, and the byte span of those whole lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SourceSpan {
    lines: (u32, u32),
    bytes: (usize, usize),
}

/// Each chunk's byte span in `source` and the lines it covers. A chunk's line is looked for in a window
/// after the previous match sized by the chunk; past the window only while a whole-run budget of
/// [`SOURCE_LINES_SPILL_FACTOR`] times the source lasts. Without the bound a chunk whose line is
/// absent searched to the end of the source, once per chunk: an extractor that reflows a
/// multi-megabyte log into one line made the lookup quadratic and the scan minutes long.
///
/// A chunk starts at the first of its first [`LOOKUP_LINES`] lines found and ends at the last of
/// its last ones, each tried whole and then by a plain fragment, whitespace collapsed on both sides.
fn locate_chunks<'a>(source: &str, chunks: impl IntoIterator<Item = &'a str>) -> Vec<Option<SourceSpan>> {
    let collapsed = Collapsed::of(source);
    let bytes = collapsed.text.as_slice();
    let mut spill_left = source.len().saturating_mul(SOURCE_LINES_SPILL_FACTOR);
    let mut searched = 0usize;
    let mut find = |from: usize, needle: &str, window: usize, spill: bool| -> Option<usize> {
        if needle.is_empty() || from >= bytes.len() {
            return None;
        }
        let near_end = from.saturating_add(window).min(bytes.len());
        searched += near_end - from;
        if let Some(i) = memchr::memmem::find(&bytes[from..near_end], needle.as_bytes()) {
            return Some(from + i);
        }
        let rest = bytes.len() - near_end;
        if !spill || near_end == bytes.len() || rest > spill_left {
            return None;
        }
        spill_left -= rest;
        searched += rest;
        // Back up so a match straddling the window's end is found.
        let resume = near_end.saturating_sub(needle.len()).max(from);
        memchr::memmem::find(&bytes[resume..], needle.as_bytes()).map(|i| resume + i)
    };
    let mut cursor = 0;
    let mut locate = |chunk: &str| -> Option<SourceSpan> {
        let window = chunk.len().saturating_mul(8).saturating_add(4096);
        let distinctive: Vec<&str> = chunk
            .lines()
            .map(str::trim)
            .filter(|line| is_distinctive(line))
            .collect();
        let start = distinctive
            .iter()
            .take(LOOKUP_LINES)
            .find_map(|line| needles(line, false).find_map(|needle| find(cursor, &needle, window, true)))?;
        let end = distinctive
            .iter()
            .rev()
            .take(LOOKUP_LINES)
            .find_map(|line| {
                needles(line, true).find_map(|needle| find(start, &needle, window, false).map(|i| i + needle.len()))
            })
            .unwrap_or(start + 1);
        cursor = start;
        let last = end.saturating_sub(1).max(start);
        Some(SourceSpan {
            lines: (collapsed.line_of(start), collapsed.line_of(last)),
            bytes: collapsed.source_span(source.as_bytes(), start, last),
        })
    };
    let mut lines = Vec::new();
    for chunk in chunks {
        lines.push(locate(chunk));
    }
    let _ = searched;
    lines
}

/// Whether `line` can locate a chunk in its source: long enough, and not a fence, a rule or a
/// table's delimiter row, which repeat throughout a document.
fn is_distinctive(line: &str) -> bool {
    line.len() >= 3
        && !line
            .chars()
            .all(|c| matches!(c, '`' | '~' | '-' | '*' | '_' | '=' | '#' | '|' | ':' | ' '))
}

/// Whether chunks of `mime` are Markdown text, in which an entity or a backslash escape can stand
/// in prose. Mirrors the core's MIME grouping for the formats this component covers.
fn decodes_entities(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    !(mime.starts_with("text/") && !mime.contains("markdown") && !mime.contains("mdx"))
}

/// `text` with HTML entities decoded outside code: fenced blocks, indented code and inline code
/// spans keep theirs. One pass. Borrowed when nothing changes.
fn decode_entities_where(text: &str, in_code: bool) -> std::borrow::Cow<'_, str> {
    if !text.contains(['&', '\u{a0}', '\u{ad}', '\\']) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if in_code && !closes_fence(trimmed, open) {
                decode_span(line, &mut out, false);
            } else {
                out.push_str(line);
            }
            if closes_fence(trimmed, open) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = opens_fence(trimmed) {
            fence = Some(open);
            out.push_str(line);
            continue;
        }
        if in_code {
            decode_span(line, &mut out, false);
            continue;
        }
        if line.starts_with("    ") || line.starts_with('\t') {
            out.push_str(line);
            continue;
        }
        decode_prose_line(line, &mut out);
    }
    if out == text {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(out)
    }
}

fn opens_fence(line: &str) -> Option<(char, usize)> {
    let first = line.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let run = line.chars().take_while(|c| *c == first).count();
    (run >= 3).then_some((first, run))
}

fn closes_fence(line: &str, (fence, len): (char, usize)) -> bool {
    let run = line.chars().take_while(|c| *c == fence).count();
    run >= len && line[run * fence.len_utf8()..].trim().is_empty()
}

fn decode_prose_line(line: &str, out: &mut String) {
    let mut rest = line;
    while let Some(tick) = rest.find('`') {
        decode_span(&rest[..tick], out, true);
        let after = &rest[tick..];
        let run = after.chars().take_while(|c| *c == '`').count();
        let closing = "`".repeat(run);
        match after[run..].find(&closing) {
            Some(end) => {
                let span_end = run + end + run;
                out.push_str(&after[..span_end]);
                rest = &after[span_end..];
            }
            None => {
                out.push_str(after);
                return;
            }
        }
    }
    decode_span(rest, out, true);
}

fn decode_span(span: &str, out: &mut String, unescape: bool) {
    let mut rest = span;
    while let Some(amp) = rest.find(['&', '\u{a0}', '\u{ad}', '\\']) {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let ch = tail.chars().next().unwrap_or('&');
        if ch == '\\' {
            match tail[1..].chars().next() {
                Some(next) if unescape && next.is_ascii_punctuation() => {
                    out.push(next);
                    rest = &tail[1 + next.len_utf8()..];
                }
                _ => {
                    out.push('\\');
                    rest = &tail[1..];
                }
            }
            continue;
        }
        if ch == '\u{a0}' {
            out.push(' ');
            rest = &tail[ch.len_utf8()..];
            continue;
        }
        if ch == '\u{ad}' {
            rest = &tail[ch.len_utf8()..];
            continue;
        }
        match entity(tail) {
            Some((decoded, len)) => {
                out.push(decoded);
                rest = &tail[len..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
}

/// Whether `text` contains an entity this module decodes.
fn has_entity(text: &str) -> bool {
    text.match_indices('&').any(|(at, _)| entity(&text[at..]).is_some())
}

fn entity(s: &str) -> Option<(char, usize)> {
    let end = s[1..].find(';')? + 1;
    if end > 12 {
        return None;
    }
    let name = &s[1..end];
    let decoded = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        "nbsp" => ' ',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        "trade" => '\u{2122}',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code).filter(|c| *c != '\0')?
        }
    };
    Some((decoded, end + 1))
}

/// Where the fenced blocks of `content` are: `(open line start, open line end, close line end)`.
fn fenced_blocks(content: &str) -> Vec<(usize, usize, usize)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, usize, (char, usize))> = None;
    let mut at = 0;
    for line in content.split_inclusive('\n') {
        let end = at + line.len();
        let trimmed = line.trim_start();
        match open {
            Some((start, open_end, fence)) if closes_fence(trimmed, fence) => {
                blocks.push((start, open_end, end));
                open = None;
            }
            Some(_) => {}
            None => {
                if let Some(fence) = opens_fence(trimmed) {
                    open = Some((at, end, fence));
                }
            }
        }
        at = end;
    }
    if let Some((start, open_end, _)) = open {
        blocks.push((start, open_end, content.len()));
    }
    blocks
}

/// Where chunk `start` should begin, given that everything before `previous_end` is already in the
/// previous chunk, plus a fence line to put in front when the chunk must reopen a block.
fn snap_start<'a>(
    content: &'a str,
    blocks: &[(usize, usize, usize)],
    start: usize,
    previous_end: usize,
) -> (usize, Option<&'a str>) {
    let candidate = blocks.get(blocks.partition_point(|&(_, _, close_end)| close_end <= start));
    if let Some(&(open_start, open_end, close_end)) = candidate
        .filter(|&&(open_start, open_end, close_end)| open_start < start && start < close_end && start >= open_end)
    {
        if close_end <= previous_end {
            return (close_end.min(content.len()), None);
        }
        let opener = content[open_start..open_end].trim_end_matches(['\n', '\r']);
        return (start, Some(opener));
    }
    if start >= previous_end || start == 0 || content.as_bytes().get(start - 1) == Some(&b'\n') {
        return (start, None);
    }
    let Some(window) = content.get(start..previous_end) else {
        return (start, None);
    };
    if let Some(newline) = window.find('\n') {
        return (start + newline + 1, None);
    }
    let prev = content[..start].chars().next_back();
    let next = content[start..].chars().next();
    if prev.is_some_and(char::is_alphanumeric)
        && next.is_some_and(char::is_alphanumeric)
        && let Some(space) = window.find(char::is_whitespace)
    {
        let after = start + space;
        let skip = content[after..]
            .chars()
            .take_while(|c| c.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        return ((after + skip).min(previous_end), None);
    }
    (start, None)
}
