//! The one error type of the engine's operations.
//!
//! A variant says what the caller can do about the failure, not where it happened. Each carries the
//! message an agent reads unchanged: the MCP adapter reports it as an `isError` result and the CLI
//! prints it, so a message names the next call to make. A wrapped store, index, git or I/O error is
//! first worded the same way (`EngineError::settled`), its library message going to the log. The
//! adapter maps the variants onto MCP error codes, which the CLI turns into exit codes
//! (`src/mcp/adapter.rs`).

use super::error_kind::ErrorKind;

/// Key of the error `data` field that marks a failure as contention for the workspace writer lock:
/// the adapters write it and the CLI reads it back to exit `3`.
pub const BUSY_DATA: &str = "busy";

/// Why an engine operation did not answer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EngineError {
    /// The arguments cannot be answered as given: a path outside the repository or not in the
    /// index, a stale or foreign cursor, an unknown revision. The caller fixes the call.
    #[error("{0}")]
    InvalidArgument(String),
    /// The operation is not available in this workspace or session: no git repository, a
    /// read-only store asked to write.
    #[error("{0}")]
    Unavailable(String),
    /// The index cannot be read right now (empty, damaged or unreadable); retry later.
    #[error("{0}")]
    IndexUnavailable(String),
    /// Another process holds what the operation reads (the index, the writer lock): retry, or route
    /// the call through the daemon. The CLI exits `3` for it.
    #[error("{0}")]
    Busy(String),
    /// The caller cancelled the operation before it finished.
    #[error("request_cancelled")]
    Cancelled,
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Index(#[from] crate::index::IndexError),
    #[error(transparent)]
    Git(#[from] crate::git::GitError),
    #[error(transparent)]
    GitCache(#[from] crate::git_cache::CacheError),
    #[error(transparent)]
    Scan(#[from] crate::scanner::ScanError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A failure inside the engine the caller cannot fix (serialization, an invariant).
    #[error("{0}")]
    Internal(String),
}

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "the operations moved so far construct only some variants")
)]
impl EngineError {
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::InvalidArgument(message.into())
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::Unavailable(message.into())
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::Busy(message.into())
    }

    pub fn index_unavailable(message: impl Into<String>) -> Self {
        Self::IndexUnavailable(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    /// The refusal of a tool whose retrieval stack is not in this build: it is advertised in every
    /// build, and answers this rather than an empty result an agent would read as "nothing found".
    #[cfg_attr(
        all(feature = "code-search", feature = "documents", feature = "memory"),
        allow(dead_code, reason = "only the gated-off arms name a missing feature")
    )]
    pub(crate) fn feature_missing(tool: &str, feature: &str) -> Self {
        Self::Unavailable(format!(
            "`{tool}` needs the `{feature}` Cargo feature, which is not compiled into this basemind binary. \
             Rebuild with `--features {feature}`; the published release binary includes it."
        ))
    }
}

/// A retrieval failure as the caller reads it: a model that is not to be had is unavailable, an
/// input the model refuses is an invalid argument, a cancellation is a cancellation and the rest
/// are internal, the cause kept in the message for the log. The conversion drops the retry flag: an
/// embedding failure becomes a non-retryable `Internal`, so a host that retries reads
/// [`RetrievalError::retryable`] before converting.
///
/// [`RetrievalError::retryable`]: crate::scan_retrieval::RetrievalError::retryable
impl From<crate::scan_retrieval::RetrievalError> for EngineError {
    fn from(error: crate::scan_retrieval::RetrievalError) -> Self {
        use crate::scan_retrieval::RetrievalError;
        match error {
            RetrievalError::ModelUnavailable(_) => Self::Unavailable(error.to_string()),
            RetrievalError::InvalidInput(_) => Self::InvalidArgument(error.to_string()),
            RetrievalError::Cancelled => Self::Cancelled,
            other => Self::Internal(other.to_string()),
        }
    }
}

/// What to do about an index or store that cannot be read.
pub const INDEX_REPAIR: &str = "run `basemind doctor`; `basemind scan` rebuilds it";

/// What to do about one damaged blob. A full scan answers an unchanged file after a presence check
/// that a truncated blob passes; a rescan that names the file reads and rebuilds an `.fm` or `.doc`
/// blob it cannot decode (`scanner_incremental`). A chunk sidecar is checked for presence only
/// today, so this names the repair the user can run rather than a guarantee per tier.
pub const BLOB_REPAIR: &str = "run `basemind doctor`; `basemind rescan <path>` rebuilds the damaged blob";

/// What to do when the error cannot tell a damaged entry from a damaged index: a decode failure
/// carries no path, so both repairs are named.
pub const REPAIR_EITHER: &str =
    "run `basemind doctor`; `basemind rescan <path>` rebuilds a damaged entry, `basemind scan` a damaged index";

impl EngineError {
    /// This error as one of the variants that carry their message, worded for the agent that reads it:
    /// a store, index, git or I/O failure says what the caller can do, not which library failed or
    /// which file it was reading. The full text of a wrapped error goes to the log.
    pub fn settled(self) -> Self {
        let Some(settled) = self.settle_wrapped() else {
            return self;
        };
        tracing::warn!(error = %self, reported = %settled, "an engine operation failed");
        settled
    }

    /// The message variant a wrapped error settles to; `None` for a variant that already is one.
    fn settle_wrapped(&self) -> Option<Self> {
        match self {
            Self::Store(error) => Some(store_error(error)),
            Self::Index(error) => Some(index_error(error)),
            Self::Git(error) => Some(git_error(error)),
            Self::GitCache(error) => Some(git_cache_error(error)),
            Self::Scan(error) => Some(scan_error(error)),
            Self::Io(error) => Some(Self::Internal(error.to_string())),
            _ => None,
        }
    }

    /// What the caller can do about this error: the stable code and retry flag a host maps to its
    /// transport's codes without matching variants. A wrapped error reports the kind it settles to
    /// ([`EngineError::settled`]), so this agrees with what the adapters send.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::InvalidArgument(_) => ErrorKind::InvalidArgument,
            Self::Unavailable(_) => ErrorKind::Unavailable,
            Self::IndexUnavailable(_) => ErrorKind::IndexUnavailable,
            Self::Busy(_) => ErrorKind::Busy,
            Self::Cancelled => ErrorKind::Cancelled,
            Self::Internal(_) => ErrorKind::Internal,
            wrapped => wrapped
                .settle_wrapped()
                .map_or(ErrorKind::Internal, |settled| settled.kind()),
        }
    }

    /// This error with `context: ` in front of its message.
    pub fn in_context(self, context: &str) -> Self {
        let prefixed = |message: String| format!("{context}: {message}");
        match self {
            Self::InvalidArgument(message) => Self::InvalidArgument(prefixed(message)),
            Self::Unavailable(message) => Self::Unavailable(prefixed(message)),
            Self::IndexUnavailable(message) => Self::IndexUnavailable(prefixed(message)),
            Self::Busy(message) => Self::Busy(prefixed(message)),
            Self::Internal(message) => Self::Internal(prefixed(message)),
            other => other,
        }
    }
}

/// An index that cannot be read, with what is wrong with it and the repair.
fn unreadable(what: &str) -> EngineError {
    unreadable_with(what, INDEX_REPAIR)
}

fn unreadable_with(what: &str, repair: &str) -> EngineError {
    EngineError::IndexUnavailable(format!("{what}: {repair}"))
}

fn io_failure(source: &std::io::Error) -> EngineError {
    unreadable(&format!("the index could not be read or written ({})", source.kind()))
}

fn undecodable() -> EngineError {
    unreadable_with("the index holds a record this basemind cannot decode", REPAIR_EITHER)
}

/// An index a scan stopped writing to ([`crate::scanner::ScanError::IndexFault`]): the disk is
/// full, or a failed write poisoned the handle. The latched reason quotes the library's error, so
/// the message leaves it out.
fn index_fault(reason: &str) -> EngineError {
    if crate::index::fault::is_storage_full(reason) {
        return EngineError::IndexUnavailable(format!(
            "the index cannot be written because the disk is full; free disk space, then {INDEX_REPAIR}"
        ));
    }
    unreadable("a write to the code index failed, so it takes no more writes")
}

/// The contention of Fjall's own lock on the index database, which carries no holder to name.
fn index_held() -> EngineError {
    EngineError::Busy(
        "another basemind process holds the code index; retry, or start the daemon with \
         `basemind comms start` so it serves every session"
            .to_string(),
    )
}

/// A store failure as the caller reads it.
pub(crate) fn store_error(error: &crate::store::StoreError) -> EngineError {
    use crate::store::StoreError;
    match error {
        StoreError::Io { source, .. } => io_failure(source),
        StoreError::Decode(_) => undecodable(),
        StoreError::SchemaMismatch { .. } => unreadable("the index was written under an older schema"),
        StoreError::StaleBlobLayout { .. } => unreadable("the file map names blobs of an older store layout"),
        StoreError::CorruptBlob { .. } => unreadable_with("a stored blob is corrupt", BLOB_REPAIR),
        StoreError::Decompression { .. } => unreadable_with("a stored blob does not decompress", BLOB_REPAIR),
        StoreError::UnreadableFileMap { .. } => unreadable("the file map is unreadable"),
        StoreError::Locked { .. } => EngineError::Busy(error.to_string()),
        StoreError::FileMapUnsettled { .. } => {
            EngineError::Busy("the file map was rewritten while it was read; retry the call".to_string())
        }
        StoreError::NewerSchema { .. } => EngineError::Unavailable(error.to_string()),
        StoreError::ViewNotScanned { .. } | StoreError::RevisionViewUnowned { .. } => {
            EngineError::IndexUnavailable(error.to_string())
        }
        StoreError::RevisionViewConflict { .. } | StoreError::RevisionViewRequiresRevision { .. } => {
            EngineError::InvalidArgument(error.to_string())
        }
        StoreError::Index(index) => index_error(index),
        StoreError::Encode(_) | StoreError::BlobTooLarge | StoreError::Compression(_) => {
            EngineError::Internal(error.to_string())
        }
    }
}

/// An inverted-index failure as the caller reads it.
fn index_error(error: &crate::index::IndexError) -> EngineError {
    use crate::index::IndexError;
    match error {
        IndexError::Fjall(fjall::Error::Locked) => index_held(),
        IndexError::Fjall(_) => unreadable("the code index could not be read"),
        IndexError::Corrupt(_) => unreadable("the code index is damaged"),
        IndexError::Io { source, .. } => io_failure(source),
        IndexError::Decode(_) => undecodable(),
        IndexError::StillOpen { .. } => EngineError::IndexUnavailable(
            "another handle on the code index is still open in this process; retry the call".to_string(),
        ),
        IndexError::NewerSchema { .. } | IndexError::NewerMemoryStore { .. } => {
            EngineError::Unavailable(error.to_string())
        }
        IndexError::NeedsRescan { .. } | IndexError::BehindFileMap { .. } => {
            EngineError::IndexUnavailable(error.to_string())
        }
        IndexError::Encode(_) => EngineError::Internal(error.to_string()),
    }
}

/// A git failure as the caller reads it: no repository is an operation this workspace lacks, a path
/// outside it is the caller's to fix.
fn git_error(error: &crate::git::GitError) -> EngineError {
    use crate::git::GitError;
    match error {
        GitError::NotARepo(_) => EngineError::Unavailable("this workspace is not inside a git repository".to_string()),
        GitError::OutsideRepo(_) => EngineError::InvalidArgument(error.to_string()),
        GitError::NoWorkTree { .. } => EngineError::Unavailable(error.to_string()),
        // A revision that reached here may be the caller's or the engine's (a parent lookup), so
        // the failure stays internal; the value is still bounded and gix's text is not repeated.
        GitError::RevParse { rev, .. } => {
            EngineError::Internal(format!("could not resolve revision `{}`", crate::quote::excerpt(rev)))
        }
        _ => EngineError::Internal(error.to_string()),
    }
}

fn git_cache_error(error: &crate::git_cache::CacheError) -> EngineError {
    use crate::git_cache::CacheError;
    match error {
        CacheError::Io { source, .. } => EngineError::Internal(format!(
            "the git history cache could not be read or written ({}); run `basemind doctor`",
            source.kind()
        )),
        CacheError::Git(error) => git_error(error),
    }
}

/// A scan failure as the caller reads it.
pub(crate) fn scan_error(error: &crate::scanner::ScanError) -> EngineError {
    use crate::scanner::ScanError;
    match error {
        ScanError::Store(error) => store_error(error),
        ScanError::Git(error) => git_error(error),
        ScanError::IndexFault(reason) => index_fault(reason),
        _ => EngineError::Internal(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use super::*;
    use crate::git::GitError;
    use crate::git_cache::CacheError;
    use crate::index::IndexError;
    use crate::scanner::ScanError;
    use crate::store::StoreError;

    const DATA: &str = "/home/someone/.local/share/basemind/cache/blobs/v34/ab/cdef";

    /// The variant and message an error settles to.
    fn shown(error: EngineError) -> (&'static str, String) {
        let message = error.settled();
        let variant = match &message {
            EngineError::InvalidArgument(_) => "invalid_argument",
            EngineError::Unavailable(_) => "unavailable",
            EngineError::IndexUnavailable(_) => "index_unavailable",
            EngineError::Busy(_) => "busy",
            EngineError::Cancelled => "cancelled",
            EngineError::Internal(_) => "internal",
            other => panic!("a wrapped error must settle to a message variant, got {other:?}"),
        };
        (variant, message.to_string())
    }

    fn unreadable(what: &str) -> (&'static str, String) {
        ("index_unavailable", format!("{what}: {INDEX_REPAIR}"))
    }

    fn blob_unreadable(what: &str) -> (&'static str, String) {
        ("index_unavailable", format!("{what}: {BLOB_REPAIR}"))
    }

    fn denied() -> io::Error {
        io::Error::from(io::ErrorKind::PermissionDenied)
    }

    fn undecodable_record() -> rmp_serde::decode::Error {
        rmp_serde::from_slice::<u8>(&[0xc1]).expect_err("0xc1 is never a msgpack value")
    }

    #[test]
    fn an_unreadable_store_names_the_repair_and_no_path() {
        let cases = [
            (
                StoreError::Io {
                    path: PathBuf::from(DATA),
                    source: denied(),
                },
                unreadable("the index could not be read or written (permission denied)"),
            ),
            (
                StoreError::Decode(undecodable_record()),
                (
                    "index_unavailable",
                    format!("the index holds a record this basemind cannot decode: {REPAIR_EITHER}"),
                ),
            ),
            (
                StoreError::SchemaMismatch { found: 1, expected: 2 },
                unreadable("the index was written under an older schema"),
            ),
            (
                StoreError::StaleBlobLayout { found: 1, expected: 2 },
                unreadable("the file map names blobs of an older store layout"),
            ),
            (
                StoreError::CorruptBlob {
                    path: PathBuf::from(DATA),
                },
                blob_unreadable("a stored blob is corrupt"),
            ),
            (
                StoreError::Decompression {
                    path: PathBuf::from(DATA),
                    source: denied(),
                },
                blob_unreadable("a stored blob does not decompress"),
            ),
            (
                StoreError::UnreadableFileMap {
                    path: PathBuf::from(DATA),
                },
                unreadable("the file map is unreadable"),
            ),
            (
                StoreError::ViewNotScanned {
                    view: "feature".to_string(),
                },
                (
                    "index_unavailable",
                    "view \"feature\" has not been scanned; run `basemind scan --view feature` (or omit \
                     --view to use the working view)"
                        .to_string(),
                ),
            ),
            (
                StoreError::NewerSchema { stored: 9, current: 8 },
                (
                    "unavailable",
                    "index written by a newer basemind (schema 9); this binary understands 8 — upgrade basemind"
                        .to_string(),
                ),
            ),
            (
                StoreError::BlobTooLarge,
                (
                    "internal",
                    "blob payload exceeds the supported envelope limits".to_string(),
                ),
            ),
        ];
        for (error, expected) in cases {
            let what = format!("{error:?}");
            assert_eq!(shown(EngineError::Store(error)), expected, "{what}");
        }
    }

    #[test]
    fn a_held_store_or_index_is_busy() {
        let locked = StoreError::Locked {
            path: PathBuf::from(".lock"),
            holder: None,
        };
        assert_eq!(
            shown(EngineError::Store(locked)),
            (
                "busy",
                "another basemind process holds the lock on .lock (usually the `basemind serve` MCP server \
                 from your editor plugin, or `basemind watch`)"
                    .to_string()
            )
        );
        let held = (
            "busy",
            "another basemind process holds the code index; retry, or start the daemon with `basemind comms \
             start` so it serves every session"
                .to_string(),
        );
        assert_eq!(
            shown(EngineError::Store(StoreError::Index(IndexError::Fjall(
                fjall::Error::Locked
            )))),
            held
        );
        assert_eq!(shown(EngineError::Index(IndexError::Fjall(fjall::Error::Locked))), held);
        assert_eq!(
            shown(EngineError::Store(StoreError::FileMapUnsettled {
                path: PathBuf::from(DATA),
                attempts: 3,
            })),
            (
                "busy",
                "the file map was rewritten while it was read; retry the call".to_string()
            )
        );
    }

    #[test]
    fn an_unreadable_index_names_the_repair_and_no_path() {
        let cases = [
            (
                IndexError::Fjall(fjall::Error::Poisoned),
                unreadable("the code index could not be read"),
            ),
            (
                IndexError::Corrupt(fjall::Error::Unrecoverable),
                unreadable("the code index is damaged"),
            ),
            (
                IndexError::Io {
                    path: PathBuf::from(DATA),
                    source: denied(),
                },
                unreadable("the index could not be read or written (permission denied)"),
            ),
            (
                IndexError::Decode(undecodable_record()),
                (
                    "index_unavailable",
                    format!("the index holds a record this basemind cannot decode: {REPAIR_EITHER}"),
                ),
            ),
            (
                IndexError::StillOpen {
                    dir: PathBuf::from(DATA),
                },
                (
                    "index_unavailable",
                    "another handle on the code index is still open in this process; retry the call".to_string(),
                ),
            ),
            (
                IndexError::NeedsRescan { stored: 1, current: 2 },
                (
                    "index_unavailable",
                    "the code index was written under an older schema (1, current 2); rescan to rebuild it".to_string(),
                ),
            ),
            (
                IndexError::NewerMemoryStore { stored: 3, current: 2 },
                (
                    "unavailable",
                    "memory store written by a newer basemind (version 3); this binary understands 2 — upgrade \
                     basemind"
                        .to_string(),
                ),
            ),
        ];
        for (error, expected) in cases {
            let what = format!("{error:?}");
            assert_eq!(shown(EngineError::Index(error)), expected, "{what}");
        }
    }

    #[test]
    fn git_git_cache_scan_and_io_failures_settle_to_a_message_variant() {
        let cases = [
            (
                EngineError::Git(GitError::NotARepo(PathBuf::from("/home/someone/code/repo"))),
                (
                    "unavailable",
                    "this workspace is not inside a git repository".to_string(),
                ),
            ),
            (
                EngineError::Git(GitError::Other("object missing".to_string())),
                ("internal", "git error: object missing".to_string()),
            ),
            (
                EngineError::GitCache(CacheError::Io {
                    path: PathBuf::from(DATA),
                    source: denied(),
                }),
                (
                    "internal",
                    "the git history cache could not be read or written (permission denied); run `basemind doctor`"
                        .to_string(),
                ),
            ),
            (
                EngineError::GitCache(CacheError::Git(GitError::NotARepo(PathBuf::from("/x")))),
                (
                    "unavailable",
                    "this workspace is not inside a git repository".to_string(),
                ),
            ),
            (
                EngineError::Scan(ScanError::Store(StoreError::CorruptBlob {
                    path: PathBuf::from(DATA),
                })),
                blob_unreadable("a stored blob is corrupt"),
            ),
            (
                EngineError::Scan(ScanError::BadGlob("[".to_string())),
                ("internal", "invalid glob in config: [".to_string()),
            ),
            (
                EngineError::Scan(ScanError::IndexFault(format!(
                    "disk full: io error on {DATA}: no space left"
                ))),
                (
                    "index_unavailable",
                    format!(
                        "the index cannot be written because the disk is full; free disk space, then {INDEX_REPAIR}"
                    ),
                ),
            ),
            (
                EngineError::Scan(ScanError::IndexFault(
                    "index handle poisoned: fjall error: Poisoned".to_string(),
                )),
                unreadable("a write to the code index failed, so it takes no more writes"),
            ),
            (
                EngineError::Io(io::Error::other("disk gone")),
                ("internal", "disk gone".to_string()),
            ),
        ];
        for (error, expected) in cases {
            let what = format!("{error:?}");
            assert_eq!(shown(error), expected, "{what}");
        }
    }

    #[test]
    fn kind_agrees_with_the_code_the_adapter_derives_for_every_variant() {
        let cases = [
            (EngineError::invalid_argument("x"), "invalid_argument", false),
            (EngineError::unavailable("x"), "unavailable", false),
            (EngineError::index_unavailable("x"), "index_unavailable", true),
            (EngineError::busy("x"), "busy", true),
            (EngineError::Cancelled, "cancelled", true),
            (EngineError::internal("x"), "internal", false),
            (
                EngineError::Store(StoreError::CorruptBlob {
                    path: PathBuf::from(DATA),
                }),
                "index_unavailable",
                true,
            ),
            (
                EngineError::Store(StoreError::Locked {
                    path: PathBuf::from(".lock"),
                    holder: None,
                }),
                "busy",
                true,
            ),
            (
                EngineError::Index(IndexError::NewerMemoryStore { stored: 3, current: 2 }),
                "unavailable",
                false,
            ),
            (
                EngineError::Git(GitError::OutsideRepo(crate::path::RelPath::from("x"))),
                "invalid_argument",
                false,
            ),
            (
                EngineError::GitCache(CacheError::Git(GitError::NotARepo(PathBuf::from("/x")))),
                "unavailable",
                false,
            ),
            (
                EngineError::Scan(ScanError::BadGlob("[".to_string())),
                "internal",
                false,
            ),
            (EngineError::Io(io::Error::other("disk gone")), "internal", false),
        ];
        for (error, code, retryable) in cases {
            let what = format!("{error:?}");
            let kind = error.kind();
            assert_eq!((kind.code(), kind.retryable()), (code, retryable), "{what}");
            assert_eq!(kind, error.settled().kind(), "{what}: kind before and after settling");
        }
    }

    #[cfg(any(feature = "documents", feature = "code-search"))]
    #[test]
    fn a_retrieval_failure_keeps_the_kind_of_its_class() {
        use crate::scan_retrieval::RetrievalError;

        let boxed = || -> Box<dyn std::error::Error + Send + Sync> { "cause".into() };
        let cases = [
            (RetrievalError::ModelUnavailable("offline".to_string()), "unavailable"),
            (RetrievalError::ModelLoad(boxed()), "internal"),
            (RetrievalError::InvalidInput("empty".to_string()), "invalid_argument"),
            (RetrievalError::Embed(boxed()), "internal"),
            (RetrievalError::Store(boxed()), "internal"),
            (RetrievalError::Cancelled, "cancelled"),
        ];
        for (error, code) in cases {
            let what = format!("{error:?}");
            assert_eq!(EngineError::from(error).kind().code(), code, "{what}");
        }
        let embed = RetrievalError::Embed("tokenizer panicked".into());
        assert!(embed.retryable());
        let error = EngineError::from(embed);
        assert!(error.to_string().contains("tokenizer panicked"), "{error}");
        assert!(!error.kind().retryable(), "the conversion drops the retry flag");
    }

    #[test]
    fn a_message_variant_is_already_settled() {
        assert_eq!(
            shown(EngineError::invalid_argument("bad path")),
            ("invalid_argument", "bad path".to_string())
        );
        assert_eq!(
            shown(EngineError::Cancelled),
            ("cancelled", "request_cancelled".to_string())
        );
    }

    #[test]
    fn a_rescan_that_cannot_write_the_index_names_the_repair_and_no_path() {
        let full = ScanError::IndexFault(format!("disk full: io error on {DATA}: no space left"));
        assert_eq!(
            shown(crate::engine::scan::rescan_error(&full)),
            (
                "index_unavailable",
                format!(
                    "rescan: the index cannot be written because the disk is full; free disk space, then \
                     {INDEX_REPAIR}"
                ),
            )
        );
    }

    #[test]
    fn a_context_prefixes_the_message() {
        let error = store_error(&StoreError::CorruptBlob {
            path: PathBuf::from(DATA),
        })
        .in_context("rescan");
        assert_eq!(
            error.to_string(),
            format!("rescan: a stored blob is corrupt: {BLOB_REPAIR}")
        );
        // A damaged blob is rebuilt by naming the file; a plain scan answers the unchanged file
        // from its cache entry and never reads it.
        assert!(error.to_string().contains("`basemind rescan <path>`"), "{error}");
        assert!(!error.to_string().contains("`basemind scan` rebuilds"), "{error}");
    }
}
