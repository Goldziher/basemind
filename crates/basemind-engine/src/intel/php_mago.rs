//! PHP name resolution through mago's names tier (feature `code-intel-php`).
//!
//! mago parses the file and binds every identifier to its fully-qualified name (FQN): a `use`
//! alias, the enclosing namespace and the `\` prefix are all folded in. This module turns that map
//! into the engine-independent facts of [`FileResolvedRefs`]:
//!
//! - a declaration (`class`, `interface`, `trait`, `enum`, `function`, `const`) is an
//!   [`ExportEdge`] keyed by its FQN;
//! - a use of a name declared in the same file is an intra [`ResolvedEdge`] to that declaration;
//! - a use of any other name is an [`ImportEdge`] whose `specifier` and `imported` are the FQN, which
//!   the PSR-4 resolver ([`crate::intel::resolver`]) maps to the declaring file;
//! - an unqualified name outside the global namespace is also recorded as an import of the global
//!   name, because PHP falls back to the global function or constant when the namespaced one does not
//!   exist. The join binds the namespaced name first.
//!
//! `use` statements and namespace names are not uses of a name: the module edges of
//! `module_php.rs` already cover the former. A file mago rejects, or one it panics on, gets no facts
//! from this engine and the caller falls back to tree-sitter `locals`.
//!
//! [`configure`] selects the engine for the process, like the stack-graph admission budget: the
//! resolve pass calls it once before it fans out.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use ahash::AHashMap;
use mago_allocator::LocalArena;
use mago_database::file::FileId;
use mago_names::ResolvedNames;
use mago_names::resolver::NameResolver;
use mago_span::HasSpan;
use mago_syntax::cst::{NamespaceBody, Statement};
use mago_syntax::parser::parse_file_content;

use crate::config::PhpResolver;
use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolveEngine, ResolvedEdge};
use crate::intel::php_mago_members;

/// The mago release the facts are computed with; part of the cache stamp so a bump recomputes them.
const MAGO_VERSION: &str = "1.65.1";

static MAGO_ENABLED: AtomicBool = AtomicBool::new(true);
static TYPED_ENABLED: AtomicBool = AtomicBool::new(false);

/// Select the engine that resolves PHP files for the rest of the process.
pub fn configure(resolver: PhpResolver) {
    MAGO_ENABLED.store(resolver != PhpResolver::TreeSitter, Ordering::Relaxed);
    TYPED_ENABLED.store(resolver == PhpResolver::MagoTyped, Ordering::Relaxed);
}

/// Whether method calls on statically known classes are bound (`php_resolver = "mago-typed"`).
fn typed() -> bool {
    TYPED_ENABLED.load(Ordering::Relaxed)
}

/// Whether PHP files resolve through mago.
pub fn enabled() -> bool {
    MAGO_ENABLED.load(Ordering::Relaxed)
}

/// The cache stamp of the PHP engine: non-zero while mago resolves PHP, `0` otherwise, so switching
/// the engine, its tier or bumping mago reads every cached PHP blob as a miss.
pub fn stamp() -> u32 {
    stamp_for(enabled(), typed())
}

fn stamp_for(mago: bool, typed: bool) -> u32 {
    if !mago {
        return 0;
    }
    let tier = if typed { "mago-typed" } else { "mago-names" };
    let digest = crate::intel::resolver_io::digest(format!("{tier} {MAGO_VERSION}").as_bytes());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]).max(1)
}

/// One name the file declares, with the span of its identifier.
struct Declaration {
    start: u32,
    end: u32,
}

/// Resolve a PHP file's names. The error is why mago gave up on the file; the caller answers with
/// the tree-sitter facts and records it.
pub fn resolve(source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    resolve_tier(source, typed())
}

fn resolve_tier(source: &[u8], typed: bool) -> Result<FileResolvedRefs, DegradedReason> {
    let src = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if crate::intel::stackgraph::skips_stackgraph(src) {
        return Err(DegradedReason::NodeCap);
    }
    catch_unwind(AssertUnwindSafe(|| facts_of(source, typed))).unwrap_or(Err(DegradedReason::Error))
}

fn facts_of(source: &[u8], typed: bool) -> Result<FileResolvedRefs, DegradedReason> {
    let arena = LocalArena::new();
    let program = parse_file_content(&arena, FileId::zero(), source);
    if program.has_errors() {
        return Err(DegradedReason::Error);
    }
    let names = NameResolver::new(&arena).resolve(program);

    let mut skipped = Vec::new();
    let mut declarations = Vec::new();
    collect(&program.statements, &names, &mut declarations, &mut skipped);
    let declared: AHashMap<&[u8], &Declaration> = declarations
        .iter()
        .rev()
        .map(|(fqn, declaration)| (*fqn, declaration))
        .collect();

    let mut out = FileResolvedRefs::new("php");
    out.engine = Some(ResolveEngine::Mago);
    out.exports = declarations
        .iter()
        .map(|(fqn, declaration)| ExportEdge {
            name: lossy(fqn),
            name_start: declaration.start,
        })
        .collect();
    let members = if typed {
        php_mago_members::scan(program, &names)
    } else {
        php_mago_members::Members::default()
    };
    let declaration_starts: ahash::AHashSet<u32> = declarations.iter().map(|(_, d)| d.start).collect();
    let mut uses: Vec<(u32, u32, &[u8], bool)> = names
        .iter()
        .filter(|(start, _, _, _)| !declaration_starts.contains(start))
        .filter(|(start, _, _, _)| !skipped.iter().any(|&(from, to)| from <= *start && *start < to))
        .map(|(start, end, fqn, imported)| (start, end, trim_root(fqn), imported))
        .collect();
    uses.sort_by_key(|&(start, ..)| start);

    for (start, end, fqn, imported) in uses {
        if let Some(declaration) = declared.get(fqn) {
            out.intra.push(ResolvedEdge {
                use_start: start,
                use_end: end,
                def_start: declaration.start,
                def_end: declaration.end,
            });
            continue;
        }
        out.imports.push(import_of(start, fqn));
        if let Some(global) = global_fallback(source, start, end, fqn).filter(|_| !imported) {
            out.imports.push(import_of(start, global));
        }
    }
    bind_members(&mut out, &members, &declared);
    Ok(out)
}

/// Add the methods the file declares as exports keyed `Class::method`, and bind each method call on
/// a known class to its method: an intra edge when this file declares it, else an import of the
/// class's file. A class this file declares without the method inherits it from elsewhere, which no
/// name here locates, so that call is left to the name-based references.
fn bind_members(
    out: &mut FileResolvedRefs,
    members: &php_mago_members::Members,
    declared: &AHashMap<&[u8], &Declaration>,
) {
    let local: AHashMap<String, &php_mago_members::Site> = members
        .methods
        .iter()
        .map(|method| (method.key(), &method.site))
        .collect();
    out.exports.extend(members.methods.iter().map(|method| ExportEdge {
        name: method.key(),
        name_start: method.site.start,
    }));
    for call in &members.calls {
        let key = call.key();
        if let Some(def) = local.get(&key) {
            out.intra.push(ResolvedEdge {
                use_start: call.site.start,
                use_end: call.site.end,
                def_start: def.start,
                def_end: def.end,
            });
        } else if !declared.contains_key(call.class.as_bytes()) {
            out.imports.push(ImportEdge {
                local: key.clone(),
                specifier: call.class.clone(),
                imported: Some(key),
                is_type: false,
                local_start: call.site.start,
                module_only: false,
            });
        }
    }
    out.intra.sort_by_key(|edge| edge.use_start);
    out.imports.sort_by_key(|import| import.local_start);
}

/// The declarations and the `use` statements of `statements`, descending into namespace bodies.
/// A `use` statement's span is skipped: mago also records its items (and the prefix of a group
/// `use`) as resolved names, and none of them is a use of a name.
fn collect<'a>(
    statements: &'a mago_syntax::cst::Sequence<'a, Statement<'a>>,
    names: &ResolvedNames<'a>,
    declarations: &mut Vec<(&'a [u8], Declaration)>,
    skipped: &mut Vec<(u32, u32)>,
) {
    for statement in statements {
        match statement {
            Statement::Namespace(namespace) => {
                if let Some(name) = &namespace.name {
                    skipped.push((name.span().start.offset, name.span().end.offset));
                }
                let inner = match &namespace.body {
                    NamespaceBody::Implicit(body) => &body.statements,
                    NamespaceBody::BraceDelimited(block) => &block.statements,
                };
                collect(inner, names, declarations, skipped);
            }
            Statement::Use(use_statement) => {
                let span = use_statement.span();
                skipped.push((span.start.offset, span.end.offset));
            }
            Statement::Class(class) => declare(names, class.name.span, declarations),
            Statement::Interface(interface) => declare(names, interface.name.span, declarations),
            Statement::Trait(r#trait) => declare(names, r#trait.name.span, declarations),
            Statement::Enum(r#enum) => declare(names, r#enum.name.span, declarations),
            Statement::Function(function) => declare(names, function.name.span, declarations),
            Statement::Constant(constant) => {
                for item in &constant.items {
                    declare(names, item.name.span, declarations);
                }
            }
            _ => {}
        }
    }
}

fn declare<'a>(names: &ResolvedNames<'a>, span: mago_span::Span, declarations: &mut Vec<(&'a [u8], Declaration)>) {
    if let Some(fqn) = names.resolve(&span.start) {
        declarations.push((
            trim_root(fqn),
            Declaration {
                start: span.start.offset,
                end: span.end.offset,
            },
        ));
    }
}

fn import_of(start: u32, fqn: &[u8]) -> ImportEdge {
    let name = lossy(fqn);
    ImportEdge {
        local: name.clone(),
        specifier: name.clone(),
        imported: Some(name),
        is_type: false,
        local_start: start,
        module_only: false,
    }
}

/// The global name PHP falls back to for an unqualified function or constant written inside a
/// namespace: `strlen` in `namespace App;` resolves to `App\strlen`, then to `\strlen`. `None` for a
/// qualified or imported name, and for a name already in the global namespace.
fn global_fallback<'a>(source: &[u8], start: u32, end: u32, fqn: &'a [u8]) -> Option<&'a [u8]> {
    let written = source.get(start as usize..end as usize)?;
    if written.contains(&b'\\') {
        return None;
    }
    let separator = fqn.iter().rposition(|&byte| byte == b'\\')?;
    let last = &fqn[separator + 1..];
    last.eq_ignore_ascii_case(written).then_some(last)
}

pub(super) fn trim_root(fqn: &[u8]) -> &[u8] {
    fqn.strip_prefix(b"\\").unwrap_or(fqn)
}

pub(super) fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
#[path = "php_mago_tests.rs"]
mod tests;
