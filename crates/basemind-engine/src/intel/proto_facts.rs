//! Protocol Buffers resolution facts read from the descriptor `protox-parse` builds.
//!
//! `protox-parse` parses one file's syntax into a `FileDescriptorProto` with source locations, and
//! neither resolves type names nor reads imports. This module turns that descriptor into the facts
//! the resolve pass stores:
//!
//! - **Exports** are every message, enum, service, rpc and extension under its fully qualified name
//!   (`acme.v1.Invoice.Line`), anchored on the name token. The synthesized `...Entry` type of a map
//!   field is no declaration and is left out.
//! - **References** are field types, rpc input and output types, extension extendees, map value types
//!   and the extension names of options (`(acme.opt).x`), each with the scope it appears in.
//!   A reference binds by protoc's lookup order ([`candidates`]): the innermost scope outwards through
//!   the package prefixes, a leading dot meaning the absolute name. A reference the file's own
//!   declarations bind becomes an `intra` edge; the rest are recorded as [`UnboundRef`]s whose path is
//!   `[scope, name as written]`, for the import join ([`crate::intel::proto_join`]).
//!
//! Every span is read from the descriptor's locations and checked against the source text before it
//! is used, so a span that does not cover the name it should (an unsupported construct, a column that
//! counts tabs differently) drops the reference instead of anchoring it on the wrong bytes.
//!
//! One file has a wall-clock budget ([`PROTO_BUDGET`]); a file that overruns it degrades with
//! [`DegradedReason::Timeout`] and the stack-graph engine answers instead.
//!
//! Editions files (`edition = "2023";`) are not accepted upstream. A same-length shim rewrites the
//! statement to a `syntax` statement before parsing; a file that still fails to parse degrades to the
//! stack-graph engine with [`DegradedReason::Error`].

use std::time::{Duration, Instant};

use ahash::AHashMap;
use prost_types::{DescriptorProto, FileDescriptorProto};

use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ResolveEngine, ResolvedEdge, UnboundRef};

/// Largest file the parser is given; a larger one degrades to the stack-graph engine.
const MAX_PROTO_BYTES: usize = 4 << 20;

/// Most unbound references one file records before it is marked [`DegradedReason::NodeCap`].
const MAX_UNBOUND_PER_FILE: usize = 16_384;

/// The `syntax` statement an `edition` statement is rewritten to, padded with spaces to the length of
/// the statement it replaces.
const SYNTAX_SHIM: &str = "syntax=\"proto3\";";

const FILE_MESSAGE: i32 = 4;
const FILE_ENUM: i32 = 5;
const FILE_SERVICE: i32 = 6;
const FILE_EXTENSION: i32 = 7;
const MESSAGE_FIELD: i32 = 2;
const MESSAGE_NESTED: i32 = 3;
const MESSAGE_ENUM: i32 = 4;
const MESSAGE_EXTENSION: i32 = 6;
const SERVICE_METHOD: i32 = 2;
const NAME: i32 = 1;
const EXTENDEE: i32 = 2;
const METHOD_INPUT: i32 = 2;
const METHOD_OUTPUT: i32 = 3;
const FIELD_TYPE_NAME: i32 = 6;
const UNINTERPRETED_OPTION: i32 = 999;

/// Wall-clock budget of one file: a file whose parse and walk take longer degrades with
/// [`DegradedReason::Timeout`], like a stack-graph build that overruns its budget.
const PROTO_BUDGET: Duration = Duration::from_secs(3);

/// Compute the facts of a `.proto` file with `protox-parse`.
pub(crate) fn resolve(source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    resolve_within(source, PROTO_BUDGET)
}

/// [`resolve`] under a wall-clock `budget`. `protox-parse` cannot be interrupted, so the budget is
/// checked after the parse and between the declarations of the walk.
fn resolve_within(source: &[u8], budget: Duration) -> Result<FileResolvedRefs, DegradedReason> {
    let started = Instant::now();
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if text.len() > MAX_PROTO_BYTES {
        return Err(DegradedReason::NodeCap);
    }
    let parsed = protox_parse::parse("input.proto", &shim_edition(text)).map_err(|error| {
        tracing::debug!(%error, "protox: parse failed");
        DegradedReason::Error
    })?;
    let expired = || started.elapsed() >= budget;
    if expired() {
        return Err(DegradedReason::Timeout);
    }
    let mut out = FileResolvedRefs::new("proto");
    out.engine = Some(ResolveEngine::Protox);
    let mut walk = Walk::new(text, &parsed);
    walk.file(&parsed);
    if expired() {
        return Err(DegradedReason::Timeout);
    }
    walk.options(&parsed);
    if expired() {
        return Err(DegradedReason::Timeout);
    }
    walk.finish(&mut out);
    Ok(out)
}

/// `text` with an `edition = "..";` statement rewritten to a `syntax` statement of the same byte
/// length, so every span of the parse stays valid for the original text.
fn shim_edition(text: &str) -> String {
    let Some(at) = find_edition(text) else {
        return text.to_string();
    };
    let Some(length) = text[at..].find(';').map(|semi| semi + 1) else {
        return text.to_string();
    };
    if length < SYNTAX_SHIM.len() {
        return text.to_string();
    }
    let mut shimmed = String::with_capacity(text.len());
    shimmed.push_str(&text[..at]);
    shimmed.push_str(SYNTAX_SHIM);
    shimmed.extend(std::iter::repeat_n(' ', length - SYNTAX_SHIM.len()));
    shimmed.push_str(&text[at + length..]);
    shimmed
}

/// The byte of the file's `edition` statement: a line that starts with `edition` and an `=`.
fn find_edition(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("edition")
            && rest.trim_start().starts_with('=')
        {
            return Some(offset + line.len() - trimmed.len());
        }
        offset += line.len();
    }
    None
}

/// The qualified names protoc looks `written` up as, in order, for a reference inside `scope`: the
/// innermost scope first, then each enclosing scope out to the package root. A leading dot names the
/// symbol absolutely.
pub(crate) fn candidates(scope: &str, written: &str) -> Vec<String> {
    if let Some(absolute) = written.strip_prefix('.') {
        return vec![absolute.to_string()];
    }
    let parts: Vec<&str> = scope.split('.').filter(|part| !part.is_empty()).collect();
    (0..=parts.len())
        .rev()
        .map(|depth| {
            let prefix = parts[..depth].join(".");
            if prefix.is_empty() {
                written.to_string()
            } else {
                format!("{prefix}.{written}")
            }
        })
        .collect()
}

/// Byte offsets of the starts of the lines of a source text.
struct Lines {
    starts: Vec<usize>,
    len: usize,
}

impl Lines {
    fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        Self {
            starts,
            len: text.len(),
        }
    }

    fn offset(&self, line: i32, column: i32) -> Option<usize> {
        let start = *self.starts.get(usize::try_from(line).ok()?)?;
        let at = start + usize::try_from(column).ok()?;
        (at <= self.len).then_some(at)
    }
}

/// A declaration or reference with the bytes it occupies.
struct Reference {
    scope: String,
    written: String,
    start: u32,
    end: u32,
}

struct Walk<'a> {
    text: &'a str,
    package: String,
    spans: AHashMap<Vec<i32>, (usize, usize)>,
    defs: Vec<(String, u32, u32)>,
    refs: Vec<Reference>,
}

impl<'a> Walk<'a> {
    fn new(text: &'a str, file: &FileDescriptorProto) -> Self {
        let lines = Lines::new(text);
        let mut spans = AHashMap::new();
        for location in file.source_code_info.iter().flat_map(|info| info.location.iter()) {
            if let Some(range) = span_bytes(&lines, &location.span) {
                spans.entry(location.path.clone()).or_insert(range);
            }
        }
        Self {
            text,
            package: file.package.clone().unwrap_or_default(),
            spans,
            defs: Vec::new(),
            refs: Vec::new(),
        }
    }

    fn file(&mut self, file: &FileDescriptorProto) {
        let package = self.package.clone();
        for (index, message) in file.message_type.iter().enumerate() {
            self.message(message, &[FILE_MESSAGE, index as i32], &package);
        }
        for (index, declared) in file.enum_type.iter().enumerate() {
            self.define(declared.name(), &package, &[FILE_ENUM, index as i32]);
        }
        for (index, service) in file.service.iter().enumerate() {
            let path = [FILE_SERVICE, index as i32];
            let qualified = self.define(service.name(), &package, &path);
            for (method_index, method) in service.method.iter().enumerate() {
                let method_path = [path.as_slice(), &[SERVICE_METHOD, method_index as i32]].concat();
                self.define(method.name(), &qualified, &method_path);
                self.reference(&qualified, method.input_type(), &with(&method_path, METHOD_INPUT));
                self.reference(&qualified, method.output_type(), &with(&method_path, METHOD_OUTPUT));
            }
        }
        for (index, extension) in file.extension.iter().enumerate() {
            let path = [FILE_EXTENSION, index as i32];
            self.define(extension.name(), &package, &path);
            self.field_types(extension, &package, &path);
        }
    }

    fn message(&mut self, message: &DescriptorProto, path: &[i32], parent: &str) {
        let qualified = self.define(message.name(), parent, path);
        for (index, field) in message.field.iter().enumerate() {
            let field_path = [path, &[MESSAGE_FIELD, index as i32]].concat();
            match map_entry_of(message, field) {
                Some(entry) => self.map_value(&qualified, entry, &field_path),
                None => self.field_types(field, &qualified, &field_path),
            }
        }
        for (index, nested) in message.nested_type.iter().enumerate() {
            if !is_map_entry(nested) {
                self.message(nested, &[path, &[MESSAGE_NESTED, index as i32]].concat(), &qualified);
            }
        }
        for (index, declared) in message.enum_type.iter().enumerate() {
            self.define(
                declared.name(),
                &qualified,
                &[path, &[MESSAGE_ENUM, index as i32]].concat(),
            );
        }
        for (index, extension) in message.extension.iter().enumerate() {
            let extension_path = [path, &[MESSAGE_EXTENSION, index as i32]].concat();
            self.define(extension.name(), &qualified, &extension_path);
            self.field_types(extension, &qualified, &extension_path);
        }
    }

    fn field_types(&mut self, field: &prost_types::FieldDescriptorProto, scope: &str, path: &[i32]) {
        self.reference(scope, field.extendee(), &with(path, EXTENDEE));
        self.reference(scope, field.type_name(), &with(path, FIELD_TYPE_NAME));
    }

    /// Record the declaration whose name token is at `path` + `NAME` and return its qualified name.
    fn define(&mut self, name: &str, parent: &str, path: &[i32]) -> String {
        let qualified = if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}.{name}")
        };
        if let Some((start, end)) = self.spans.get(&with(path, NAME)).copied()
            && self.text.get(start..end) == Some(name)
        {
            self.defs.push((qualified.clone(), start as u32, end as u32));
        }
        qualified
    }

    /// Record the reference `written` whose name token is at `path`.
    fn reference(&mut self, scope: &str, written: &str, path: &[i32]) {
        if written.is_empty() {
            return;
        }
        let Some((start, end)) = self.spans.get(path).copied() else {
            return;
        };
        if self.text.get(start..end) == Some(written) {
            self.push(scope, written, end);
        }
    }

    fn push(&mut self, scope: &str, written: &str, end: usize) {
        let last = written.rsplit('.').next().unwrap_or(written);
        self.refs.push(Reference {
            scope: scope.to_string(),
            written: written.to_string(),
            start: (end - last.len()) as u32,
            end: end as u32,
        });
    }

    /// The value type of a map field, which the descriptor carries without a span: the text after the
    /// comma of `map<K, V>` in the field's own range.
    fn map_value(&mut self, scope: &str, entry: &DescriptorProto, path: &[i32]) {
        let Some(value) = entry.field.iter().find(|candidate| candidate.number() == 2) else {
            return;
        };
        let written = value.type_name();
        let Some((start, end)) = self.spans.get(path).copied() else {
            return;
        };
        let Some(range) = self.text.get(start..end) else {
            return;
        };
        let (Some(open), Some(close)) = (range.find('<'), range.find('>')) else {
            return;
        };
        let Some(comma) = range[open..close].find(',') else {
            return;
        };
        let after_comma = open + comma + 1;
        let inside = &range[after_comma..close];
        let leading = inside.len() - inside.trim_start().len();
        let value_start = start + after_comma + leading;
        if !written.is_empty() && inside.trim() == written {
            self.push(scope, written, value_start + written.len());
        }
    }

    /// The extension names of option statements: `(a.b.c)` before the `=` of each uninterpreted option.
    fn options(&mut self, file: &FileDescriptorProto) {
        let mut found = Vec::new();
        for (path, &(start, end)) in &self.spans {
            if path.len() < 2 || path[path.len() - 2] != UNINTERPRETED_OPTION {
                continue;
            }
            let Some(statement) = self.text.get(start..end) else {
                continue;
            };
            let head = statement.split('=').next().unwrap_or(statement);
            let scope = self.scope_of(file, path);
            for (offset, name) in parenthesized_names(head) {
                found.push((scope.clone(), name.to_string(), start + offset));
            }
        }
        found.sort();
        for (scope, name, at) in found {
            self.push(&scope, &name, at + name.len());
        }
    }

    /// The qualified name of the message or service a location path lies in.
    fn scope_of(&self, file: &FileDescriptorProto, path: &[i32]) -> String {
        let mut scope = self.package.clone();
        let mut messages = file.message_type.as_slice();
        let mut rest = path;
        let mut top = true;
        loop {
            match rest {
                [tag, index, tail @ ..] if *tag == if top { FILE_MESSAGE } else { MESSAGE_NESTED } => {
                    let Some(message) = usize::try_from(*index).ok().and_then(|at| messages.get(at)) else {
                        break;
                    };
                    scope = join(&scope, message.name());
                    messages = &message.nested_type;
                    rest = tail;
                    top = false;
                }
                [FILE_SERVICE, index, ..] if top => {
                    if let Some(service) = usize::try_from(*index).ok().and_then(|at| file.service.get(at)) {
                        scope = join(&scope, service.name());
                    }
                    break;
                }
                _ => break,
            }
        }
        scope
    }

    /// Bind the references this file's own declarations name and record the rest.
    fn finish(self, out: &mut FileResolvedRefs) {
        let defs: AHashMap<&str, (u32, u32)> = self
            .defs
            .iter()
            .map(|(name, start, end)| (name.as_str(), (*start, *end)))
            .collect();
        out.exports = self
            .defs
            .iter()
            .map(|(name, start, _)| ExportEdge {
                name: name.clone(),
                name_start: *start,
            })
            .collect();
        for reference in &self.refs {
            let bound = candidates(&reference.scope, &reference.written)
                .into_iter()
                .find_map(|name| defs.get(name.as_str()).copied());
            match bound {
                Some((def_start, def_end)) => out.intra.push(ResolvedEdge {
                    use_start: reference.start,
                    use_end: reference.end,
                    def_start,
                    def_end,
                }),
                None if out.unbound.len() >= MAX_UNBOUND_PER_FILE => {
                    out.degraded_reason = Some(DegradedReason::NodeCap);
                    break;
                }
                None => out.unbound.push(UnboundRef {
                    path: vec![reference.scope.clone(), reference.written.clone()],
                    start: reference.start,
                    end: reference.end,
                }),
            }
        }
        out.intra.sort_by_key(|edge| edge.use_start);
        out.intra.dedup();
        out.unbound.sort_by(|a, b| (a.start, &a.path).cmp(&(b.start, &b.path)));
        out.unbound.dedup();
    }
}

fn with(path: &[i32], tag: i32) -> Vec<i32> {
    let mut extended = path.to_vec();
    extended.push(tag);
    extended
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}.{name}")
    }
}

fn is_map_entry(message: &DescriptorProto) -> bool {
    message.options.as_ref().is_some_and(|options| options.map_entry())
}

/// The synthesized entry type of `field` when it is a map field of `message`.
fn map_entry_of<'m>(
    message: &'m DescriptorProto,
    field: &prost_types::FieldDescriptorProto,
) -> Option<&'m DescriptorProto> {
    let written = field.type_name();
    let last = written.rsplit('.').next().filter(|last| !last.is_empty())?;
    message
        .nested_type
        .iter()
        .find(|nested| is_map_entry(nested) && nested.name() == last)
}

/// The byte range of a protoc `span` (`[line, column, end_column]` or `[line, column, end_line, end_column]`).
fn span_bytes(lines: &Lines, span: &[i32]) -> Option<(usize, usize)> {
    let (start_line, start_column) = (*span.first()?, *span.get(1)?);
    let (end_line, end_column) = match span {
        [_, _, end_column] => (start_line, *end_column),
        [_, _, end_line, end_column] => (*end_line, *end_column),
        _ => return None,
    };
    let start = lines.offset(start_line, start_column)?;
    let end = lines.offset(end_line, end_column)?;
    (start <= end).then_some((start, end))
}

/// The `(name)` groups of `head` as `(byte of the name in head, name)`, for names made of identifier
/// characters and dots only.
fn parenthesized_names(head: &str) -> Vec<(usize, &str)> {
    let mut names = Vec::new();
    let mut from = 0;
    while let Some(open) = head[from..].find('(').map(|at| at + from) {
        let Some(close) = head[open..].find(')').map(|at| at + open) else {
            break;
        };
        let inner = &head[open + 1..close];
        let trimmed = inner.trim();
        let valid = !trimmed.is_empty()
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if valid {
            names.push((open + 1 + inner.len() - inner.trim_start().len(), trimmed));
        }
        from = close + 1;
    }
    names
}

#[cfg(test)]
#[path = "proto_facts_tests.rs"]
mod tests;
