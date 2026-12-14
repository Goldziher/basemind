//! Haskell references from a GHC `hiedb` database (issue #819).
//!
//! `hiedb` indexes the `.hie` files `ghc -fwrite-ide-info` writes into one SQLite file. Three of its
//! tables carry what an edge needs:
//!
//! - `mods(hieFile, mod, unit, is_boot, hs_src, is_real, ...)`: the Haskell source of each module;
//! - `defs(hieFile, occ, sl, sc, el, ec)`: where a name is defined in a module's source;
//! - `refs(hieFile, occ, mod, unit, sl, sc, el, ec, is_generated)`: a use of the name `occ` of module
//!   `mod` in `unit`, at a source span of `hieFile`; a generated use (compiler-derived code) has no
//!   place in the source and is left out.
//!
//! A use is joined to the definition by the name and the module that defines it, in one query run by
//! the `sqlite3` command-line tool in read-only mode, so no SQLite library is linked. GHC counts
//! lines and columns from one, and columns in characters ([`PositionEncoding::Utf32`]).
//! A use of a name defined outside the indexed modules (a package dependency) has no `defs` row and
//! yields no edge. The tables are those `HieDb.Create` makes (`wz1000/HieDb`); the tested `hiedb` is
//! recorded in `docs/manual/code.md`.

use std::path::Path;
use std::time::Duration;

use super::capture::{CaptureError, capture};
use super::compiler_edges::{Site, SiteEdge};

/// The `sqlite3` program the database is read with.
const SQLITE: &str = "sqlite3";
/// Most bytes of rows one read accepts.
const MAX_OUTPUT_BYTES: u64 = 1 << 30;
/// The tab that separates the columns of a row.
const SEPARATOR: &str = "\t";

/// The join of every use to its definition site: use path, line, column, definition path, line, column.
pub const QUERY: &str = "SELECT use_mod.hs_src, r.sl, r.sc, def_mod.hs_src, d.sl, d.sc \
    FROM refs r \
    JOIN mods use_mod ON use_mod.hieFile = r.hieFile \
    JOIN mods def_mod ON def_mod.\"mod\" = r.\"mod\" AND def_mod.unit = r.unit AND def_mod.is_boot = 0 \
    JOIN defs d ON d.hieFile = def_mod.hieFile AND d.occ = r.occ \
    WHERE use_mod.is_real = 1 AND def_mod.is_real = 1 AND r.is_generated = 0 \
    ORDER BY use_mod.hs_src, r.sl, r.sc";

/// Why a `hiedb` database could not be read.
#[derive(Debug, thiserror::Error)]
pub enum HiedbError {
    #[error("could not read the hiedb database: {0}")]
    Read(#[from] CaptureError),
}

/// What [`parse_rows`] made of the query's output.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub edges: Vec<SiteEdge>,
    /// Lines that were not six columns of path and positions.
    pub malformed: u64,
}

/// Read every use-to-definition pair of the database at `db` with `sqlite3`.
pub fn read_edges(db: &Path, timeout: Duration) -> Result<Rows, HiedbError> {
    let args = vec![
        "-readonly".to_string(),
        "-noheader".to_string(),
        "-separator".to_string(),
        SEPARATOR.to_string(),
        db.to_string_lossy().into_owned(),
        QUERY.to_string(),
    ];
    let output = capture(SQLITE, &args, timeout, MAX_OUTPUT_BYTES)?;
    Ok(parse_rows(&output))
}

/// The edges of the tab-separated rows [`QUERY`] returns.
pub fn parse_rows(text: &str) -> Rows {
    let mut rows = Rows::default();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match parse_row(line) {
            Some(edge) => rows.edges.push(edge),
            None => rows.malformed += 1,
        }
    }
    rows
}

fn parse_row(line: &str) -> Option<SiteEdge> {
    let mut fields = line.split(SEPARATOR);
    let use_site = site(&mut fields)?;
    let def_site = site(&mut fields)?;
    fields.next().is_none().then_some(SiteEdge { use_site, def_site })
}

fn site<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<Site> {
    let path = fields.next().filter(|path| !path.is_empty())?;
    let line = fields.next()?.parse().ok()?;
    let column = fields.next()?.parse().ok()?;
    Some(Site {
        path: path.to_string(),
        line,
        column,
    })
}

#[cfg(test)]
#[path = "hiedb_tests.rs"]
mod tests;
