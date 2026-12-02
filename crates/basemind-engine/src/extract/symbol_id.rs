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
        let container = open.last().copied().filter(|&top| {
            let (outer, inner) = (&symbols[top], &symbols[i]);
            inner.end_byte <= outer.end_byte && (inner.start_byte, inner.end_byte) != (outer.start_byte, outer.end_byte)
        });
        let own = symbols[i].scope.qualified_name.take().unwrap_or_else(|| symbols[i].name.clone());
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
    let Some(params) = callable
        .then(|| symbol.signature.as_deref())
        .flatten()
        .and_then(|signature| parameter_list(signature, &symbol.name))
    else {
        return String::new();
    };
    let params = split_parameters(params);
    if DYNAMIC_LANGUAGES.contains(&language) {
        return format!("#{}", params.len());
    }
    params
        .iter()
        .map(|param| parameter_type(language, param))
        .collect::<Vec<_>>()
        .join(",")
}

/// The text between the parentheses that follow the symbol's name in its signature.
fn parameter_list<'a>(signature: &'a str, name: &str) -> Option<&'a str> {
    let after_name = signature.find(name).map_or(0, |at| at + name.len());
    let open = after_name + signature[after_name..].find('(')?;
    let mut depth = 0usize;
    for (offset, c) in signature[open..].char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&signature[open + 1..open + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// The parameters of a list, split at the commas outside any bracket. A `>` after `-` or `=` is an
/// arrow, not a closing angle bracket.
fn split_parameters(list: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start, mut previous) = (0usize, 0usize, ' ');
    for (at, c) in list.char_indices() {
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

/// One parameter reduced to its type, with whitespace removed; the name is dropped.
fn parameter_type(language: &str, param: &str) -> String {
    let ty = match language {
        "rust" | "typescript" | "tsx" => match param.split_once(':') {
            Some((_, ty)) => ty,
            None if language == "rust" => param,
            None => "_",
        },
        "go" => param.split_once(char::is_whitespace).map_or(param, |(_, ty)| ty),
        _ => param.rsplit_once(char::is_whitespace).map_or(param, |(ty, _)| ty),
    };
    ty.split_whitespace().collect()
}
