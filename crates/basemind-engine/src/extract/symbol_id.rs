//! Where a symbol sits in its file and how it is named across tools, revisions and processes.
//!
//! [`assign_scopes`] fills each symbol's container and qualified name from the byte ranges of the
//! outline. [`symbol_ids`] derives a stable id per symbol from the identity key
//! `(language, qualified name, kind, normalised parameter signature)`.

use std::cmp::Reverse;

use ahash::AHashMap;

use super::{Symbol, SymbolKind};
use crate::engine::types::code::kind_to_str;
use crate::lang::LangId;

/// Languages that do not write parameter types: their identity counts parameters instead.
const DYNAMIC_LANGUAGES: &[&str] = &["python", "javascript", "ruby", "lua", "php", "bash", "starlark"];

/// Hex characters of a symbol id: the first 16 bytes of a blake3 digest.
const ID_HEX_LEN: usize = 32;

/// Set `container` and `qualified_name` on every symbol: its container is the nearest symbol whose
/// byte range holds its own, and its qualified name is the container's qualified name and its own,
/// joined by `::` for Rust and `.` otherwise. A qualified name the extractor already wrote (a SQL
/// object's `schema.table`) stands in for the symbol's own name.
pub(super) fn assign_scopes(lang: LangId, symbols: &mut [Symbol]) {
    let separator = if lang == "rust" { "::" } else { "." };
    let mut order: Vec<usize> = (0..symbols.len()).collect();
    order.sort_by_key(|&i| (symbols[i].start_byte, Reverse(symbols[i].end_byte)));
    let mut open: Vec<usize> = Vec::new();
    for i in order {
        while let Some(&top) = open.last() {
            if symbols[top].end_byte > symbols[i].start_byte {
                break;
            }
            open.pop();
        }
        let container = open.iter().rev().copied().find(|&top| {
            let (outer, inner) = (&symbols[top], &symbols[i]);
            inner.end_byte <= outer.end_byte && (inner.start_byte, inner.end_byte) != (outer.start_byte, outer.end_byte)
        });
        let own = symbols[i]
            .scope
            .qualified_name
            .take()
            .unwrap_or_else(|| symbols[i].name.clone());
        let qualified = match container {
            Some(top) => {
                let outer = &symbols[top];
                let prefix = outer.scope.qualified_name.as_deref().unwrap_or(&outer.name);
                format!("{prefix}{separator}{own}")
            }
            None => own,
        };
        symbols[i].scope.container = container.map(|top| top as u32);
        symbols[i].scope.qualified_name = Some(qualified);
        open.push(i);
    }
}

/// The stable id of each symbol of one file, in the order of `symbols`: 32 hex characters, the first
/// 16 bytes of blake3 over the identity key. A parameter's name never counts, so renaming one keeps
/// the id; changing a parameter's type (a typed language) or the parameter count (a dynamic one)
/// changes it. Symbols with an equal key are told apart by their order among them.
pub fn symbol_ids(language: &str, symbols: &[Symbol]) -> Vec<String> {
    let mut seen: AHashMap<String, u32> = AHashMap::with_capacity(symbols.len());
    symbols
        .iter()
        .map(|symbol| {
            let key = identity_key(language, symbol);
            let ordinal = seen.entry(key.clone()).or_insert(0);
            let digest = blake3::hash(format!("{key}\0{ordinal}").as_bytes());
            *ordinal += 1;
            digest.to_hex().as_str()[..ID_HEX_LEN].to_string()
        })
        .collect()
}

fn identity_key(language: &str, symbol: &Symbol) -> String {
    let qualified = symbol.scope.qualified_name.as_deref().unwrap_or(&symbol.name);
    format!(
        "{language}\0{qualified}\0{}\0{}",
        kind_to_str(symbol.kind),
        params_key(language, symbol)
    )
}

/// The normalised parameter signature of a callable symbol; empty for any other symbol.
fn params_key(language: &str, symbol: &Symbol) -> String {
    let callable = matches!(
        symbol.kind,
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Constructor | SymbolKind::Getter | SymbolKind::Setter
    );
    let quotes = quote_chars(language);
    let Some(params) = callable
        .then_some(symbol.signature.as_deref())
        .flatten()
        .and_then(|signature| parameter_list(signature, &symbol.name, quotes))
    else {
        return String::new();
    };
    let params = split_parameters(params, quotes);
    if DYNAMIC_LANGUAGES.contains(&language) {
        return format!("#{}", params.len());
    }
    parameter_types(language, &params).join(",")
}

/// The characters that open a string literal in `language`. A Rust `'` starts a lifetime, not a
/// string.
fn quote_chars(language: &str) -> &'static [char] {
    if language == "rust" { &['"'] } else { &['"', '\'', '`'] }
}

/// The characters of `text` outside string literals, with their byte offsets: a quoted delimiter
/// neither closes a bracket nor splits a parameter. A backslash escapes the character after it.
fn code_chars<'a>(text: &'a str, quotes: &'a [char]) -> impl Iterator<Item = (usize, char)> + 'a {
    let (mut open, mut escaped) = (None::<char>, false);
    text.char_indices().filter(move |&(_, c)| match open {
        Some(quote) => {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == quote {
                open = None;
            }
            false
        }
        None if quotes.contains(&c) => {
            open = Some(c);
            false
        }
        None => true,
    })
}

/// The text between the parentheses of the symbol's own parameter list: the first `(` after its
/// name that is not inside a generic parameter list (`<F: Fn(i32)>`).
fn parameter_list<'a>(signature: &'a str, name: &str, quotes: &[char]) -> Option<&'a str> {
    let after_name = signature.find(name).map_or(0, |at| at + name.len());
    let tail = &signature[after_name..];
    let (mut angle, mut previous) = (0usize, ' ');
    let mut open = None;
    for (offset, c) in code_chars(tail, quotes) {
        match c {
            '<' => angle += 1,
            '>' if !matches!(previous, '-' | '=') => angle = angle.saturating_sub(1),
            '(' if angle == 0 => {
                open = Some(after_name + offset);
                break;
            }
            _ => {}
        }
        previous = c;
    }
    let open = open?;
    let mut depth = 0usize;
    for (offset, c) in code_chars(&signature[open..], quotes) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&signature[open + 1..open + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// The parameters of a list, split at the commas outside any bracket or string. A `>` after `-` or
/// `=` is an arrow, not a closing angle bracket.
fn split_parameters<'a>(list: &'a str, quotes: &[char]) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let (mut depth, mut start, mut previous) = (0usize, 0usize, ' ');
    for (at, c) in code_chars(list, quotes) {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '>' if !matches!(previous, '-' | '=') => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(list[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
        previous = c;
    }
    parts.push(list[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

/// The type of each parameter, whitespace removed; the names are dropped.
fn parameter_types(language: &str, params: &[&str]) -> Vec<String> {
    if language == "go" {
        return go_parameter_types(params);
    }
    params.iter().map(|param| parameter_type(language, param)).collect()
}

/// Go lets consecutive parameters share a type: in `a, b int` the name `a` takes the type of the
/// typed entry after it. A list whose entries are all bare is a list of types.
fn go_parameter_types(params: &[&str]) -> Vec<String> {
    let typed = |param: &str| {
        param
            .split_once(char::is_whitespace)
            .filter(|(name, _)| name.chars().all(|c| c.is_alphanumeric() || c == '_'))
            .map(|(_, ty)| ty.split_whitespace().collect::<String>())
    };
    if params.iter().all(|param| typed(param).is_none()) {
        return params.iter().map(|param| param.split_whitespace().collect()).collect();
    }
    let mut shared = String::new();
    let mut types: Vec<String> = params
        .iter()
        .rev()
        .map(|param| {
            if let Some(ty) = typed(param) {
                shared = ty;
            }
            shared.clone()
        })
        .collect();
    types.reverse();
    types
}

/// `param` without a trailing `= initializer`: the first `=` outside any bracket or string that is
/// not part of an arrow (`=>`).
fn without_initializer(param: &str) -> &str {
    let (mut depth, mut previous) = (0usize, ' ');
    for (at, c) in code_chars(param, quote_chars("typescript")) {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '>' if !matches!(previous, '-' | '=') => depth = depth.saturating_sub(1),
            '=' if depth == 0 && !param[at + 1..].starts_with('>') => return param[..at].trim_end(),
            _ => {}
        }
        previous = c;
    }
    param
}

/// One parameter reduced to its type, with whitespace removed; the name is dropped.
fn parameter_type(language: &str, param: &str) -> String {
    let ty = match language {
        "rust" => param.split_once(':').map_or(param, |(_, ty)| ty),
        "typescript" | "tsx" => without_initializer(param).split_once(':').map_or("_", |(_, ty)| ty),
        _ => param.rsplit_once(char::is_whitespace).map_or(param, |(ty, _)| ty),
    };
    ty.split_whitespace().collect()
}
