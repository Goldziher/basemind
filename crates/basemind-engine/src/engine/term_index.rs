//! Resident term index behind the `symbols` and `dependents` modes.
//!
//! Both modes are substring sweeps over every file's symbol names / imports. Streaming the L1 blobs
//! for each query costs seconds on a large monorepo; this keeps only the searchable text (names and
//! import strings, no spans or signatures) in one compact allocation per file, so a sweep is a
//! `memmem` over contiguous bytes. Hits fetch their span and signature from the L1 cache by
//! `(path, symbol index)`, so only the returned page is ever decoded.

use std::sync::Arc;

use crate::engine::content_pools::TermPool;
use crate::engine::paged_map::PagedMap;
use crate::extract::{FileMapL1, SymbolKind};
use crate::path::RelPath;

/// Separator between strings in a blob. A needle containing it can't be answered from the blob.
const SEP: u8 = 0;

/// Searchable text of one file.
pub struct FileTerms {
    /// Symbol names joined by [`SEP`], in outline order.
    names: Box<[u8]>,
    /// End offset of each symbol's name within `names`, in outline order.
    name_ends: Box<[u32]>,
    kinds: Box<[SymbolKind]>,
    /// Every import's `module` and `raw`, joined by [`SEP`].
    imports: Box<[u8]>,
}

impl FileTerms {
    pub(crate) fn from_l1(l1: &FileMapL1) -> Self {
        let mut names = Vec::new();
        let mut name_ends = Vec::with_capacity(l1.symbols.len());
        let mut kinds = Vec::with_capacity(l1.symbols.len());
        for sym in &l1.symbols {
            names.extend_from_slice(sym.name.as_bytes());
            names.push(SEP);
            name_ends.push(names.len() as u32 - 1);
            kinds.push(sym.kind);
        }
        let mut imports = Vec::new();
        for imp in &l1.imports {
            if let Some(m) = &imp.module {
                imports.extend_from_slice(m.as_bytes());
                imports.push(SEP);
            }
            imports.extend_from_slice(imp.raw.as_bytes());
            imports.push(SEP);
        }
        Self {
            names: names.into(),
            name_ends: name_ends.into(),
            kinds: kinds.into(),
            imports: imports.into(),
        }
    }

    /// A projection from its stored parts, or `None` when they are not one [`from_l1`](Self::from_l1)
    /// could have produced: every name must end at a [`SEP`], in increasing order, and the last
    /// must end the blob, because the lookups index `names` by `name_ends` unchecked.
    pub(crate) fn from_parts(
        names: Box<[u8]>,
        name_ends: Box<[u32]>,
        kinds: Box<[SymbolKind]>,
        imports: Box<[u8]>,
    ) -> Option<Self> {
        if name_ends.len() != kinds.len() {
            return None;
        }
        let mut previous: Option<u32> = None;
        for &end in &name_ends {
            if previous.is_some_and(|prev| end <= prev) || names.get(end as usize) != Some(&SEP) {
                return None;
            }
            previous = Some(end);
        }
        let blob_ends_at = previous.map_or(0, |last| last as usize + 1);
        (names.len() == blob_ends_at).then_some(Self {
            names,
            name_ends,
            kinds,
            imports,
        })
    }

    /// The stored parts, the inverse of [`from_parts`](Self::from_parts).
    pub(crate) fn parts(&self) -> (&[u8], &[u32], &[SymbolKind], &[u8]) {
        (&*self.names, &*self.name_ends, &*self.kinds, &*self.imports)
    }

    /// Bytes this projection holds on the heap.
    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.names.len()
            + self.imports.len()
            + self.name_ends.len() * size_of::<u32>()
            + self.kinds.len() * size_of::<SymbolKind>()
    }

    /// Indices (into the outline's `symbols`) of names containing the needle, in outline order.
    /// `kind` filters before the caller counts, matching the streaming sweep.
    pub(crate) fn matching_symbols<'a>(
        &'a self,
        finder: &'a memchr::memmem::Finder<'_>,
        kind: Option<SymbolKind>,
    ) -> impl Iterator<Item = usize> + 'a {
        let mut from = 0usize;
        let mut last_idx = 0usize;
        std::iter::from_fn(move || {
            loop {
                let pos = finder.find(self.names.get(from..)?)? + from;
                // The name holding `pos`: first entry whose end is past it.
                let idx = last_idx + self.name_ends[last_idx..].partition_point(|&end| (end as usize) <= pos);
                let end = *self.name_ends.get(idx)? as usize;
                from = end + 1;
                last_idx = idx + 1;
                if pos + finder.needle().len() > end {
                    continue;
                }
                if kind.is_some_and(|k| self.kinds[idx] != k) {
                    continue;
                }
                return Some(idx);
            }
        })
    }

    /// The name of symbol `idx` (outline order); empty when out of range.
    pub(crate) fn name(&self, idx: usize) -> &[u8] {
        let Some(&end) = self.name_ends.get(idx) else {
            return &[];
        };
        let start = if idx == 0 {
            0
        } else {
            self.name_ends[idx - 1] as usize + 1
        };
        &self.names[start..end as usize]
    }

    /// Every symbol's `(index, name, kind)`, in outline order.
    pub(crate) fn symbols(&self) -> impl Iterator<Item = (usize, &[u8], SymbolKind)> + '_ {
        (0..self.name_ends.len()).map(|idx| (idx, self.name(idx), self.kinds[idx]))
    }

    /// Whether any import's module or raw text names the needle on identifier boundaries. The
    /// separator between entries is not an identifier byte, so one pass over the buffer applies the
    /// same test [`crate::extract::l3::imports_mention`] applies per import.
    pub(crate) fn mentions_import(&self, finder: &memchr::memmem::Finder<'_>) -> bool {
        !self.imports.is_empty() && crate::textmatch::find_whole_segment(&self.imports, finder).is_some()
    }
}

/// Names the content hash of a path, or none when the path has no stored content.
type HashOf<'a> = Box<dyn Fn(&RelPath) -> Option<Arc<str>> + 'a>;

/// Where a term index takes its projections from: the host's pool, keyed by the content hash
/// `hash_of` names for a path and the epoch of the outline being projected, or a fresh projection
/// for every file.
pub(crate) struct Interning<'a> {
    pool: &'a TermPool,
    hash_of: HashOf<'a>,
}

impl<'a> Interning<'a> {
    /// Share projections through `pool`, a file's key being `hash_of(path)` with the outline's own
    /// language and extract epoch; a path with no hash is projected afresh.
    pub(crate) fn new(pool: &'a TermPool, hash_of: impl Fn(&RelPath) -> Option<Arc<str>> + 'a) -> Self {
        Self {
            pool,
            hash_of: Box::new(hash_of),
        }
    }

    /// The projection of `terms` the pool already holds for the file at `path` (named by the
    /// language and epoch the index recorded for it), else `terms` themselves.
    pub(crate) fn adopt(
        &self,
        path: &RelPath,
        language: &str,
        extract_epoch: u16,
        terms: FileTerms,
    ) -> Arc<FileTerms> {
        match (self.hash_of)(path) {
            Some(hash) => self.pool.intern((hash, language.into(), extract_epoch), || terms),
            None => Arc::new(terms),
        }
    }

    fn terms(&self, path: &RelPath, l1: &FileMapL1) -> Arc<FileTerms> {
        match (self.hash_of)(path) {
            Some(hash) => self
                .pool
                .intern((hash, l1.language.as_str().into(), l1.extract_epoch), || {
                    FileTerms::from_l1(l1)
                }),
            None => Arc::new(FileTerms::from_l1(l1)),
        }
    }
}

/// Path-ordered terms of every indexed file.
#[derive(Default)]
pub struct TermIndex {
    files: PagedMap<RelPath, Arc<FileTerms>>,
}

impl TermIndex {
    /// Project every outline the stream yields, sharing every projection `interning` has a key for.
    pub(crate) fn build_interned(
        interning: &Interning<'_>,
        stream: impl FnOnce(&mut dyn FnMut(&RelPath, &FileMapL1)),
    ) -> Self {
        let mut files = Vec::new();
        stream(&mut |path, l1| files.push((path.clone(), interning.terms(path, l1))));
        Self {
            files: PagedMap::from_unsorted(files),
        }
    }

    /// A copy with `removed` dropped and `updated` re-projected from `load` (dropped where it loads
    /// nothing). Every other file, and every page of files the patch does not touch, shares its
    /// allocation with `self`.
    #[cfg(test)]
    pub(crate) fn patched(
        &self,
        updated: &[RelPath],
        removed: &[RelPath],
        load: impl Fn(&RelPath) -> Option<Arc<FileMapL1>>,
    ) -> Self {
        self.patched_interned(&Interning::new(&TermPool::default(), |_| None), updated, removed, load)
    }

    /// [`patched`](Self::patched) sharing every projection `interning` has a key for.
    pub(crate) fn patched_interned(
        &self,
        interning: &Interning<'_>,
        updated: &[RelPath],
        removed: &[RelPath],
        load: impl Fn(&RelPath) -> Option<Arc<FileMapL1>>,
    ) -> Self {
        let removals = removed.iter().map(|path| (path.clone(), None));
        let updates = updated
            .iter()
            .map(|path| (path.clone(), load(path).map(|l1| interning.terms(path, &l1))));
        Self {
            files: self.files.patched(removals.chain(updates)),
        }
    }

    /// The index of `files`, in any order.
    pub(crate) fn from_files(files: Vec<(RelPath, Arc<FileTerms>)>) -> Self {
        Self {
            files: PagedMap::from_unsorted(files),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&RelPath, &FileTerms)> {
        self.files.iter().map(|(path, terms)| (path, &**terms))
    }

    /// The pages and the entries of this index that it does not share with `base`.
    #[cfg(test)]
    pub(crate) fn unshared_with(&self, base: &Self) -> (usize, usize) {
        self.files.unshared_with(&base.files)
    }
}

#[cfg(test)]
#[path = "term_index_tests.rs"]
mod tests;
