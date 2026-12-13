//! Where in a source file a `use` path is spelled, so the engine can be asked what its last
//! segment names.

/// The byte offset of the last character of `specifier` in the first `use` declaration of `source`
/// that spells exactly that path, or `None` when no declaration does.
///
/// A path matches when `use` (with any visibility before it) precedes it and no identifier
/// character or `::` follows it: `a::b` is not found inside `use a::b::c;`. A path written inside
/// a braced group (`use a::{b, c};`) is not found, so the caller's lookup misses and the host's
/// built-in resolution answers.
#[must_use]
pub fn locate(source: &str, specifier: &str) -> Option<usize> {
    let last = specifier.chars().next_back().filter(|ch| is_ident(*ch))?;
    source
        .match_indices(specifier)
        .find(|(start, _)| follows_use(&source[..*start]) && ends_path(&source[start + specifier.len()..]))
        .map(|(start, _)| start + specifier.len() - last.len_utf8())
}

fn is_ident(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Whether `before` ends with the `use` keyword, not the tail of a longer word.
fn follows_use(before: &str) -> bool {
    let Some(head) = before.trim_end().strip_suffix("use") else {
        return false;
    };
    !head.chars().next_back().is_some_and(is_ident) && before.ends_with(char::is_whitespace)
}

/// Whether `after` ends the path: the next character continues neither an identifier nor a deeper
/// `::` segment.
fn ends_path(after: &str) -> bool {
    match after.chars().next() {
        None => true,
        Some(ch) => !is_ident(ch) && ch != ':',
    }
}

#[cfg(test)]
#[path = "locate_tests.rs"]
mod tests;
