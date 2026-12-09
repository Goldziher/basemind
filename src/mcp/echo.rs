//! Bounded quoting of caller-supplied text in error messages and prompt templates.
//!
//! An error that names the offending argument must not carry the whole of it back: a 1 MB `pattern`
//! echoed through `{:?}` and a second formatting layer came back as a 1-3 MB message (issue #893).
//! [`bounded`] cuts one value, and [`bounded_message`] is the backstop for a message assembled from
//! text this module never saw, such as an engine error quoting a path or a revision.

use std::borrow::Cow;

/// The most bytes of one echoed value a message keeps.
pub(super) const ECHO_MAX_BYTES: usize = 256;

/// The most bytes a failure message keeps in total.
pub(super) const MESSAGE_MAX_BYTES: usize = 4096;

/// Appended where text was cut.
const ELLIPSIS: char = '…';

/// `text` cut to at most [`ECHO_MAX_BYTES`] bytes on a character boundary, with an ellipsis where it
/// was cut. Text that fits is returned as it is.
pub(super) fn bounded(text: &str) -> Cow<'_, str> {
    cut(text, ECHO_MAX_BYTES)
}

/// `message` with every unbroken run of non-whitespace longer than [`ECHO_MAX_BYTES`] cut as
/// [`bounded`] cuts a value, and the whole cut to [`MESSAGE_MAX_BYTES`]. A message that is already
/// within both bounds is returned unchanged.
pub(super) fn bounded_message(message: String) -> String {
    if message.len() <= ECHO_MAX_BYTES {
        return message;
    }
    let mut out = String::with_capacity(message.len().min(MESSAGE_MAX_BYTES + ELLIPSIS.len_utf8()));
    let mut run_start: Option<usize> = None;
    for (index, ch) in message.char_indices() {
        match (ch.is_whitespace(), run_start) {
            (false, None) => run_start = Some(index),
            (true, Some(start)) => {
                out.push_str(&bounded(&message[start..index]));
                out.push(ch);
                run_start = None;
            }
            (true, None) => out.push(ch),
            (false, Some(_)) => {}
        }
        if out.len() > MESSAGE_MAX_BYTES {
            break;
        }
    }
    if let Some(start) = run_start {
        out.push_str(&bounded(&message[start..]));
    }
    cut(&out, MESSAGE_MAX_BYTES).into_owned()
}

fn cut(text: &str, max: usize) -> Cow<'_, str> {
    if text.len() <= max {
        return Cow::Borrowed(text);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + ELLIPSIS.len_utf8());
    out.push_str(&text[..end]);
    out.push(ELLIPSIS);
    Cow::Owned(out)
}

#[cfg(test)]
#[path = "echo_tests.rs"]
mod tests;
