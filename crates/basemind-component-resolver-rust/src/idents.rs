//! The identifier tokens of a Rust source file: the positions the engine is asked about when a
//! whole file is resolved.
//!
//! This is not a parser. It only has to tell identifiers from the text that merely looks like them:
//! comments, string and character literals, lifetimes, numbers and keywords. A token it takes for an
//! identifier that is none is harmless, since the engine answers "nothing" for it.

use std::ops::Range;

/// Words the engine never resolves to a definition.
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static",
    "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
];

/// The byte ranges of the identifiers in `source`, in order.
#[must_use]
pub fn identifiers(source: &str) -> Vec<Range<usize>> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        at = match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => line_end(bytes, at),
            b'/' if bytes.get(at + 1) == Some(&b'*') => block_comment_end(bytes, at),
            b'"' => string_end(bytes, at + 1),
            b'\'' => quote_end(bytes, at),
            byte if byte.is_ascii_digit() => number_end(bytes, at),
            byte if is_start(byte) && source.is_char_boundary(at) => {
                let end = word_end(source, at);
                if let Some(range) = literal_prefix(bytes, at, end) {
                    range
                } else {
                    if !KEYWORDS.contains(&&source[at..end]) {
                        found.push(at..end);
                    }
                    end
                }
            }
            _ => at + 1,
        };
    }
    found
}

fn is_start(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphabetic() || byte >= 0x80
}

fn is_continue(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit()
}

fn word_end(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut end = start;
    while end < bytes.len() && is_continue(bytes[end]) {
        end += 1;
    }
    end
}

fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |offset| from + offset)
}

/// The end of a (nested) block comment starting at `from`.
fn block_comment_end(bytes: &[u8], from: usize) -> usize {
    let mut depth = 0usize;
    let mut at = from;
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                at += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The end of a string whose opening quote precedes `from`.
fn string_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The end of a character literal at `from`, or of a lifetime's tick and name.
fn quote_end(bytes: &[u8], from: usize) -> usize {
    if bytes.get(from + 1) == Some(&b'\\') {
        return bytes
            .get(from + 3..)
            .and_then(|rest| rest.iter().position(|byte| *byte == b'\''))
            .map_or(bytes.len(), |offset| from + 3 + offset + 1);
    }
    let width = bytes.get(from + 1).map_or(1, |lead| utf8_width(*lead));
    if bytes.get(from + 1 + width) == Some(&b'\'') {
        return from + 2 + width;
    }
    let mut end = from + 1;
    while end < bytes.len() && is_continue(bytes[end]) {
        end += 1;
    }
    end.max(from + 1)
}

fn utf8_width(lead: u8) -> usize {
    match lead {
        0xF0..=0xF7 => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

fn number_end(bytes: &[u8], from: usize) -> usize {
    let mut end = from;
    while end < bytes.len() && (is_continue(bytes[end]) || (bytes[end] == b'.' && bytes.get(end + 1) != Some(&b'.'))) {
        end += 1;
    }
    end
}

/// The end of a string literal that the word `bytes[start..word_end]` prefixes (`b"…"`, `r"…"`,
/// `r#"…"#`, `br"…"`), or `None` when the word is an identifier.
fn literal_prefix(bytes: &[u8], start: usize, word_end: usize) -> Option<usize> {
    let word = &bytes[start..word_end];
    if !matches!(word, b"b" | b"r" | b"br" | b"c" | b"cr") {
        return None;
    }
    let raw = word.ends_with(b"r");
    let mut hashes = 0;
    let mut at = word_end;
    if raw {
        while bytes.get(at) == Some(&b'#') {
            hashes += 1;
            at += 1;
        }
    }
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    if !raw {
        return Some(string_end(bytes, at + 1));
    }
    let closer: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
    let body = &bytes[at + 1..];
    Some(
        body.windows(closer.len())
            .position(|window| window == closer.as_slice())
            .map_or(bytes.len(), |offset| at + 1 + offset + closer.len()),
    )
}

#[cfg(test)]
#[path = "idents_tests.rs"]
mod tests;
