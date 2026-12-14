//! Swift and Objective-C references from a compiler index store (issue #820).
//!
//! `swiftc -index-store-path` and `clang -index-store-path` write LLVM index records (an LMDB-backed
//! store IndexStoreDB reads through `libIndexStore`). The store has no stable on-disk format to read
//! directly, so the adapter reads the one text form the toolchain prints, `c-index-test core
//! -print-record <store>`: a path line per source file, then one line per symbol occurrence
//!
//! ```text
//! 3:7 | struct/Swift | Foo | s:4demo3FooV | <no-cgname> | Def | rel: 0
//! 9:5 | struct/Swift | Foo | s:4demo3FooV | <no-cgname> | Ref | rel: 0
//! ```
//!
//! with a one-based line, a one-based byte column ([`PositionEncoding::Utf8`]), the symbol kind and
//! language, its name and USR, and the comma-separated roles. A use is a `Ref` occurrence, bound to
//! the `Def` occurrences of its USR (the `Decl` ones when no definition is indexed, as for an
//! Objective-C interface). A USR with no site in the store (a framework) yields no edge. The tested
//! toolchain is recorded in `docs/manual/code.md`.

use std::path::Path;
use std::time::Duration;

use ahash::AHashMap;

use super::capture::{CaptureError, capture};
use super::compiler_edges::{Site, SiteEdge};

/// The program that prints the store.
const PRINT_PROGRAM: &str = "c-index-test";
/// Most bytes of record text one read accepts.
const MAX_OUTPUT_BYTES: u64 = 1 << 30;
/// Most definition sites one USR is bound to; a declaration repeated across headers keeps the first.
const MAX_SITES_PER_USR: usize = 16;
/// The separator of an occurrence line's fields.
const FIELD_SEPARATOR: &str = " | ";

/// The role names a roles field is made of, as clang's `printSymbolRoles` prints them
/// (`clang/lib/Index/IndexSymbol.cpp`): the abbreviations `Writ`, `Dyn`, `Addr`, `Impl` and the
/// `Rel*` names are the tool's, not the enumerators'.
const ROLES: &[&str] = &[
    "Decl",
    "Def",
    "Ref",
    "Read",
    "Writ",
    "Call",
    "Dyn",
    "Addr",
    "Impl",
    "Undef",
    "RelChild",
    "RelBase",
    "RelOver",
    "RelRec",
    "RelCall",
    "RelExt",
    "RelAcc",
    "RelCont",
    "RelIBType",
    "RelSpecialization",
    "NameReference",
];

/// Why a store could not be read.
#[derive(Debug, thiserror::Error)]
pub enum IndexstoreError {
    #[error("could not print the index store: {0}")]
    Read(#[from] CaptureError),
}

/// What [`parse_dump`] made of the printed records.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Dump {
    pub edges: Vec<SiteEdge>,
    /// Occurrence lines with no readable position, USR or roles, and occurrences before any path line.
    pub malformed: u64,
}

/// Print the records of the store at `store` with `c-index-test` and read their edges.
pub fn read_edges(store: &Path, timeout: Duration) -> Result<Dump, IndexstoreError> {
    let args = vec![
        "core".to_string(),
        "-print-record".to_string(),
        store.to_string_lossy().into_owned(),
    ];
    let output = capture(PRINT_PROGRAM, &args, timeout, MAX_OUTPUT_BYTES)?;
    Ok(parse_dump(&output))
}

struct Occurrence {
    site: Site,
    usr: String,
    role: Role,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Definition,
    Declaration,
    Reference,
    Other,
}

/// The edges of the text `c-index-test core -print-record` prints.
pub fn parse_dump(text: &str) -> Dump {
    let mut dump = Dump::default();
    let mut occurrences = Vec::new();
    let mut file: Option<String> = None;
    for line in text.lines().map(str::trim_end) {
        if is_relation_line(line) {
            continue;
        }
        if line.contains(FIELD_SEPARATOR) {
            let parsed = file.as_deref().and_then(|path| parse_occurrence(path, line));
            match parsed {
                Some(occurrence) => occurrences.push(occurrence),
                None => dump.malformed += 1,
            }
        } else if let Some(path) = path_line(line) {
            file = Some(path.to_string());
        }
    }
    dump.edges = bind(&occurrences);
    dump
}

/// The line after an occurrence that names a related symbol (`RelCall,RelCont | goo | c:@F@goo`):
/// it starts with roles, not a position, and adds no occurrence.
fn is_relation_line(line: &str) -> bool {
    line.split(FIELD_SEPARATOR)
        .next()
        .is_some_and(|first| line.contains(FIELD_SEPARATOR) && is_roles(first.trim()))
}

/// A line that names a source file: non-empty, ending in `:`, and not a separator or a role line.
fn path_line(line: &str) -> Option<&str> {
    let path = line.strip_suffix(':')?.trim();
    (!path.is_empty() && !path.starts_with('-') && !path.starts_with('=')).then_some(path)
}

fn parse_occurrence(path: &str, line: &str) -> Option<Occurrence> {
    let fields: Vec<&str> = line.split(FIELD_SEPARATOR).map(str::trim).collect();
    let (line_number, column) = fields.first()?.split_once(':')?;
    let usr = fields.get(3).filter(|usr| !usr.is_empty())?;
    let roles = fields.iter().skip(4).find(|field| is_roles(field))?;
    Some(Occurrence {
        site: Site {
            path: path.to_string(),
            line: line_number.parse().ok()?,
            column: column.parse().ok()?,
        },
        usr: (*usr).to_string(),
        role: role_of(roles),
    })
}

fn is_roles(field: &str) -> bool {
    !field.is_empty() && field.split(',').all(|role| ROLES.contains(&role))
}

fn role_of(roles: &str) -> Role {
    let has = |name: &str| roles.split(',').any(|role| role == name);
    if has("Impl") {
        Role::Other
    } else if has("Def") {
        Role::Definition
    } else if has("Decl") {
        Role::Declaration
    } else if has("Ref") {
        Role::Reference
    } else {
        Role::Other
    }
}

/// Bind every reference to the definition sites of its USR, in the order the store printed them.
fn bind(occurrences: &[Occurrence]) -> Vec<SiteEdge> {
    let mut definitions: AHashMap<&str, Vec<&Site>> = AHashMap::new();
    let mut declarations: AHashMap<&str, Vec<&Site>> = AHashMap::new();
    for occurrence in occurrences {
        let table = match occurrence.role {
            Role::Definition => &mut definitions,
            Role::Declaration => &mut declarations,
            Role::Reference | Role::Other => continue,
        };
        let sites = table.entry(occurrence.usr.as_str()).or_default();
        if sites.len() < MAX_SITES_PER_USR {
            sites.push(&occurrence.site);
        }
    }
    occurrences
        .iter()
        .filter(|occurrence| occurrence.role == Role::Reference)
        .flat_map(|occurrence| {
            let usr = occurrence.usr.as_str();
            let targets = definitions.get(usr).or_else(|| declarations.get(usr));
            targets.into_iter().flatten().map(move |site| SiteEdge {
                use_site: occurrence.site.clone(),
                def_site: (*site).clone(),
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "indexstore_tests.rs"]
mod tests;
