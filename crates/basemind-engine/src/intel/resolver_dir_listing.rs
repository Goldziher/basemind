//! One directory's listing, kept so that an existence probe of a name in it needs no `stat`.
//!
//! The resolvers probe many candidate names in the same directory (`index.ts`, `index.tsx`,
//! `index.js`, ...), nearly all of which do not exist. One `read_dir` answers all of them: a name
//! the listing does not hold is absent, a name it holds as a regular file or directory is that.
//! Anything the listing cannot settle without a `stat` is [`Lookup::Unknown`] and the caller asks
//! the file system, so the answer is never different from the one a `stat` gives:
//!
//! - a symlink, whose target decides the answer;
//! - a name that is absent but equal to an entry under ASCII case folding, since a case-insensitive
//!   file system answers a `stat` of it;
//! - a name that is not ASCII, which such a file system may also match after normalisation;
//! - an absent ASCII name in a directory that holds a non-ASCII entry, since a Unicode-folding
//!   file system can match them (`\u{17f}.ts` matches `s.ts`);
//! - on Windows, a name with a `~`, which may be an 8.3 short alias of a listed entry;
//! - a directory too large to be worth holding, or with a name that is not UTF-8.

use std::fs;
use std::io;
use std::path::Path;

use ahash::{AHashMap, AHashSet};

/// Most entries a listing holds. A larger directory is [`Lookup::Unknown`] for every name: reading
/// it to answer a handful of probes would cost more than the probes.
pub(crate) const MAX_LISTED: usize = 4096;

/// Bookkeeping bytes one stored name costs beyond its text.
const LISTED_NAME_OVERHEAD: usize = 32;

/// What a listing says about one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// No such entry: a `stat` of the name fails with `NotFound`.
    Absent,
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// The listing cannot settle it; ask the file system.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Other,
}

/// The entries of one directory, as read once.
#[derive(Debug, Default)]
pub(crate) struct DirListing {
    entries: AHashMap<String, Kind>,
    /// The entry names under ASCII case folding.
    folded: AHashSet<String>,
    /// Set when an entry name is not ASCII, so an absent ASCII name may still fold onto it.
    has_non_ascii: bool,
    /// Set when the listing cannot be trusted to answer: too large, or a name that is not UTF-8.
    opaque: bool,
}

impl DirListing {
    /// Read the directory at `dir`.
    pub(crate) fn read(dir: &Path) -> io::Result<Self> {
        let mut listing = Self::default();
        for entry in fs::read_dir(dir)? {
            let Ok(entry) = entry else {
                listing.opaque = true;
                continue;
            };
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                listing.opaque = true;
                continue;
            };
            let kind = match entry.file_type() {
                Ok(kind) if kind.is_file() => Kind::File,
                Ok(kind) if kind.is_dir() => Kind::Dir,
                _ => Kind::Other,
            };
            listing.has_non_ascii |= !name.is_ascii();
            listing.folded.insert(name.to_ascii_lowercase());
            listing.entries.insert(name, kind);
            if listing.entries.len() > MAX_LISTED {
                return Ok(Self::too_large());
            }
        }
        Ok(listing)
    }

    /// The bytes the listing's names hold, for the memo's byte budget: each name is stored twice
    /// (as listed and folded) with its bookkeeping.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.entries
            .keys()
            .map(|name| 2 * (name.len() + LISTED_NAME_OVERHEAD))
            .sum()
    }

    fn too_large() -> Self {
        Self {
            opaque: true,
            ..Self::default()
        }
    }

    /// What the listing says about the entry `name`.
    pub(crate) fn lookup(&self, name: &str) -> Lookup {
        if self.opaque || !name.is_ascii() {
            return Lookup::Unknown;
        }
        match self.entries.get(name) {
            Some(Kind::File) => Lookup::File,
            Some(Kind::Dir) => Lookup::Dir,
            Some(Kind::Other) => Lookup::Unknown,
            None if self.folded.contains(&name.to_ascii_lowercase()) => Lookup::Unknown,
            None if self.has_non_ascii || may_be_short_alias(name) => Lookup::Unknown,
            None => Lookup::Absent,
        }
    }
}

/// Whether `name` may be a Windows 8.3 short alias (`LONGFI~1.TS`) the listing holds only by its
/// long name.
fn may_be_short_alias(name: &str) -> bool {
    cfg!(windows) && name.contains('~')
}

#[cfg(test)]
#[path = "resolver_dir_listing_tests.rs"]
mod tests;
