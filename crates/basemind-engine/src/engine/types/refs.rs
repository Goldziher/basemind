//! Types of `code_refs`: its arguments, the per-relation arguments its bodies take, and the answer
//! of each relation.

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use crate::engine::cursor::Cursor;
use crate::engine::scope::ChangeScope;
use crate::path::RelPath;

/// Arguments of `code_refs`.
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeRefsParams {
    /// Name called, implemented or defined; for `importers`, import-path segments. A `symbol_id`
    /// pins that definition.
    #[serde(default)]
    pub name: Option<String>,
    /// What to list (default `callers`); `definition` takes no `limit`, `cursor` or `max_tokens`.
    #[serde(default)]
    #[schemars(extend("enum" = ["callers", "implementations", "importers", "definition", "cycles"]))]
    pub relation: Option<String>,
    /// `callers`/`implementations`: the file defining `name`, to pin it (and, for
    /// `implementations`, to scope the rows to its language family); `definition`: the reference's
    /// file; `importers`/`cycles`: that file alone.
    #[serde(default)]
    pub path: Option<RelPath>,
    /// Needs `path`: a 1-based line inside the definition (`callers`, `implementations`) or of the
    /// reference (`definition`).
    #[serde(default)]
    pub line: Option<u32>,
    /// `definition`: 1-based column (default: where `name` is).
    #[serde(default)]
    pub column: Option<u32>,
    /// `importers`+`path`: hops (default 1, max 5).
    #[serde(default)]
    pub depth: Option<u32>,
    /// `exact` (default) or `substring` name matching; not with `importers`/`definition`.
    #[serde(default, rename = "match")]
    #[schemars(extend("enum" = ["exact", "substring"]))]
    pub match_mode: Option<String>,
    /// Default 100, max 1000.
    #[serde(default)]
    pub limit: Option<u32>,
    /// A prior `next_cursor`.
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// Default 6000.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// `utf8` (default) or `utf16` columns.
    #[serde(default)]
    pub encoding: super::code::Encoding,
    /// `callers` only: keep these resolutions, comma-separated.
    #[serde(default)]
    pub resolution: Option<String>,
    /// `callers`: files changed since a merge base (empty: HEAD), `A..B or A...B`; `main...HEAD+importers` adds importers.
    #[serde(default)]
    pub changed: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct FindReferencesParams {
    /// The callee identifier to look up. Substring match — case-sensitive, no scope
    /// resolution; both `Foo::bar()` and `bar()` register as callee `"bar"`. Use with
    /// caution on common names like `new` or `get`.
    pub name: String,
    /// Match callee identifiers containing `name` instead of only those equal to it.
    #[serde(default)]
    pub substring: bool,
    /// Cap on results returned. Default 100, max 1000.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Optional token budget bounding the returned `hits` list (not the whole envelope).
    /// Hits are kept in scan order until the budget is hit; the rest are dropped and the
    /// response carries `budgeted: true` plus a `next_cursor` to page them.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Resume token returned by the previous call's `next_cursor`. Stable across rescans
    /// because the underlying Fjall keys are content-addressed.
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// The `resolution` values a row must have to be listed; every row when `None`.
    #[serde(skip)]
    #[schemars(skip)]
    pub resolution: Option<ResolutionFilter>,
    /// The files a `changed` scope holds: call sites elsewhere are not listed. Every file when
    /// `None`.
    #[serde(skip)]
    #[schemars(skip)]
    pub scope: Option<ChangeScope>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct FindCallersParams {
    /// Repository-relative path of the definition file.
    pub path: RelPath,
    /// Name of the definition.
    pub name: String,
    /// Match callee identifiers containing `name` instead of only those equal to it.
    #[serde(default)]
    pub substring: bool,
    /// Optional kind filter for resolving the definition (function/method/class/...).
    #[serde(default)]
    pub kind: Option<String>,
    /// 1-based line inside the definition meant, when several in the file share the name.
    #[serde(default)]
    pub line: Option<u32>,
    /// Cap on results returned. Default 100, max 1000.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Optional token budget bounding the returned `hits` list (not the whole envelope).
    /// Hits are kept in scan order until the budget is hit; the rest are dropped and the
    /// response carries `budgeted: true` plus a `next_cursor` to page them.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Resume token returned by the previous call's `next_cursor`. Stable across rescans
    /// because the underlying Fjall keys are content-addressed.
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// The `resolution` values a row must have to be listed; every row when `None`.
    #[serde(skip)]
    #[schemars(skip)]
    pub resolution: Option<ResolutionFilter>,
    /// The files a `changed` scope holds: call sites elsewhere are not listed. Every file when
    /// `None`.
    #[serde(skip)]
    #[schemars(skip)]
    pub scope: Option<ChangeScope>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct GotoDefinitionParams {
    /// Repository-relative path of the file holding the reference.
    pub path: RelPath,
    /// 1-based line of the reference identifier.
    pub line: u32,
    /// 0-based byte column of the reference within the line. Any byte inside the identifier
    /// resolves for span-aware engines (oxc JS/TS); the tree-sitter `locals` fallback matches
    /// only the identifier's start byte. `None` takes the first whole-identifier occurrence of
    /// `name` on the line.
    #[serde(default)]
    pub column: Option<u32>,
    /// The referenced name, looked for on the line when `column` is absent.
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct DependentsResponse {
    /// Importing files, across every page. Written only beside a `next_cursor`: a page without one
    /// lists every importer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    pub paths: Vec<RelPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

/// Answer of `code_refs` `importers` with `path`: the files that reach it over the resolved
/// file-level import graph (ADR-0047 decision 5), nearest first.
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct GraphImportersResponse {
    /// Importing files within `depth`, across every page. Written only beside a `next_cursor`: a
    /// page without one lists every importer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    /// This page's importers by their import distance from the file (`"1"`: direct importers),
    /// each list in path order.
    pub by_depth: std::collections::BTreeMap<u8, Vec<RelPath>>,
    /// How many importers on this page the file also reaches: they share an import cycle with it,
    /// which `relation: "cycles"` with the same `path` lists. Absent when none.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub in_cycle: usize,
    /// Files import the file from beyond `depth`: a larger `depth` (up to 5) lists them. Absent
    /// when none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deeper: bool,
    /// The walk stopped at its node cap, so files may lie beyond it. A walk that stops at the
    /// `depth` asked for is not truncated: `deeper` says whether more lie past it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// `scan_cap` whenever `truncated` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// What the graph cannot see: a language with no import resolver, or a resolve pass still
    /// running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

/// One import cycle of `code_refs` `cycles`: a strongly connected component of the import graph.
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct ImportCycle {
    /// Every file of the cycle. Listed along the loop (each imports the next, the last the first)
    /// when one shortest loop runs through all of them, else in path order.
    pub files: Vec<RelPath>,
    /// One shortest loop from the first file, set only when it leaves some of `files` out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<RelPath>,
}

/// Answer of `code_refs` `cycles`: the import cycles, smallest first, or with `path` the one
/// holding that file.
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct CyclesResponse {
    /// Cycles across every page.
    pub total: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    pub cycles: Vec<ImportCycle>,
    /// What a cycle of a language means, for each language a listed cycle has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// What the graph cannot see: languages with no import resolver, or a resolve pass still
    /// running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

#[derive(Debug, PartialEq, schemars::JsonSchema)]
pub struct ReferenceHit {
    /// The file of the call site: the key the hit is listed under.
    pub path: RelPath,
    /// 1-based line of the call site; `0` when the index holds no position for it.
    pub line: u32,
    /// Byte column of the call site: 0-based here, written 1-based, and only when
    /// [`shared_line`](Self::shared_line) is set.
    pub column: u32,
    /// The name called. Written only when it is not the name asked for (a `substring` match, or an
    /// alias the definition is called by); `ReferenceHit::named` clears it otherwise.
    pub callee: String,
    /// How the site was resolved ([`Resolution`]).
    pub resolution: Resolution,
    /// `resolution` is the page's `resolution_default`, so the row leaves it out. Set by
    /// `crate::engine::refs::resolution::finish_page`.
    #[schemars(skip)]
    pub elide_resolution: bool,
    /// Another call site of the same callee is on this line of this file, in the whole result and
    /// not only this page, so the line alone does not tell them apart and `column` is written. Set
    /// by `crate::engine::refs::calls_scan::mark_shared_lines`.
    #[schemars(skip)]
    pub shared_line: bool,
    /// The file changed since it was indexed, so `line` is where the call was when it was scanned.
    pub stale: bool,
    /// A `path_match` HTTP call that several routes match equally well (ADR-0048).
    pub ambiguous: bool,
}

impl ReferenceHit {
    /// This hit as listed for a query of `name`: the callee is left out when it is `name`.
    pub(crate) fn named(mut self, name: &str) -> Self {
        if self.callee == name {
            self.callee.clear();
        }
        self
    }
}

/// Written by hand so a call site with no recorded position omits `line` instead of reporting line
/// 0, and so a callee that is the name asked for is not repeated on every row.
impl crate::engine::by_path::Located for ReferenceHit {
    fn located(&self) -> &RelPath {
        &self.path
    }

    fn writes_column(&self) -> Option<bool> {
        Some(self.shared_line)
    }

    fn line(&self) -> u32 {
        self.line
    }

    fn serialize_row<S: serde::Serializer>(&self, serializer: S, column: bool) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(None)?;
        if self.line != 0 {
            map.serialize_entry("line", &self.line)?;
            if column {
                map.serialize_entry("column", &self.column.saturating_add(1))?;
            }
        }
        if !self.callee.is_empty() {
            map.serialize_entry("callee", &self.callee)?;
        }
        if !self.elide_resolution {
            map.serialize_entry("resolution", &self.resolution)?;
        }
        if self.ambiguous {
            map.serialize_entry("ambiguous", &true)?;
        }
        if self.stale {
            map.serialize_entry("stale", &true)?;
        }
        map.end()
    }
}

/// A call site on its own, as the token budget costs it.
impl Serialize for ReferenceHit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::engine::by_path::Located::serialize_row(self, serializer, false)
    }
}

/// How a `code_refs` call site was resolved (ADR-0047 decision 6), computed at query time from the
/// resolution facts already indexed. The order is the order `resolution_counts` lists them in.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Binds to a definition in the same file.
    SameFile,
    /// Binds through an import to a definition in another file.
    Imported,
    /// Binds through scope resolution to a local binding that is not an indexed definition: a
    /// variable, a parameter, or an import whose target is not indexed.
    ScopeResolved,
    /// Checked against the pinned definition; binds to another one.
    Elsewhere,
    /// No resolution facts for the site: matched by name alone.
    NameOnly,
    /// Matched by name alone, and the index holds exactly one definition of the name, so the site
    /// can only call that one. A guess a caller may choose to follow, never a proof.
    NameUnique,
    /// No resolution facts for the site, and the index defines no symbol of the name.
    External,
    /// An HTTP client call linked to a route by its method and normalized path (ADR-0048).
    PathMatch,
}

impl Resolution {
    /// Every value, in [`Resolution`] order.
    pub(crate) const ALL: [Self; 8] = [
        Self::SameFile,
        Self::Imported,
        Self::ScopeResolved,
        Self::Elsewhere,
        Self::NameOnly,
        Self::NameUnique,
        Self::External,
        Self::PathMatch,
    ];

    /// The value as it is written.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SameFile => "same_file",
            Self::Imported => "imported",
            Self::ScopeResolved => "scope_resolved",
            Self::Elsewhere => "elsewhere",
            Self::NameOnly => "name_only",
            Self::NameUnique => "name_unique",
            Self::External => "external",
            Self::PathMatch => "path_match",
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// The `resolution` filter of `code_refs`: the values a row must have to be listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolutionFilter(u8);

impl ResolutionFilter {
    /// Parse a comma-separated list of [`Resolution`] values; the error names the value refused and
    /// the accepted ones.
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let mut bits = 0u8;
        for value in raw.split(',').map(str::trim) {
            let Some(resolution) = Resolution::ALL.into_iter().find(|r| r.as_str() == value) else {
                let accepted: Vec<&str> = Resolution::ALL.iter().map(|r| r.as_str()).collect();
                return Err(format!(
                    "unknown resolution `{value}`; expected one or more of {}, comma-separated",
                    accepted.join(", ")
                ));
            };
            bits |= resolution.bit();
        }
        Ok(Self(bits))
    }

    /// Whether a row of `resolution` is listed.
    pub(crate) fn admits(self, resolution: Resolution) -> bool {
        self.0 & resolution.bit() != 0
    }
}

/// Rows per [`Resolution`] value on a page, before the `resolution` filter.
pub type ResolutionCounts = std::collections::BTreeMap<Resolution, u32>;

/// Whether a page's `resolution_default` goes unwritten: there is none (no rows), or it is
/// `name_only`, which a page without the field means. A page in a language with no resolution
/// engine is all `name_only`, so it pays nothing for the grades.
fn default_is_implied(default: &Option<Resolution>) -> bool {
    matches!(default, None | Some(Resolution::NameOnly))
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct FindReferencesResponse {
    /// The most common `resolution` on the page; a row leaves its own out when it is this one.
    /// Unwritten when it is `name_only`.
    #[serde(skip_serializing_if = "default_is_implied")]
    pub resolution_default: Option<Resolution>,
    /// Rows per `resolution` on the page, before the filter; absent when every row is the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_counts: Option<ResolutionCounts>,
    /// Matches across every page. A lower bound when `truncated`; an upper bound when a daemon that
    /// predates exact matching answered, whose substring hits are dropped page by page.
    pub total: u32,
    /// True when the scan stopped at its cap before the end of the matches: `total` is then a
    /// lower bound, and `next_cursor` resumes the scan.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// `scan_cap` whenever `truncated` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// True when a `max_tokens` budget dropped trailing `hits`. Page the rest with `next_cursor`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    /// The call sites under the file each is in.
    #[serde(
        serialize_with = "crate::engine::by_path::serialize",
        deserialize_with = "references_by_path"
    )]
    pub hits: Vec<ReferenceHit>,
    /// What the answer cannot state exactly: `encoding` did not apply to a row in a file edited
    /// since the scan, which keeps its byte column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Files the `changed` scope holds, when one was passed: `0` is a change that touched nothing,
    /// told apart from a change with no call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_files: Option<usize>,
    /// Languages of changed files whose importers a `+importers` scope could not add, because no
    /// resolver reads them: their importers are unknown, not none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_importers_unknown: Vec<String>,
    /// Opaque cursor to pass back on the next call when more results are available.
    /// Stable across rescans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    /// Lifecycle notice when the server isn't fully ready (warming/building/rescanning); absent when
    /// ready. Lets a caller tell "index still loading — retry" from a genuine empty result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct FindCallersResponse {
    /// The definition the callers were pinned to.
    pub definition: DefinitionView,
    /// Why no hit was checked against the definition: `unsupported for <language>`, `no resolution
    /// facts for this file`, `no resolution facts for this definition` (the file has facts and none
    /// names it), or that the index's resolve pass has not finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    /// As on a name scan: the most common `resolution` on the page, unwritten when `name_only`.
    #[serde(skip_serializing_if = "default_is_implied")]
    pub resolution_default: Option<Resolution>,
    /// As on a name scan: rows per `resolution` on the page, before the filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_counts: Option<ResolutionCounts>,
    /// Hits proven to bind to `definition`. Absent, not 0, when resolution did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_total: Option<u32>,
    /// Matches across every page. A lower bound when `truncated`; an upper bound when a daemon that
    /// predates exact matching answered, whose substring hits are dropped page by page.
    pub total: u32,
    /// As on a `code_refs` name scan: the scan stopped at its cap, so `total` is a lower bound.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    /// The call sites under the file each is in.
    #[serde(
        serialize_with = "crate::engine::by_path::serialize",
        deserialize_with = "references_by_path"
    )]
    pub hits: Vec<ReferenceHit>,
    /// What the answer cannot state exactly: `encoding` did not apply to a row in a file edited
    /// since the scan, which keeps its byte column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Files the `changed` scope holds, when one was passed: `0` is a change that touched nothing,
    /// told apart from a change with no call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_files: Option<usize>,
    /// Languages of changed files whose importers a `+importers` scope could not add, because no
    /// resolver reads them: their importers are unknown, not none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_importers_unknown: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct DefinitionView {
    pub path: RelPath,
    pub name: String,
    pub kind: String,
    /// 1-based line of the definition.
    pub line: u32,
    /// 1-based column of the definition.
    pub column: u32,
    /// The definition's stable `symbol_id`, as `code_outline` lists it; pass it as `name` to pin the
    /// same definition again.
    pub symbol_id: String,
    /// The container chain and the name (`Parser::parse`, `Parser.parse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    /// The whole definition, from its first decorator or attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<super::code::SymbolSpan>,
}

/// A resolved definition site returned by `goto_definition`.
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct DefinitionLocation {
    pub path: RelPath,
    /// 1-based.
    pub line: u32,
    /// 1-based.
    pub column: u32,
    /// The definition identifier text, when the engine recorded its span (empty otherwise).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The definition's stable `symbol_id`; absent when the resolved byte is no indexed symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_id: Option<String>,
    /// The container chain and the name (`Parser::parse`, `Parser.parse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    /// The whole definition, from its first decorator or attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<super::code::SymbolSpan>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct GotoDefinitionResponse {
    /// Echo of the queried file.
    pub path: RelPath,
    /// 1-based line of the queried position.
    pub line: u32,
    /// 1-based column of the queried position, in `encoding`'s unit.
    pub column: u32,
    /// The resolved definition, or absent when the position holds no resolved binding
    /// (module-global, unresolved name, or a language without resolution coverage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<DefinitionLocation>,
    /// Why there is no `definition`, when the file's language has no scope resolution:
    /// `unsupported for <language>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    /// `path_match` when the reference is an HTTP call and `definition` the route its method and
    /// path match (ADR-0048).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Resolution>,
    /// The routes an HTTP call matches equally well, when there are several: `definition` is then
    /// absent, since the path alone cannot tell which service answers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ambiguous: Vec<DefinitionLocation>,
    /// What the answer cannot state exactly: `encoding` did not apply to a row in a file edited
    /// since the scan, which keeps its byte column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct FindImplementationsParams {
    /// The trait / interface / base-class name to find implementations of.
    pub trait_name: String,
    /// Match trait names containing `trait_name` instead of only the trait of that name.
    #[serde(default)]
    pub substring: bool,
    /// Optional language filter (e.g. "rust", "typescript"). When set, only matches
    /// from files in that language are returned.
    #[serde(default)]
    pub language: Option<String>,
    /// Cap on results returned. Default 100, max 1000.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Optional token budget bounding the returned `hits` list (not the whole envelope).
    /// Hits are kept in scan order until the budget is hit; the rest are dropped and the
    /// response carries `budgeted: true` plus a `next_cursor` to page them.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Resume token returned by the previous call's `next_cursor`. Stable across rescans
    /// because the underlying Fjall keys are content-addressed.
    #[serde(default)]
    pub cursor: Option<Cursor>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct FindImplementationsResponse {
    /// Matches across every page. A lower bound when `truncated`; an upper bound when a daemon that
    /// predates exact matching answered, whose substring hits are dropped page by page.
    pub total: usize,
    /// True when the scan stopped at its cap before the end of the matches: `total` is then a
    /// lower bound, and `next_cursor` resumes the scan.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// `scan_cap` whenever `truncated` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// True when a `max_tokens` budget dropped trailing `hits`. Page the rest with `next_cursor`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    /// True when the requested `limit` exceeded the maximum of 1000 and was lowered to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_clamped: bool,
    /// The implementations under the file each is in.
    #[serde(
        serialize_with = "crate::engine::by_path::serialize",
        deserialize_with = "implementations_by_path"
    )]
    pub hits: Vec<ImplementationHit>,
    /// What the answer cannot state exactly: `encoding` did not apply to a row in a file edited
    /// since the scan, which keeps its byte column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Why some implementations may be missing: the index's precise resolver gave up on those
    /// files, with the count per reason and the first few paths. Absent when none degraded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    /// Opaque cursor to pass back on the next call when more results are available.
    /// Stable across rescans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    /// Lifecycle notice when the server isn't fully ready (warming/building/rescanning); absent when
    /// ready. Lets a caller tell "index still loading — retry" from a genuine empty result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
}

#[derive(Debug, PartialEq, schemars::JsonSchema)]
pub struct ImplementationHit {
    /// The file the implementation is in: the key it is listed under.
    pub path: RelPath,
    /// The trait implemented. Written only when it is not the name asked for (a `substring`
    /// match); `ImplementationHit::named` clears it otherwise.
    pub trait_name: String,
    pub impl_type: String,
    /// 1-based row of the `impl`/`class`/`extends` declaration, written as `line`; `0` when the
    /// outline holds no record of it.
    pub start_row: u32,
    /// Byte column from the start of the line: 0-based here, written 1-based as `column`, and only
    /// when another implementation is on the same line.
    pub start_col: u32,
    /// The implementing type's stable `symbol_id`, as `code_outline` lists it; absent when the
    /// outline does not position the declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_id: Option<String>,
    /// The container chain and the name (`Parser::parse`, `Parser.parse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    /// The whole declaration, from its first decorator or attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<super::code::SymbolSpan>,
    /// The file changed since it was indexed, so `line` is where the declaration was when it was
    /// scanned.
    pub stale: bool,
}

impl ImplementationHit {
    /// This hit as listed for a query of `name`: the trait is left out when it is `name`.
    pub(crate) fn named(mut self, name: &str) -> Self {
        if self.trait_name == name {
            self.trait_name.clear();
        }
        self
    }
}

/// Written by hand so an implementation with no recorded position omits `line` instead of
/// reporting line 0, and so a trait that is the name asked for is not repeated on every row.
impl crate::engine::by_path::Located for ImplementationHit {
    fn located(&self) -> &RelPath {
        &self.path
    }

    fn line(&self) -> u32 {
        self.start_row
    }

    fn serialize_row<S: serde::Serializer>(&self, serializer: S, column: bool) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(None)?;
        if self.start_row != 0 {
            map.serialize_entry("line", &self.start_row)?;
            if column {
                map.serialize_entry("column", &self.start_col.saturating_add(1))?;
            }
        }
        map.serialize_entry("impl_type", &self.impl_type)?;
        if !self.trait_name.is_empty() {
            map.serialize_entry("trait_name", &self.trait_name)?;
        }
        if let Some(symbol_id) = &self.symbol_id {
            map.serialize_entry("symbol_id", symbol_id)?;
        }
        if let Some(qualified_name) = &self.qualified_name {
            map.serialize_entry("qualified_name", qualified_name)?;
        }
        if let Some(span) = &self.span {
            map.serialize_entry("span", span)?;
        }
        if self.stale {
            map.serialize_entry("stale", &true)?;
        }
        map.end()
    }
}

/// An implementation on its own, as the token budget costs it.
impl Serialize for ImplementationHit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::engine::by_path::Located::serialize_row(self, serializer, false)
    }
}

/// Answer of `code_refs`, by relation: call sites of a name, the callers of one definition, the
/// implementations of a trait, the importers of a module, or the definition a reference binds to.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum CodeRefsResult {
    References(FindReferencesResponse),
    Callers(FindCallersResponse),
    Implementations(FindImplementationsResponse),
    Importers(DependentsResponse),
    GraphImporters(GraphImportersResponse),
    Cycles(CyclesResponse),
    Definition(GotoDefinitionResponse),
}

/// The wire form of one call site: its file is the group key.
#[derive(Deserialize)]
struct ReferenceRow {
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    column: Option<u32>,
    #[serde(default)]
    callee: Option<String>,
    #[serde(default)]
    resolution: Option<Resolution>,
    #[serde(default)]
    ambiguous: bool,
    #[serde(default)]
    stale: bool,
}

impl<'de> Deserialize<'de> for ReferenceHit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let row = ReferenceRow::deserialize(deserializer)?;
        Ok(Self {
            path: RelPath::default(),
            line: row.line.unwrap_or(0),
            column: row.column.map(|column| column.saturating_sub(1)).unwrap_or(0),
            callee: row.callee.unwrap_or_default(),
            resolution: row.resolution.unwrap_or(Resolution::NameOnly),
            elide_resolution: row.resolution.is_none(),
            shared_line: row.column.is_some(),
            stale: row.stale,
            ambiguous: row.ambiguous,
        })
    }
}

/// Read the grouped call sites of one page back: `{"<path>": [row, ...]}`.
fn references_by_path<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<ReferenceHit>, D::Error> {
    let mut rows = Vec::new();
    for (path, group) in std::collections::BTreeMap::<RelPath, Vec<ReferenceRow>>::deserialize(deserializer)? {
        for row in group {
            rows.push(ReferenceHit {
                path: path.clone(),
                line: row.line.unwrap_or(0),
                column: row.column.map(|column| column.saturating_sub(1)).unwrap_or(0),
                callee: row.callee.unwrap_or_default(),
                resolution: row.resolution.unwrap_or(Resolution::NameOnly),
                elide_resolution: row.resolution.is_none(),
                shared_line: row.column.is_some(),
                stale: row.stale,
                ambiguous: row.ambiguous,
            });
        }
    }
    Ok(rows)
}

/// The wire form of one implementation: its file is the group key.
#[derive(Deserialize)]
struct ImplementationRow {
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    column: Option<u32>,
    impl_type: String,
    #[serde(default)]
    trait_name: Option<String>,
    #[serde(default)]
    symbol_id: Option<String>,
    #[serde(default)]
    qualified_name: Option<String>,
    #[serde(default)]
    span: Option<super::code::SymbolSpan>,
    #[serde(default)]
    stale: bool,
}

impl From<(RelPath, ImplementationRow)> for ImplementationHit {
    fn from((path, row): (RelPath, ImplementationRow)) -> Self {
        Self {
            path,
            trait_name: row.trait_name.unwrap_or_default(),
            impl_type: row.impl_type,
            start_row: row.line.unwrap_or(0),
            start_col: row.column.map(|column| column.saturating_sub(1)).unwrap_or(0),
            symbol_id: row.symbol_id,
            qualified_name: row.qualified_name,
            span: row.span,
            stale: row.stale,
        }
    }
}

impl<'de> Deserialize<'de> for ImplementationHit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ImplementationRow::deserialize(deserializer).map(|row| (RelPath::default(), row).into())
    }
}

/// Read the grouped implementations of one page back: `{"<path>": [row, ...]}`.
fn implementations_by_path<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ImplementationHit>, D::Error> {
    let mut rows = Vec::new();
    for (path, group) in std::collections::BTreeMap::<RelPath, Vec<ImplementationRow>>::deserialize(deserializer)? {
        rows.extend(group.into_iter().map(|row| (path.clone(), row).into()));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_hit_writes_its_line_and_leaves_its_file_to_the_group() {
        let implementation = ImplementationHit {
            path: "a.rs".into(),
            trait_name: "T".to_string(),
            impl_type: "S".to_string(),
            start_row: 4,
            start_col: 0,
            symbol_id: None,
            qualified_name: None,
            span: None,
            stale: false,
        };
        assert_eq!(
            serde_json::to_value(&implementation).unwrap(),
            json!({ "line": 4, "impl_type": "S", "trait_name": "T" })
        );
        assert_eq!(
            serde_json::to_value(implementation.named("T")).unwrap(),
            json!({ "line": 4, "impl_type": "S" }),
            "the trait asked for is not repeated"
        );
        let call = ReferenceHit {
            path: "a.rs".into(),
            line: 9,
            column: 2,
            callee: "f".to_string(),
            resolution: Resolution::Elsewhere,
            elide_resolution: false,
            shared_line: false,
            stale: false,
            ambiguous: false,
        };
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            json!({ "line": 9, "callee": "f", "resolution": "elsewhere" })
        );
        assert_eq!(
            serde_json::to_value(call.named("f")).unwrap(),
            json!({ "line": 9, "resolution": "elsewhere" }),
            "the callee asked for is not repeated"
        );
    }

    #[test]
    fn a_hit_without_a_position_omits_it_rather_than_reporting_line_zero() {
        let implementation = ImplementationHit {
            path: "a.rs".into(),
            trait_name: "T".to_string(),
            impl_type: "S".to_string(),
            start_row: 0,
            start_col: 0,
            symbol_id: None,
            qualified_name: None,
            span: None,
            stale: false,
        };
        assert_eq!(
            serde_json::to_value(&implementation).unwrap(),
            json!({ "impl_type": "S", "trait_name": "T" })
        );
        let call = ReferenceHit {
            path: "a.rs".into(),
            line: 0,
            column: 0,
            callee: "f".to_string(),
            resolution: Resolution::NameOnly,
            elide_resolution: true,
            shared_line: false,
            stale: false,
            ambiguous: false,
        };
        assert_eq!(serde_json::to_value(&call).unwrap(), json!({ "callee": "f" }));
    }

    #[test]
    fn the_resolution_filter_takes_a_comma_list_and_names_a_bad_value() {
        let filter = ResolutionFilter::parse("same_file, imported").unwrap();
        assert!(filter.admits(Resolution::SameFile) && filter.admits(Resolution::Imported));
        assert!(!filter.admits(Resolution::NameOnly));
        let error = ResolutionFilter::parse("same_file,proven").unwrap_err();
        assert!(
            error.contains("`proven`") && error.contains("scope_resolved"),
            "{error}"
        );
        assert!(ResolutionFilter::parse("").is_err(), "an empty list admits nothing");
    }

    #[test]
    fn name_unique_is_a_resolution_the_filter_admits_apart_from_name_only() {
        let filter = ResolutionFilter::parse("name_unique").unwrap();
        assert!(filter.admits(Resolution::NameUnique) && !filter.admits(Resolution::NameOnly));
        assert_eq!(Resolution::NameUnique.as_str(), "name_unique");
        assert_eq!(Resolution::ALL.len(), 8);
    }

    #[test]
    fn resolution_counts_are_written_by_value_name() {
        let counts = ResolutionCounts::from([(Resolution::NameOnly, 3), (Resolution::SameFile, 1)]);
        assert_eq!(
            serde_json::to_value(&counts).unwrap(),
            json!({ "same_file": 1, "name_only": 3 })
        );
    }
}
