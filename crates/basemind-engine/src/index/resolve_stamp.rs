//! The record of the resolver state a completed resolve pass left behind, and the mark of a pass
//! still owed.
//!
//! The import-probe stamp ([`IndexDb::set_import_probes_complete`]) says the probe rows cover every
//! importer. It cannot say what the pass ran under, nor that the indexed files have not moved since,
//! which is what a scan needs to know before it re-stitches only the importers of the files it
//! changed (`intel::resolve_state`). Three `meta` rows carry that:
//!
//! - the **state**: an opaque encoding of the resolver version, the precision setting, the view and
//!   root the pass ran for, and the digest of the inputs row;
//! - the **inputs**: an opaque encoding of every non-indexed path the last completed pass read, with
//!   what it saw there (`intel::resolver_io`), and of the config files by name;
//! - the **dirty mark**: present from the moment a scan changes the indexed set (before the file map
//!   that makes the change durable is written) until a resolve pass has covered that change.
//!   A scan cancelled or killed in between leaves it. The mark names the paths the unfinished pass
//!   owes when it knows them ([`ResolveOwed::Paths`]), so the next scan re-resolves those paths and
//!   their importers only; a mark that names none ([`ResolveOwed::Unknown`]), or that would name more
//!   than [`MAX_OWED_PATHS`], makes the next scan run the wholesale pass.

use super::{IndexDb, IndexError};

const META_RESOLVE_STATE: &[u8] = b"resolve_state";
const META_RESOLVE_INPUTS: &[u8] = b"resolve_inputs";
const META_RESOLVE_DIRTY: &[u8] = b"resolve_dirty";

/// The dirty mark's value when the owed paths are not known. Also what every index written before
/// the paths were recorded holds.
const MARK_UNKNOWN: u8 = 1;

/// The tag of a dirty mark that names the owed paths: the tag, then per path a big-endian `u32`
/// length and the path's bytes.
const MARK_PATHS: u8 = 2;

/// Paths the dirty mark names at most. Past it the mark forgets them and the next scan runs the
/// wholesale pass, which an owed set that large would come close to anyway.
pub(crate) const MAX_OWED_PATHS: usize = 16_384;

/// What the dirty mark says the next scan owes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolveOwed {
    /// Nothing: the last pass covered every change to the indexed set.
    Nothing,
    /// The repo-relative paths whose index entries may have moved without their facts following,
    /// sorted and without duplicates.
    Paths(Vec<String>),
    /// A change of unknown extent, or a mark that cannot be read.
    Unknown,
}

impl ResolveOwed {
    /// Whether any pass is owed.
    pub(crate) fn is_owed(&self) -> bool {
        !matches!(self, Self::Nothing)
    }

    fn decode(bytes: &[u8]) -> Self {
        let Some((&MARK_PATHS, mut rest)) = bytes.split_first() else {
            return Self::Unknown;
        };
        let mut paths = Vec::new();
        while !rest.is_empty() {
            let Some((len, tail)) = rest.split_first_chunk::<4>() else {
                return Self::Unknown;
            };
            let Some(len) = usize::try_from(u32::from_be_bytes(*len))
                .ok()
                .filter(|len| *len <= tail.len())
            else {
                return Self::Unknown;
            };
            let (path, tail) = tail.split_at(len);
            let Ok(path) = std::str::from_utf8(path) else {
                return Self::Unknown;
            };
            paths.push(path.to_owned());
            rest = tail;
        }
        if paths.is_empty() {
            return Self::Unknown;
        }
        Self::Paths(paths)
    }
}

/// The mark naming `paths`.
fn encode_paths(paths: &[String]) -> Vec<u8> {
    let mut bytes = vec![MARK_PATHS];
    for path in paths {
        bytes.extend_from_slice(&u32::try_from(path.len()).unwrap_or(u32::MAX).to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
    }
    bytes
}

impl IndexDb {
    /// The state the last completed resolve pass recorded; `None` when none did (or an index from
    /// before the record).
    pub(crate) fn resolve_state(&self) -> Result<Option<Vec<u8>>, IndexError> {
        Ok(self.meta.get(META_RESOLVE_STATE)?.map(|bytes| bytes.to_vec()))
    }

    /// The inputs the last completed resolve pass recorded.
    pub(crate) fn resolve_inputs(&self) -> Result<Option<Vec<u8>>, IndexError> {
        Ok(self.meta.get(META_RESOLVE_INPUTS)?.map(|bytes| bytes.to_vec()))
    }

    /// Record the inputs of a resolve pass, then the state that vouches for them. The inputs go
    /// first: a failure between the two leaves a state whose inputs digest does not match, which
    /// only costs a wholesale pass.
    pub(crate) fn record_resolve_state(&self, state: &[u8], inputs: &[u8]) -> Result<(), IndexError> {
        self.meta.insert(META_RESOLVE_INPUTS, inputs)?;
        self.meta.insert(META_RESOLVE_STATE, state)?;
        Ok(())
    }

    /// Whether a change to the indexed files may not be covered by the recorded state. An unreadable
    /// mark counts as set.
    #[doc(hidden)]
    pub fn resolve_dirty(&self) -> bool {
        self.resolve_owed().is_owed()
    }

    /// What the dirty mark says is owed. An unreadable mark owes an unknown change.
    pub(crate) fn resolve_owed(&self) -> ResolveOwed {
        match self.meta.get(META_RESOLVE_DIRTY) {
            Ok(None) => ResolveOwed::Nothing,
            Ok(Some(mark)) => ResolveOwed::decode(&mark),
            Err(_) => ResolveOwed::Unknown,
        }
    }

    /// Forget the recorded state, as an index from before the record has none.
    #[doc(hidden)]
    pub fn clear_resolve_state(&self) -> Result<(), IndexError> {
        self.meta.remove(META_RESOLVE_STATE)?;
        self.meta.remove(META_RESOLVE_INPUTS)?;
        Ok(())
    }

    /// Set the dirty mark (`true`) for a change of unknown extent, or clear it (`false`).
    #[doc(hidden)]
    pub fn set_resolve_dirty(&self, dirty: bool) -> Result<(), IndexError> {
        if dirty {
            self.meta.insert(META_RESOLVE_DIRTY, [MARK_UNKNOWN])?;
        } else {
            self.meta.remove(META_RESOLVE_DIRTY)?;
        }
        Ok(())
    }

    /// Add `paths` to what the dirty mark owes, setting it when it is clear. A mark of unknown
    /// extent stays so, and a mark that would name more than [`MAX_OWED_PATHS`] becomes one.
    pub(crate) fn owe_resolve_paths<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Result<(), IndexError> {
        let owed = match self.resolve_owed() {
            ResolveOwed::Unknown => return Ok(()),
            ResolveOwed::Nothing => Vec::new(),
            ResolveOwed::Paths(owed) => owed,
        };
        self.store_owed(owed, paths)
    }

    /// Add `paths` to a dirty mark that names its paths; a clear mark, or one of unknown extent, is
    /// left alone. For a pass that is about to clear facts the mark's paths do not cover (the
    /// importers a scoped pass re-stitches), so that stopping it before the stitch leaves them owed.
    #[cfg(any(test, feature = "code-intel-js", feature = "code-intel-stack"))]
    pub(crate) fn extend_owed_resolve_paths<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), IndexError> {
        match self.resolve_owed() {
            ResolveOwed::Paths(owed) => self.store_owed(owed, paths),
            ResolveOwed::Nothing | ResolveOwed::Unknown => Ok(()),
        }
    }

    /// Write the mark naming `owed` and `paths`. A set too large to name, or an empty one (a change
    /// the caller could not attribute to a path), is recorded as of unknown extent.
    fn store_owed<'a>(
        &self,
        mut owed: Vec<String>,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), IndexError> {
        owed.extend(paths.into_iter().map(str::to_owned));
        owed.sort_unstable();
        owed.dedup();
        if owed.is_empty() || owed.len() > MAX_OWED_PATHS {
            return self.set_resolve_dirty(true);
        }
        self.meta.insert(META_RESOLVE_DIRTY, encode_paths(&owed))?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "resolve_stamp_tests.rs"]
mod tests;
