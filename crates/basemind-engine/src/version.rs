//! The persisted format versions, and the release minor.
//!
//! Each persisted format has a constant of its own, bumped in the change that alters what is
//! written, not by a release: [`BLOB_FORMAT`] (`crate::extract::SCHEMA_VER`, the blob namespace
//! `cache/blobs/v<format>/`), [`INDEX_FORMAT`] (`crate::index::INDEX_SCHEMA_VER`, the group index),
//! [`GIT_CACHE_FORMAT`] (`crate::git_cache::GIT_CACHE_SCHEMA`) and [`GIT_HISTORY_FORMAT`]
//! (`crate::git_history::GIT_HISTORY_SCHEMA`). A mismatch is durable, not destructive: `Store::open`
//! resets the view's file map or the group's Fjall index (`cache/groups/<group>/index.fjall`) of the
//! store whose format changed, and the next scan re-extracts what it held, overwriting stale-format
//! blobs in place at their content-hash path. Orphaned blobs are reclaimed by `store_gc::run_gc`, so
//! the content-addressed blob store is never `rm -rf`'d out from under a live cache. A newer format
//! than this binary knows is refused, never wiped.
//!
//! A change to what an extractor emits for UNCHANGED files, without changing how a blob is
//! serialized, bumps [`crate::extract::EXTRACT_EPOCH`] instead: the scan re-extracts only the files
//! whose entry or blob predates it, with no cache wipe.
//!
//! [`RELEASE_MINOR`] tracks the release version (`0.X.y` is `X`, `M.X.y` is `M * 100 + X`) for the
//! release tooling and the upgrade tests. It is an input to no format.

/// The release minor: `0.X.y` → `X` (and `M.X.y` → `M * 100 + X` once `1.0` ships). Not a format
/// version; see the module documentation.
pub const RELEASE_MINOR: u16 = 35;

/// Version of the blob format and of its namespace directory (`cache/blobs/v<format>/`), which is
/// also the schema of every view's file map. Bumped when a blob's serialized shape changes. Bumping
/// it re-extracts every file.
///
/// - v3: per-view index directories under `.basemind/views/`.
/// - v4: path keys in the index and msgpack store became `RelPath` (BString): the wire format is
///   identical for ASCII/UTF-8 paths but non-UTF-8 paths now round-trip via a discriminated
///   `{"bytes": [u8...]}` object.
pub const BLOB_FORMAT: u16 = 34;

/// Version of the group index's on-disk layout. Bump this (per the `index-keyspace-evolution` skill)
/// in the change that alters the on-disk keyspace layout. Its history, as the revisions that were added to the release minor: `+1` was the `imports_by_path` companion partition; `+2` the
/// `implementations_by_trait` / `implementations_by_path` partitions for `find_implementations`;
/// `+3` the `refs_by_def` / `refs_by_path` partitions for the code-intelligence tier's
/// scope/import-resolved `find_references` / `goto_definition`; `+4` the `code_bm25_postings` /
/// `code_bm25_by_path` partitions for the code-search BM25 keyword lane (`search_code mode=keyword`);
/// `+5` the per-keyspace `KEYSPACE_MEMTABLE_BYTES` sizing — fjall persists `max_memtable_size`
/// into its meta keyspace at *create* time and recovers it on reopen, ignoring the create options
/// for a keyspace that already exists, so an index built by an earlier build would keep the 64 MiB
/// default forever unless the schema mismatch forces it to be recreated; `+6` the LZ4-at-every-level
/// block compression (`index_keyspace_options`), persisted at create time for the same reason;
/// `+7` the key-per-restart data blocks of the scan-read keyspaces (`DENSE_RESTART_KEYSPACES`),
/// persisted at create time too, and the write-only `imports_by_module` / `imports_by_path`
/// partitions dropped (ADR-0028 rule 6).
pub const INDEX_FORMAT: u32 = 42;

/// Version of the term-index sidecar (`views/<view>/term_index.bin`, `engine::term_index_disk`). A
/// file of another version is ignored and rewritten from the outlines, so a change to the record
/// layout, or to the set of [`SymbolKind`](crate::extract::SymbolKind) codes it writes, bumps this
/// and touches nothing else: the sidecar is a cache of the file map, never read as the index.
pub const TERM_INDEX_FORMAT: u32 = 1;

/// Version of the distinct-name sidecar (`views/<view>/term_names.bin`, `engine::name_index`). A file
/// of another version is ignored and rewritten from the term index, so a change to its layout bumps
/// this and touches nothing else: like the term index it is a cache of the file map.
pub const NAME_INDEX_FORMAT: u32 = 1;

/// Version of the git-cache payloads. A mismatch on read is a cache miss: the value is recomputed
/// from `gix` and rewritten, so this rebuilds lazily and cheaply with no destructive wipe.
///
/// Bumped since commit file lists stopped naming directories and started naming a merge's files
/// only when they differ from every parent (`+2`); a root commit's list stopped naming the
/// directories of its tree (`+3`); an author name or email that is not UTF-8 is decoded instead of
/// cached as `?` or empty (`+4`); answers computed in a shallow clone stopped being cached, which
/// would otherwise outlive `git fetch --unshallow` (`+5`).
pub const GIT_CACHE_FORMAT: u16 = 39;

/// Version of the git-history store, independent of the code-map index. An older on-disk format
/// wipes `git-history.fjall/` on open and the next scan rebuilds; a newer one is refused. Its
/// history is in the documentation of `crate::git_history::GIT_HISTORY_SCHEMA`.
pub const GIT_HISTORY_FORMAT: u32 = 49;

/// Reported when the running executable cannot be located or read.
pub const UNKNOWN_BUILD_ID: &str = "unknown";

/// A short identity for the RUNNING BINARY, distinguishing builds that share a version string.
///
/// `version` alone cannot tell two builds apart. A `cargo install --path .` build and the published
/// release both report the same `X.Y.Z`, so a resident daemon left over from the previous build is
/// indistinguishable from one built out of the current tree — and gets reused, silently answering
/// with stale code while every version check agrees. Diagnosing that means noticing the daemon's
/// start time predates the install, which is not something anyone thinks to check.
///
/// This hashes the executable's own bytes, so two binaries differ here exactly when their content
/// does — including a rebuild of the same commit with a dirty tree, which a git SHA would miss.
///
/// Streamed rather than read into memory (a debug binary is ~150 MB) and computed once, because
/// nothing on a hot path needs it: this exists for the diagnostic surfaces.
pub fn build_id() -> &'static str {
    static BUILD_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BUILD_ID.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return UNKNOWN_BUILD_ID.to_string();
        };
        let Ok(mut file) = std::fs::File::open(&exe) else {
            return UNKNOWN_BUILD_ID.to_string();
        };
        let mut hasher = blake3::Hasher::new();
        if std::io::copy(&mut file, &mut hasher).is_err() {
            return UNKNOWN_BUILD_ID.to_string();
        }
        hasher.finalize().to_hex()[..12].to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four formats: the values the last release that derived them from the release minor wrote,
    /// plus every bump since. A change to a value here is a format bump and belongs to the change that
    /// alters the format.
    #[test]
    fn the_formats_start_at_the_values_the_release_minor_derived() {
        assert_eq!(BLOB_FORMAT, 34);
        assert_eq!(INDEX_FORMAT, 42);
        assert_eq!(GIT_CACHE_FORMAT, 39);
        assert_eq!(GIT_HISTORY_FORMAT, 49);
    }

    #[test]
    fn each_persisted_schema_reads_its_own_format() {
        assert_eq!(crate::extract::SCHEMA_VER, BLOB_FORMAT);
        assert_eq!(crate::index::INDEX_SCHEMA_VER, INDEX_FORMAT);
        assert_eq!(crate::git_cache::GIT_CACHE_SCHEMA, GIT_CACHE_FORMAT);
        assert_eq!(crate::git_history::GIT_HISTORY_SCHEMA, GIT_HISTORY_FORMAT);
    }

    #[test]
    fn build_id_is_stable_within_a_process_and_not_the_unknown_sentinel() {
        let first = build_id();
        assert_eq!(first, build_id(), "cached, so repeated calls cannot disagree");
        assert_ne!(
            first, UNKNOWN_BUILD_ID,
            "the test binary is readable, so a real hash must be produced"
        );
        assert_eq!(first.len(), 12, "short hash, stable width for rendering");
    }
}

#[cfg(test)]
#[path = "format_guard_tests.rs"]
mod format_guard_tests;

#[cfg(test)]
#[path = "format_golden_tests.rs"]
mod format_golden_tests;
