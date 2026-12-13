//! SCIP symbol strings: locals, and the last descriptor of a global symbol.
//!
//! A global symbol is `<scheme> <manager> <package> <version> <descriptors>`, with a literal space
//! inside a field written as two spaces. The descriptors are a sequence of `name` plus a suffix:
//! `/` namespace, `#` type, `.` term, `:` meta, `!` macro, `(disambiguator).` method, and the
//! bracketed `[name]` type parameter and `(name)` parameter. A name is an identifier or a
//! backtick-quoted string with a doubled backtick for a literal one.
//!
//! The freshness check compares the text at a definition with its symbol's last descriptor name, so
//! the parse returns only that.

/// What the last descriptor of a symbol is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorKind {
    Namespace,
    Type,
    Term,
    Method,
    TypeParameter,
    Parameter,
    Meta,
    Macro,
}

impl DescriptorKind {
    /// Whether the descriptor's name is spelled at its definition, so the text there can be checked.
    /// A namespace or a meta descriptor names a package or a synthetic member, which an indexer
    /// anchors on a clause or on nothing.
    pub fn is_spelled_in_source(self) -> bool {
        !matches!(self, Self::Namespace | Self::Meta)
    }
}

/// Whether `symbol` is document-local (`local <id>`).
pub fn is_local(symbol: &str) -> bool {
    symbol.starts_with("local ")
}

/// The descriptors part of a global symbol: what follows its fourth unescaped space.
fn descriptors(symbol: &str) -> Option<&str> {
    let bytes = symbol.as_bytes();
    let (mut spaces, mut at) = (0, 0);
    while at < bytes.len() {
        if bytes[at] == b' ' {
            if bytes.get(at + 1) == Some(&b' ') {
                at += 2;
                continue;
            }
            spaces += 1;
            if spaces == 4 {
                return symbol.get(at + 1..);
            }
        }
        at += 1;
    }
    None
}

/// The name and kind of the last descriptor of a global `symbol`; `None` for a local, an empty or a
/// malformed one.
pub fn last_descriptor(symbol: &str) -> Option<(String, DescriptorKind)> {
    if is_local(symbol) {
        return None;
    }
    let mut rest = descriptors(symbol)?;
    let mut last = None;
    while !rest.is_empty() {
        let (name, kind, tail) = next_descriptor(rest)?;
        last = Some((name, kind));
        rest = tail;
    }
    last
}

fn next_descriptor(input: &str) -> Option<(String, DescriptorKind, &str)> {
    if let Some(inner) = input.strip_prefix('[') {
        let (name, tail) = inner.split_once(']')?;
        return Some((name.to_string(), DescriptorKind::TypeParameter, tail));
    }
    if let Some(inner) = input.strip_prefix('(') {
        let (name, tail) = inner.split_once(')')?;
        return Some((name.to_string(), DescriptorKind::Parameter, tail));
    }
    let (name, after) = read_name(input)?;
    let mut chars = after.chars();
    let suffix = chars.next()?;
    let tail = chars.as_str();
    let simple = |kind| Some((name.clone(), kind, tail));
    match suffix {
        '/' => simple(DescriptorKind::Namespace),
        '#' => simple(DescriptorKind::Type),
        '.' => simple(DescriptorKind::Term),
        ':' => simple(DescriptorKind::Meta),
        '!' => simple(DescriptorKind::Macro),
        '(' => {
            let (_disambiguator, after_paren) = tail.split_once(')')?;
            let after_dot = after_paren.strip_prefix('.')?;
            Some((name, DescriptorKind::Method, after_dot))
        }
        _ => None,
    }
}

/// A descriptor name at the start of `input` and what follows it.
fn read_name(input: &str) -> Option<(String, &str)> {
    if let Some(quoted) = input.strip_prefix('`') {
        let mut name = String::new();
        let mut chars = quoted.char_indices();
        while let Some((at, ch)) = chars.next() {
            if ch != '`' {
                name.push(ch);
                continue;
            }
            match quoted[at + 1..].strip_prefix('`') {
                Some(_) => {
                    name.push('`');
                    chars.next();
                }
                None => return Some((name, &quoted[at + 1..])),
            }
        }
        return None;
    }
    let end = input
        .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '+' | '-' | '$')))
        .unwrap_or(input.len());
    (end > 0).then(|| (input[..end].to_string(), &input[end..]))
}

#[cfg(test)]
#[path = "symbol_tests.rs"]
mod tests;
