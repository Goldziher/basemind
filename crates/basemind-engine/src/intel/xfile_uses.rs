//! The use sites of imported names a file keeps for the cross-file stitch.
//!
//! The stitch redirects every in-file use of an imported name across the import boundary, so each
//! importer keeps, until the stitch has run, the uses that bind to one of its imports. That is the one
//! per-file structure of the join that follows a file's *identifier uses* rather than its
//! declarations, and since the `locals` queries bind uses in Rust, C, C++, Kotlin, Dart and Elixir it
//! is the part that grows fastest with a corpus. The stitch reads it one way only: the use starts of
//! one import binding, in the order the resolver found them, each once. [`ImportUses`] therefore holds
//! exactly that and nothing the stitch cannot ask for:
//!
//! - a `(def, use)` pair of eight bytes where a resolved edge is sixteen (the end offsets are never
//!   read);
//! - each pair once, and not the binding's own declaration site (the stitch lists that first itself);
//! - only the pairs of an import that can bind a name: a type-only import, or one that binds no name,
//!   returns before the stitch looks at its uses.
//!
//! The answer for every binding is the list the stitch used to build by scanning the whole edge vector.

use ahash::AHashSet;

use crate::intel::model::{ImportEdge, ResolvedEdge};

/// In-file uses of the names a file imports, as `(binding's local_start, use_start)` pairs grouped by
/// binding. See the [module docs](self).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportUses {
    /// Sorted by the binding's `local_start`; within one binding, in the order the uses were found.
    pairs: Vec<(u32, u32)>,
}

impl ImportUses {
    /// The uses of `imports`' bindings among `intra`, the file's resolved in-file edges.
    pub(crate) fn from_edges(imports: &[ImportEdge], intra: &[ResolvedEdge]) -> Self {
        let binding_starts: AHashSet<u32> = imports
            .iter()
            .filter(|import| !import.is_type && !import.module_only)
            .map(|import| import.local_start)
            .collect();
        if binding_starts.is_empty() {
            return Self::default();
        }
        let mut seen: AHashSet<(u32, u32)> = AHashSet::new();
        let mut pairs: Vec<(u32, u32)> = intra
            .iter()
            .filter(|edge| edge.use_start != edge.def_start && binding_starts.contains(&edge.def_start))
            .map(|edge| (edge.def_start, edge.use_start))
            .filter(|pair| seen.insert(*pair))
            .collect();
        // Stable, so the uses of one binding keep their discovery order.
        pairs.sort_by_key(|&(def, _)| def);
        Self { pairs }
    }

    /// How many `(binding, use)` pairs are kept.
    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }

    /// The use starts of the binding at `local_start`: the binding's own site first, then each use
    /// once in discovery order.
    pub(crate) fn use_starts(&self, local_start: u32) -> Vec<u32> {
        let from = self.pairs.partition_point(|&(def, _)| def < local_start);
        std::iter::once(local_start)
            .chain(
                self.pairs[from..]
                    .iter()
                    .take_while(|&&(def, _)| def == local_start)
                    .map(|&(_, use_start)| use_start),
            )
            .collect()
    }

    /// Give back the capacity held beyond the pairs.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.pairs.shrink_to_fit();
    }

    /// Heap bytes the pairs hold, by capacity.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.pairs.capacity() * std::mem::size_of::<(u32, u32)>()
    }

    /// Capacity of the pair vector, for tests that pin `shrink_to_fit`.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.pairs.capacity()
    }
}

#[cfg(test)]
#[path = "xfile_uses_tests.rs"]
mod tests;
